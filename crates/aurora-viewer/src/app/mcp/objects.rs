// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_object.cpp, newview/idmcptools_money.cpp,
//   newview/idmcptools_contents.cpp, newview/idmcptools_upload.cpp,
//   newview/idmcptools_rez.cpp, newview/idmcptools_faces.cpp,
//   newview/idmcptools_avatars.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! Session-local tools. The server polls these on the main thread. Only the
//! explicit dispatch phases may send actions. Acknowledgement polls never resend them.
use super::*;
use crate::{
    build,
    ui::context::{flags, wearer},
    world::{World, inventory::asset_ids::AssetIds, objects::Object},
};
use aurora_net::{
    NetEvent,
    build::{BuildCmd, ObjectProps, perm},
};
use glam::{EulerRot, Quat, Vec3};
use std::{
    collections::{HashMap, VecDeque},
    time::SystemTime,
};
mod contents;
mod edit;
mod rez;
mod upload;

#[derive(Default)]
pub(in crate::app) struct State {
    seq: u64,
    sounds: VecDeque<Value>,
    prices: HashMap<Uuid, (i32, Vec<i32>)>,
    balances: u64,
    scripts: contents::Scripts,
    uploads: upload::Uploads,
    pub(super) rez: Option<rez::Pending>,
}
impl State {
    pub(in crate::app) fn observe(&mut self, event: &NetEvent) {
        self.scripts.observe(event);
        self.uploads.observe(event);
        let mut line = match event {
            NetEvent::Balance(_) => {
                self.balances = self.balances.wrapping_add(1);
                return;
            }
            NetEvent::PayPrice { object, default, buttons } => {
                if self.prices.len() >= 256 {
                    self.prices.clear();
                }
                self.prices.insert(*object, (*default, buttons.clone()));
                return;
            }
            NetEvent::AttachedSound {
                object,
                sound,
                owner,
                gain,
                flags,
            } => {
                json!({"kind": if sound.is_nil() || flags&32 !=0 {"stop"}else{"attached"},"object_id":object,"sound_id":sound,"owner_id":owner,"gain":gain,"flags":flags})
            }
            NetEvent::AttachedSoundGain { object, gain } => json!({"kind":"gain","object_id":object,"gain":gain}),
            NetEvent::SoundTrigger {
                object,
                sound,
                parent,
                owner,
                handle,
                position,
                gain,
            } => {
                let (x, y) = aurora_net::handle_to_origin(*handle);
                json!({"kind":"trigger","object_id":object,"sound_id":sound,"parent_id":parent,"owner_id":owner,"gain":gain,
                    "position_global":[x as f64+position.x as f64,y as f64+position.y as f64,position.z]})
            }
            _ => return,
        };
        self.seq += 1;
        line["seq"] = json!(self.seq);
        line["time"] = json!(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64()
        );
        if self.sounds.len() >= 500 {
            self.sounds.pop_front();
        }
        self.sounds.push_back(line);
    }
}
fn prim(w: &World, idx: usize) -> Result<&Object, Error> {
    w.objects
        .get(idx)
        .filter(|o| o.pcode == 9 && !o.is_client_preview())
        .ok_or_else(|| missing("prim not found"))
}
fn index(w: &World, object: Uuid) -> Result<usize, Error> {
    let idx = w.objects.index_of_uuid(&object).ok_or_else(|| missing("object not found"))?;
    prim(w, idx)?;
    Ok(idx)
}
pub(super) fn target(w: &World, a: &Value) -> Result<usize, Error> {
    let idx = index(w, id(a, "object_id")?)?;
    let root = w.objects.linkset_root(idx);
    if let Some(n) = a.get("link") {
        let n = n
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| invalid("link numbers start at 1"))?;
        build::family(w, root)
            .get(n as usize)
            .copied()
            .ok_or_else(|| invalid("link out of range"))
    } else {
        Ok(root)
    }
}
fn props(app: &App, object: Uuid) -> Option<&ObjectProps> {
    app.build.props.get(&object).or_else(|| app.interactions.props.get(&object))
}
pub(super) fn check_edit(app: &App, idx: usize) -> Result<(), Error> {
    let w = &app.world;
    let root = prim(w, w.objects.linkset_root(idx))?;
    if !w.rlva_can_edit(idx) {
        let rule = if w.rlva.targets("editobj", &root.full_id.to_string()) {
            "editobj"
        } else if w.rlva.has("edit") {
            "edit"
        } else if wearer(w, idx).is_some() {
            "editattach"
        } else {
            "editworld"
        };
        return Err(blocked(app, rule));
    }
    if !w.rlva_within_fartouch(idx) {
        return Err(blocked(app, "fartouch"));
    }
    if w.rlva_locked_attachment(idx) {
        return Err(blocked(app, "detach"));
    }
    if w.rlva_restrained_seat(idx) {
        return Err(blocked(app, if w.rlva.has("unsit") { "unsit" } else { "sittp" }));
    }
    if root
        .attachment_item_id()
        .is_some_and(|item| crate::world::bridge::viewer_bridge(w, item, root.attachment_point()))
    {
        return Err(denied("viewer bridge is protected"));
    }
    Ok(())
}
pub(super) fn gate(app: &App, name: &str, a: &Value) -> Result<(), Error> {
    let w = &app.world;
    let mut rules: Vec<&str> = match name {
        "money.getBalance" => vec![],
        "money.pay" if a["target_kind"] == "object" => vec!["buy", "interact"],
        "money.pay" => vec!["pay"],
        "objects.getNearby" | "object.get" => vec!["shownames", "shownearby", "interact"],
        "sounds.recent" => vec!["showloc", "shownames", "shownearby", "interact"],
        "object.payPrices" => vec!["interact"],
        "object.menuState" | "experience.list" => vec![],
        "object.create" | "object.rez" | "object.drop" | "object.duplicate" => vec!["interact", "rez"],
        "object.attach" if a.get("item_id").is_some() => vec!["showinv"],
        "object.attach" => vec!["interact", "rez"],
        "object.setScriptExperience" => vec!["interact", "viewscript", "showinv"],
        "object.contents" | "object.addContents" | "object.copyContents" | "object.removeContents" | "object.renameContents" => {
            vec!["interact", "showinv"]
        }
        n if n.starts_with("upload.") => vec!["showinv"],
        _ => vec!["interact"],
    };
    if name == "object.rez" {
        rules.push("showinv");
    }
    for r in rules {
        if w.rlva.has(r) {
            return Err(blocked(app, r));
        }
    }
    if name == "object.link" {
        for object in ids(a, "object_ids", 256)? {
            check_edit(app, index(w, object)?)?;
        }
    } else if name.starts_with("object.")
        && a.get("object_id").is_some()
        && !matches!(
            name,
            "object.get" | "object.menuState" | "object.payPrices" | "object.create" | "object.rez"
        )
    {
        if matches!(name, "object.take" | "object.drop" | "object.attach") && w.objects.index_of_uuid(&id(a, "object_id")?).is_none() {
            return Ok(());
        }
        let idx = if name == "object.unlink" {
            w.objects.linkset_root(index(w, id(a, "object_id")?)?)
        } else {
            target(w, a)?
        };
        if name == "object.take" || name == "object.duplicate" {
            if !w.rlva_within_fartouch(idx) {
                return Err(blocked(app, "fartouch"));
            }
            if a["copy"] == true && name == "object.take" {
                if !w.rlva_can_take_copy(idx) {
                    return Err(blocked(app, "unsit"));
                }
            } else if !w.rlva_can_delete_or_return(idx) {
                return Err(blocked(
                    app,
                    if w.rlva.has("rez") {
                        "rez"
                    } else if w.rlva.has("unsit") {
                        "unsit"
                    } else {
                        "edit"
                    },
                ));
            }
        } else if name != "object.drop" {
            check_edit(app, idx)?;
        }
    }
    Ok(())
}
fn ids(a: &Value, key: &str, max: usize) -> Result<Vec<Uuid>, Error> {
    let array = a[key]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= max)
        .ok_or_else(|| invalid("empty or oversized list"))?;
    let mut seen = std::collections::HashSet::new();
    array
        .iter()
        .map(|v| {
            v.as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .filter(|u| !u.is_nil() && seen.insert(*u))
                .ok_or_else(|| invalid("invalid or duplicate UUID"))
        })
        .collect()
}
fn vector<const N: usize>(v: &Value) -> Result<[f32; N], Error> {
    let a = v
        .as_array()
        .filter(|a| a.len() == N)
        .ok_or_else(|| invalid("invalid vector size"))?;
    let mut out = [0.; N];
    for (elem, n) in out.iter_mut().zip(a) {
        *elem = n
            .as_f64()
            .map(|x| x as f32)
            .filter(|f| f.is_finite())
            .ok_or_else(|| invalid("expected a finite number"))?;
    }
    Ok(out)
}
fn vec3(v: &Value) -> Result<Vec3, Error> {
    Ok(Vec3::from_array(vector(v)?))
}
fn rotation(v: &Value) -> Result<Quat, Error> {
    let d = vec3(v)?;
    Ok(Quat::from_euler(
        EulerRot::XYZEx,
        d.x.to_radians(),
        d.y.to_radians(),
        d.z.to_radians(),
    ))
}
fn angles(q: Quat) -> [f32; 3] {
    let (x, y, z) = q.to_euler(EulerRot::XYZEx);
    [x.to_degrees(), y.to_degrees(), z.to_degrees()]
}
fn send(app: &mut App, cmd: NetCommand) -> Result<(), Error> {
    if !app.world.rlva_allows_command(&cmd, Uuid::nil()) {
        return Err(denied("action blocked by viewer policy"));
    }
    app.send(cmd);
    Ok(())
}
fn build_cmd(app: &mut App, cmd: BuildCmd) -> Result<(), Error> {
    send(app, NetCommand::Build(cmd))
}
pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Option<Reply> {
    dispatch(app, name, a, state).transpose()
}
fn dispatch(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Result<Option<Value>, Error> {
    let w = &app.world;
    let out = match name {
        "money.getBalance" => {
            let fresh = a["fresh"] == true;
            if fresh && state.is_null() {
                *state = json!(app.mcp.objects.balances);
                app.send(NetCommand::RequestBalance);
                return Ok(None);
            }
            if fresh && state.as_u64() == Some(app.mcp.objects.balances) {
                return Ok(None);
            }
            json!({"balance":w.balance,"currency":w.grid_currency,"fresh":fresh})
        }
        "money.pay" => pay(app, a)?,
        "sounds.recent" => {
            let filter = a.get("object_id").map(|_| id(a, "object_id")).transpose()?.map(|u| u.to_string());
            let seq = a["since_seq"].as_u64().unwrap_or(0);
            let ids = AssetIds::of(w);
            let events: Vec<_> = app
                .mcp
                .objects
                .sounds
                .iter()
                .filter(|v| {
                    v["seq"].as_u64().unwrap_or(0) > seq && filter.as_ref().is_none_or(|s| v["object_id"] == *s || v["parent_id"] == *s)
                })
                .cloned()
                .map(|mut v| {
                    if let Some(id) = v["sound_id"].as_str().and_then(|s| Uuid::parse_str(s).ok())
                        && !ids.shown(&id)
                    {
                        v["sound_id"] = Value::Null;
                    }
                    v
                })
                .collect();
            json!({"events":events,"last_seq":app.mcp.objects.seq})
        }
        "object.payPrices" => {
            let object = id(a, "object_id")?;
            let handle = prim(w, index(w, object)?)?.key.region;
            if state.is_null() {
                *state = json!(millis());
                app.mcp.objects.prices.remove(&object);
                app.send(NetCommand::RequestPayPrice { object, handle });
                return Ok(None);
            }
            let Some((base, buttons)) = app.mcp.objects.prices.get(&object) else {
                if millis().saturating_sub(state.as_u64().unwrap_or_default()) >= 5000 {
                    return Err(error(-32001, "no vendor price response"));
                }
                return Ok(None);
            };
            pay_prices(object, *base, buttons)
        }
        "experience.list" => {
            use aurora_net::experience::ExperienceListKind::Contributor;
            if !w.experiences.lists.contains_key(&Contributor) && state.is_null() {
                app.world.experiences.request_lists();
                *state = json!(true);
                return Ok(None);
            }
            let Some(ids) = w.experiences.lists.get(&Contributor) else {
                return Ok(None);
            };
            let ids = ids.as_ref().ok_or_else(|| missing("experience list unavailable"))?;
            let xp: Vec<_> = ids
                .iter()
                .map(|u| json!({"experience_id":u,"name":w.experiences.details.get(u).map(|e|&e.name)}))
                .collect();
            json!({"experiences":xp})
        }
        "objects.getNearby" | "object.get" | "object.menuState" => return inspect(app, name, a, state),
        "object.edit" | "object.setPermissions" | "object.setFaces" | "object.link" | "object.unlink" => {
            return edit::run(app, name, a, state);
        }
        "object.create" | "object.take" | "object.attach" | "object.rez" | "object.drop" | "object.duplicate" => {
            return rez::run(app, name, a, state);
        }
        n if n.starts_with("upload.") => return upload::run(app, name, a, state),
        _ => return contents::run(app, name, a, state),
    };
    Ok(Some(out))
}
fn pay_prices(object: Uuid, base: i32, buttons: &[i32]) -> Value {
    let quick: Vec<_> = buttons.iter().copied().take(4).filter(|n| *n > 0).collect();
    let (field, prefill) = match base {
        -1 => ("hidden", None),
        -2 => ("empty", None),
        n => ("prefilled", Some(n.unsigned_abs())),
    };
    json!({"object_id":object,"default_price":base,"buttons":buttons,"amount_field":field,"prefill":prefill,"quick_buttons":quick})
}
fn pay(app: &mut App, a: &Value) -> Reply {
    let target = id(a, "target_id")?;
    let amount = a["amount"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid("invalid payment amount"))?;
    let message = a["description"].as_str().unwrap_or("").to_owned();
    let w = &app.world;
    let affordable = w.balance.is_some_and(|b| amount <= b);
    let (name, cmd) = match string(a, "target_kind")? {
        "avatar" if target != w.agent_id && !target.is_nil() => (
            w.rlva_name_unless_hidden(target),
            NetCommand::PayResident {
                to: target,
                group: false,
                amount,
                message,
            },
        ),
        "object" => {
            let idx = index(w, target)?;
            let o = prim(w, idx)?;
            if !w.rlva_within_fartouch(idx) {
                return Err(blocked(app, "fartouch"));
            }
            if (o.update_flags | prim(w, w.objects.linkset_root(idx))?.update_flags) & flags::TAKES_MONEY == 0 {
                return Err(denied("object does not accept payments"));
            }
            let name = props(app, target)
                .map(|p| w.rlva_object_name(&p.name).into_owned())
                .unwrap_or_default();
            (
                name,
                NetCommand::PayObject {
                    handle: o.key.region,
                    object: target,
                    amount,
                    description: message,
                },
            )
        }
        _ => return Err(invalid("invalid target")),
    };
    if a["target_kind"] == "avatar" && !w.rlva_can_name(target) {
        return Err(blocked(app, "shownames"));
    }
    if a["dry_run"] == true {
        return Ok(json!({"would_pay":{"target_id":target,"resolved_name":name,"amount":amount},"affordable":affordable}));
    }
    if !app.settings.mcp.money_enabled || amount > app.settings.mcp.money_max_amount || !affordable {
        return Err(denied("payment disabled, over limit, or insufficient balance"));
    }
    send(app, cmd)?;
    Ok(json!({"paid":true,"target_id":target,"amount":amount}))
}
fn millis() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
fn inspect(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Result<Option<Value>, Error> {
    let w = &app.world;
    let nearby = name == "objects.getNearby";
    let resolve = !nearby || a["resolve_names"] != false;
    let indices = if nearby {
        let limit = a["limit"].as_u64().unwrap_or(32).clamp(1, 128) as usize;
        let radius = a["radius"].as_f64().unwrap_or(16.).clamp(0., 64.) as f32;
        let mut found: Vec<_> = w
            .objects
            .iter()
            .filter_map(|(i, o)| {
                if o.pcode != 9
                    || o.parent_id != 0
                    || o.is_client_preview()
                    || a["scripted_only"] == true && o.update_flags & flags::SCRIPTED == 0
                {
                    return None;
                }
                let distance = (o.position + w.region_offset(o.key.region)?).distance(w.agent.position);
                (distance <= radius && w.rlva_object_visible(i)).then_some((i, distance))
            })
            .collect();
        found.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
        found.into_iter().take(limit).map(|(i, _)| i).collect()
    } else {
        let idx = target(w, a)?;
        if !w.rlva_object_visible(idx) {
            return Err(missing("object not visible"));
        }
        if name == "object.menuState" {
            vec![if a.get("link").is_some() {
                idx
            } else {
                index(w, id(a, "object_id")?)?
            }]
        } else {
            build::family(w, idx)
        }
    };
    if name == "object.get" {
        let missing: Vec<_> = indices
            .iter()
            .copied()
            .filter(|i| w.objects.get(*i).is_some_and(|o| props(app, o.full_id).is_none_or(|p| !p.full)))
            .take(256)
            .collect();
        if !missing.is_empty() {
            if state.is_null() {
                *state = json!(millis());
                edit::request_full(app, &missing)?;
                return Ok(None);
            }
            if millis().saturating_sub(state.as_u64().unwrap_or(0)) < 10000 {
                return Ok(None);
            }
        }
    } else if resolve {
        let requests: Vec<_> = indices
            .iter()
            .filter_map(|i| w.objects.get(*i))
            .filter(|o| props(app, o.full_id).is_none())
            .map(|o| NetCommand::RequestObjectProperties {
                handle: o.key.region,
                object: o.full_id,
            })
            .collect();
        if !requests.is_empty() {
            if state.is_null() {
                *state = json!(millis());
                for c in requests.into_iter().take(256) {
                    app.send(c);
                }
                return Ok(None);
            }
            if millis().saturating_sub(state.as_u64().unwrap_or(0)) < if nearby { 1200 } else { 10000 } {
                return Ok(None);
            }
        }
    }
    if nearby {
        let results:Vec<_>=indices.into_iter().filter_map(|i|{
            let o=w.objects.get(i)?;
            let pos=o.position+w.region_offset(o.key.region)?;
            let name=props(app,o.full_id).map(|p|w.rlva_object_name(&p.name)).unwrap_or_default();
            Some(json!({"object_id":o.full_id,"name":name,"distance":pos.distance(w.agent.position),"position":o.position.to_array(),"scripted":o.update_flags&flags::SCRIPTED!=0}))
        }).collect();
        return Ok(Some(json!({"objects":results})));
    }
    let i = *indices.first().ok_or_else(|| missing("empty linkset"))?;
    let root = prim(w, i)?;
    if name == "object.menuState" {
        let f = app.object_facts(i);
        let at = a.get("position").map(vec3).transpose()?;
        let near = w.rlva_can_interact_at(i, at);
        let edit = f.edit && near && w.rlva_can_edit(i);
        let choice = |v: bool, why: &str| {
            if v {
                json!({"enabled":true})
            } else {
                json!({"enabled":false,"reason":if !near{"out of reach or interaction restricted"}else{why}})
            }
        };
        let known = props(app, prim(w, w.objects.linkset_root(i))?.full_id).is_some();
        let rezzed = wearer(w, i).is_none();
        let movable = rezzed && near && w.rlva_can_delete_or_return(i);
        let sit = w.rlva_allows_command(
            &NetCommand::RequestSit {
                handle: root.key.region,
                target: root.full_id,
                offset: at.unwrap_or(root.position) - root.position,
            },
            Uuid::nil(),
        );
        return Ok(Some(json!({
            "object_id":root.full_id,
            "touch":choice(f.touch&&w.rlva_can_touch_at(root.key.region,root.key.local_id,at),"touch unavailable"),
            "sit":choice(f.sit&&sit&&rezzed,"cannot sit here"),
            "edit":choice(edit,"selection or editing restricted"),
            "delete":choice(f.delete&&movable,"cannot remove this object"),
            "duplicate":choice(movable&&build::copyable_object(w,i)&&w.rlva_can_rez(None),"cannot copy or rez"),
            "take":choice(f.take&&movable,"object cannot be taken"),
            "take_copy":choice(f.take_copy&&rezzed&&near&&w.rlva_can_take_copy(i),"object cannot be copied"),
            "buy":if known{choice(f.buy,"not for sale or buying restricted")}else{json!({"enabled":false,"unknown":true})},
            "pay":choice(f.pay,"payment unavailable"),
            "return":choice(movable,"cannot return this object"),
            "wear":choice(f.wear&&near&&w.rlva_can_attach_object(0),"object is not wearable or attachments restricted"),
            "open":choice(f.open&&near&&w.rlva_can_edit(i),"contents unavailable"),
            "touch_text":known.then(||w.rlva_object_name(&f.touch_name)),
            "sit_text":known.then(||w.rlva_object_name(&f.sit_name))
        })));
    }
    let assets = AssetIds::of(w);
    let asset = |u: Uuid| assets.shown(&u).then_some(u);
    let mut links = Vec::new();
    let mut incomplete = Vec::new();
    for (n, idx) in indices.iter().copied().enumerate() {
        let o = prim(w, idx)?;
        let count = app.build.num_faces(w, idx);
        let (pos, rot) = (o.position, o.rotation);
        let mut row = json!({"link":n+1,"object_id":o.full_id,"position":pos.to_array(),"rotation":angles(rot),"scale":o.scale.to_array(),"face_count":count});
        if let Some(p) = props(app, o.full_id).filter(|p| p.full) {
            row["name"] = json!(w.rlva_object_name(&p.name));
            row["description"] = json!(w.rlva_object_name(&p.description));
            row["permissions"] = permissions(
                p.owner_id,
                p.base_mask,
                p.owner_mask,
                p.group_mask,
                p.everyone_mask,
                p.next_owner_mask,
            );
            if a["details"] == true {
                row["touch_text"] = json!(p.touch_name);
                row["sit_text"] = json!(p.sit_name);
                row["sale"] = json!({"type":p.sale_type,"price":p.sale_price});
            }
        } else {
            incomplete.push(n + 1);
        }
        if a["faces"] == true {
            let faces:Vec<_>=(0..count).map(|i|{
                let f=o.visual_texture_face(i);
                let material=o.visual_material(i);
                let map=material.map(|_|build::BuildTool::gltf_override(w,idx,i as u8).transforms[0]);
                json!({"face":i,"texture":asset(f.texture),"material":material.and_then(asset),"color":&f.color[..3],"alpha":f.color[3],"repeats":map.map_or([f.scale_s,f.scale_t],|m|m.scale),"offset":map.map_or([f.offset_s,f.offset_t],|m|m.offset),"rotation":map.map_or(f.rotation,|m|m.rotation).to_degrees()})
            }).collect();
            row["faces"] = json!(faces);
        }
        if a["details"] == true {
            let flags = o.update_flags;
            row["click_action"] = json!(o.click_action);
            row["flags"] = json!({"scripted":flags&flags::SCRIPTED!=0,"takes_money":flags&flags::TAKES_MONEY!=0,"phantom":flags&1024!=0,"physics":flags&1!=0,"temporary":flags&(1<<29)!=0});
            row["texture_anim"] = json!(o.tex_anim.map(
                |t| json!({"mode":t.mode,"face":t.face,"size_x":t.size_x,"size_y":t.size_y,"start":t.start,"length":t.length,"rate":t.rate})
            ));
            row["light"] =
                json!(o.extra.light.map(
                    |l| json!({"color":&l.color[..3],"intensity":l.color[3],"radius":l.radius,"falloff":l.falloff,"cutoff":l.cutoff})
                ));
            row["projector"] = json!(
                o.extra
                    .light_image
                    .map(|p| json!({"texture":asset(p.texture),"fov":p.params.x,"focus":p.params.y,"ambiance":p.params.z}))
            );
            row["particles"] = super::social::particles(w, o.particles.as_deref());
            row["sound"] = json!(
                (!o.sound.id.is_nil())
                    .then(|| json!({"sound_id":asset(o.sound.id),"gain":o.sound.gain,"flags":o.sound.flags,"radius":o.sound.radius}))
            );
        }
        links.push(row);
    }
    let mut value = json!({"object_id":root.full_id,"link_count":links.len(),"links":links,"incomplete_links":incomplete});
    if root.is_attachment() {
        value["attachment_point"] = json!(root.attachment_point());
    }
    Ok(Some(value))
}
fn rights(mask: u32) -> Value {
    json!({"copy":mask&perm::COPY!=0,"modify":mask&perm::MODIFY!=0,"transfer":mask&perm::TRANSFER!=0})
}
fn permissions(owner: Uuid, base: u32, held: u32, group: u32, everyone: u32, next: u32) -> Value {
    json!({"owner_id":owner,"base":rights(base),"owner":rights(held),"group":rights(group),"everyone":rights(everyone),"next_owner":rights(next)})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vendor_price_hides_sentinels_and_never_invents_buttons() {
        let id = Uuid::new_v4();
        let raw = [-2, -1, 0, 42, 55];
        let reply = pay_prices(id, -1, &raw);
        assert_eq!(reply["amount_field"], "hidden");
        assert_eq!(reply["buttons"], json!(raw));
        assert_eq!(reply["quick_buttons"], json!([42]));
        assert_eq!(pay_prices(id, -2, &[])["amount_field"], "empty");
        assert_eq!(pay_prices(id, -30, &[])["prefill"], 30);
    }
    #[test]
    fn transform_roundtrip_and_finite_input() {
        let Ok(q) = rotation(&json!([17., 28., 39.])) else {
            panic!("invalid test rotation")
        };
        for (value, expected) in angles(q).into_iter().zip([17., 28., 39.]) {
            assert!((value - expected).abs() < 0.001);
        }
        assert!(rotation(&json!([0., 1e200, 1.])).is_err());
        assert!(vec3(&json!([0., 0.])).is_err());
    }
    #[test]
    fn destructive_item_lists_are_bounded_and_unique() {
        let u = Uuid::new_v4();
        assert!(ids(&json!({"ids":[u,u]}), "ids", 32).is_err());
        assert!(ids(&json!({"ids":[Uuid::nil()]}), "ids", 32).is_err());
        assert!(ids(&json!({"ids":[u]}), "ids", 0).is_err());
        assert!(ids(&json!({"ids":[u]}), "ids", 32).is_ok());
    }
    #[test]
    fn sound_log_is_session_local_and_bounded() {
        let mut state = State::default();
        let event = NetEvent::AttachedSoundGain {
            object: Uuid::new_v4(),
            gain: 0.5,
        };
        for _ in 0..502 {
            state.observe(&event);
        }
        assert_eq!(state.sounds.len(), 500);
        assert_eq!(state.sounds[0]["seq"], 3);
        assert_eq!(state.seq, 502);
        assert!(State::default().sounds.is_empty());
    }
}
