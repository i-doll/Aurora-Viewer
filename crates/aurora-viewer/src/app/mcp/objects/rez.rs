use super::*;
use crate::world::{inventory::actions, rlva::POINTS};
use aurora_net::build::{NewPrim, TransformUpdate, derez};
use std::collections::HashSet;

const SHAPES: [&str; 13] = [
    "box",
    "prism",
    "pyramid",
    "tetrahedron",
    "cylinder",
    "half_cylinder",
    "cone",
    "half_cone",
    "sphere",
    "half_sphere",
    "torus",
    "tube",
    "ring",
];
// The simulator does not echo a request id for an object arrival. Never allow
// two outstanding operations to claim the same new object.
pub(in crate::app::mcp) struct Pending {
    placement_started: Option<Instant>,
    rejection: Option<&'static str>,
    token: Uuid,
    until: u64,
    before: HashSet<Uuid>,
    region: aurora_net::RegionHandle,
    asked: HashSet<Uuid>,
    position: Vec3,
    rotation: Option<Quat>,
    scale: Option<Vec3>,
    label: String,
    original: Uuid,
    consumed: bool,
}
// Simulator alerts have no request identifier. Only recognize explicit
// placement failures during the single active create/rez operation. Never
// forward arbitrary alert text (which can include private data).
fn placement_rejection(message: &str) -> Option<&'static str> {
    let normalized = message.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    match normalized.trim_end_matches('.') {
        "failed to place object at specified location. please try again"
        | "failed to place object at specified location"
        | "failedtoplaceobject"
        | "failedtoplaceobjatloc"
        | "failedplacingobject" => Some("Failed to place object at specified location. Please try again."),
        "can't rez object: failed to calculate rez position" => Some("Can't rez object: failed to calculate rez position."),
        _ => None,
    }
}

impl Pending {
    pub(in crate::app::mcp) fn observe_alert(&mut self, message: &str, sent: Instant) {
        if self.placement_started.is_some_and(|start| sent >= start) && self.rejection.is_none() {
            self.rejection = placement_rejection(message);
        }
    }
}

// Firestorm MCP sends an exact region position. There is no picked surface
// and no camera ray to intersect, including for targets above the ground.
fn prim_at(
    handle: aurora_net::RegionHandle,
    group_id: Uuid,
    shape: &build::shapes::Shape,
    pos: Vec3,
    scale: Vec3,
    rotation: Option<Quat>,
) -> NewPrim {
    NewPrim {
        handle,
        group_id,
        pcode: 9,
        material: 3,
        add_flags: 0,
        shape: shape.raw(),
        ray_start: pos,
        ray_end: pos,
        ray_target: Uuid::nil(),
        ray_end_is_intersection: false,
        bypass_raycast: true,
        scale,
        rotation: rotation.unwrap_or_else(|| shape.rotation()),
        state: 0,
    }
}

pub(super) fn run(app: &mut App, name: &str, a: &Value, s: &mut Value) -> Result<Option<Value>, Error> {
    if s.is_string() {
        let Some(p) = app.mcp.objects.rez.as_ref().filter(|p| *s == json!(p.token)) else {
            return Err(busy("operation expired"));
        };
        if let Some(reason) = p.rejection {
            let mut e = error(PLACEMENT_FAILED, reason);
            e.data = json!({"sent":true,"tool":name,"position":p.position.to_array(),"reason":"placement_failed"});
            app.mcp.objects.rez = None;
            return Err(e);
        }
        if millis() >= p.until {
            let consumed = p.consumed;
            app.mcp.objects.rez = None;
            let mut e = error(-32001, "request sent but not acknowledged");
            e.data = json!({"sent":true,"item_consumed":consumed});
            return Err(e);
        }
        let mut p = app.mcp.objects.rez.take().ok_or_else(|| busy("operation expired"))?;
        let result = received(app, name, a, &mut p);
        if matches!(result, Ok(None)) {
            app.mcp.objects.rez = Some(p);
        }
        return result;
    }
    if app.mcp.objects.rez.as_ref().is_some_and(|p| p.until > millis()) {
        return Err(busy("another object creation or inventory transfer is pending"));
    }
    let w = &app.world;
    let handle = w.main_region.ok_or_else(|| busy("no current region"))?;
    if matches!(name, "object.take" | "object.duplicate" | "object.drop") {
        let o = prim(w, w.objects.linkset_root(target(w, a)?))?;
        if o.key.region != handle {
            return Err(denied("object is not in the current region"));
        }
        if props(app, o.full_id).is_none() {
            if s.is_null() {
                *s = json!({"properties":o.full_id});
                app.send(NetCommand::RequestObjectProperties { object: o.full_id, handle });
            }
            return Ok(None);
        }
        if !s.is_null() && s["properties"] != json!(o.full_id) {
            return Err(denied("object changed"));
        }
    }
    let group_id = w.group_for_rez(app.settings.build.rez_under_land_group);
    let agent = w.agent.position;
    let pos = a
        .get("position")
        .map(vec3)
        .transpose()?
        .unwrap_or_else(|| agent + Vec3::new(w.agent.yaw.cos(), w.agent.yaw.sin(), 0.) * 2.);
    let mut p = Pending {
        placement_started: None,
        rejection: None,
        token: Uuid::new_v4(),
        until: millis() + 30000,
        before: HashSet::new(),
        region: handle,
        asked: HashSet::new(),
        position: pos,
        rotation: a.get("rotation").map(rotation).transpose()?,
        scale: None,
        label: String::new(),
        original: Uuid::nil(),
        consumed: false,
    };
    if matches!(name, "object.rez" | "object.create" | "object.duplicate" | "object.drop") {
        p.before = w
            .objects
            .iter()
            .filter(|(_, o)| o.key.region == handle && o.pcode == 9 && o.parent_id == 0)
            .map(|(_, o)| o.full_id)
            .collect();
    }
    if matches!(name, "object.rez" | "object.create") {
        if !w.rlva_can_rez(None) {
            return Err(blocked(app, "rez"));
        }
        if !w.rlva_can_place_at(pos) {
            return Err(blocked(app, "fartouch"));
        }
        if pos.min_element() < 0. || pos.x >= 256. || pos.y >= 256. || pos.z > 4096. {
            return Err(invalid("position outside region"));
        }
    }
    match name {
        "object.create" => {
            p.label = a["shape"].as_str().unwrap_or("box").to_ascii_lowercase();
            let idx = SHAPES.iter().position(|x| *x == p.label).ok_or_else(|| invalid("unknown shape"))?;
            let shape = &build::shapes::shapes()[idx];
            let scale = a.get("scale").map(vec3).transpose()?.unwrap_or(Vec3::splat(0.5));
            if scale.min_element() < 0.01 || scale.max_element() > 64. || w.prim_limits().clamp3(scale) != scale {
                return Err(invalid("invalid scale"));
            }
            p.scale = Some(scale);
            let cmd = prim_at(handle, group_id, shape, pos, scale, p.rotation);
            p.placement_started = Some(Instant::now());
            build_cmd(app, BuildCmd::Add(Box::new(cmd)))?;
        }
        "object.rez" => {
            let item = id(a, "item_id")?;
            let entry = w
                .inventory
                .items
                .get(&item)
                .filter(|i| i.asset_type == 6 && actions::outfit_link_target(&w.inventory, item))
                .ok_or_else(|| invalid("expected a single object item"))?;
            p.label = entry.name.clone();
            p.consumed = actions::held(&w.inventory, entry) & actions::COPY == 0;
            let drop = crate::app::inventory_drag::prepare(
                w,
                item,
                pos, // Equal endpoints for exact placement, as in prim_at.
                (pos, None),
                false,
                false,
                app.settings.build.rez_under_land_group,
            )
            .map_err(|_| denied("inventory item cannot be rezzed here"))?;
            p.placement_started = Some(Instant::now());
            app.apply_inventory_drop(drop);
        }
        "object.attach" => {
            let add = a["replace"] != true;
            let point = if let Some(n) = a.get("point") {
                POINTS
                    .iter()
                    .position(|v| !v.is_empty() && v.eq_ignore_ascii_case(n.as_str().unwrap_or("")))
                    .ok_or_else(|| invalid("unknown attachment point"))? as u8
            } else {
                0
            };
            if a.get("item_id").is_some() {
                if point == 0 || a.get("object_id").is_some() {
                    return Err(invalid("supply item_id and a point or object_id"));
                }
                p.original = id(a, "item_id")?;
                let inv = &w.inventory;
                let item = inv
                    .items
                    .get(&p.original)
                    .filter(|i| {
                        i.asset_type == 6
                            && i.owner == w.agent_id
                            && actions::outfit_link_target(inv, i.id)
                            && !actions::in_type(inv, i.id, 14)
                    })
                    .ok_or_else(|| invalid("expected an owned single object item"))?;
                if w.objects.iter().any(|(_, o)| o.attachment_item_id() == Some(item.id)) {
                    return Err(denied("item already attached"));
                }
                let wear = w.rlva_wear_locks().wear(inv, item.id, point);
                if !(if add { wear.add } else { wear.replace }) {
                    return Err(blocked(app, "addattach"));
                }
                let mut req = crate::world::outfit::attach_request(item, w.agent_id);
                req.add = add;
                req.point = point;
                send(app, NetCommand::RezAttachments(vec![req]))?;
            } else {
                let i = target(w, a)?;
                let o = prim(w, i)?;
                if o.key.region != handle
                    || o.parent_id != 0
                    || o.update_flags & flags::OBJECT_YOU_OWNER == 0
                    || !app.object_facts(i).wear
                    || o.position.distance(agent) > 10.
                {
                    return Err(denied("requires a nearby owned object"));
                }
                if !w.rlva_can_attach_object(point) || (!add && w.rlva_has_locked_attachment()) {
                    return Err(blocked(app, "addattach"));
                }
                p.until = millis() + 10000;
                p.original = o.full_id;
                build_cmd(
                    app,
                    BuildCmd::Attach {
                        handle,
                        point: point | if add { 128 } else { 0 },
                        objects: vec![(o.key.local_id, o.rotation)],
                    },
                )?;
            }
        }
        _ => {
            let i = w.objects.linkset_root(target(w, a)?);
            let o = prim(w, i)?;
            if o.key.region != handle {
                return Err(denied("object must be in the current region"));
            }
            let f = app.object_facts(i);
            p.label = f.name;
            p.original = o.full_id;
            let local_ids = vec![o.key.local_id];
            match name {
                "object.drop" => {
                    if wearer(w, i) != Some(w.agent_id) || !f.drop || !w.rlva_can_drop(handle, &local_ids) || w.rlva_locked_attachment(i) {
                        return Err(denied("cannot drop this attachment"));
                    }
                    p.position = agent;
                    p.until = millis() + 10000;
                    build_cmd(app, BuildCmd::DropAttachment { handle, local_ids })?;
                }
                "object.duplicate" => {
                    if !build::copyable_object(w, i)
                        || !(o.update_flags & flags::OBJECT_YOU_OWNER != 0
                            || o.update_flags & flags::OBJECT_GROUP_OWNED != 0 && app.build.can_modify(w, i))
                    {
                        return Err(denied("requires permission to duplicate"));
                    }
                    let offset = a.get("offset").map(vec3).transpose()?.unwrap_or(Vec3::ZERO);
                    p.position = o.position + offset;
                    p.scale = Some(o.scale);
                    p.until = millis() + 10000;
                    build_cmd(
                        app,
                        BuildCmd::Duplicate {
                            handle,
                            local_ids,
                            offset,
                            flags: 0,
                            group_id,
                        },
                    )?;
                }
                "object.take" => {
                    let copy = a["copy"] == true;
                    let own = o.update_flags & flags::OBJECT_YOU_OWNER != 0;
                    if o.parent_id != 0
                        || !(if copy {
                            f.take_copy && (own || o.update_flags & flags::OBJECT_TRANSFER != 0)
                        } else {
                            f.take
                                && (own
                                    || o.update_flags & (flags::OBJECT_MODIFY | flags::OBJECT_TRANSFER)
                                        == (flags::OBJECT_MODIFY | flags::OBJECT_TRANSFER))
                        })
                    {
                        return Err(denied("object cannot be taken"));
                    }
                    if !copy && (!own || o.update_flags & flags::OBJECT_MOVE == 0) && a["confirm"] != true {
                        return Err(denied("confirmation required for locked or unowned object"));
                    }
                    let inv = &w.inventory;
                    let origin = props(app, o.full_id)
                        .map(|p| p.folder_id)
                        .filter(|folder| !copy && actions::destination(inv, *folder));
                    let objects = actions::system(inv, 6).unwrap_or(inv.root);
                    p.original = match a["folder"].as_str() {
                        Some("root") => inv.root,
                        Some("objects") => objects,
                        Some(_) => id(a, "folder")?,
                        None => origin.unwrap_or(objects),
                    };
                    if !actions::destination(inv, p.original) || !w.rlva_wear_locks().folder_allows(p.original, true) {
                        return Err(denied("invalid or locked folder"));
                    }
                    p.before = inv.items.values().filter(|it| it.parent == p.original).map(|it| it.id).collect();
                    let destination = if copy {
                        derez::ACQUIRE_TO_AGENT_INVENTORY
                    } else {
                        derez::TAKE_INTO_AGENT_INVENTORY
                    };
                    build_cmd(
                        app,
                        BuildCmd::DeRez {
                            handle,
                            local_ids,
                            destination,
                            destination_id: p.original,
                            group_id,
                        },
                    )?;
                }
                _ => return Err(invalid("unknown object action")),
            }
        }
    }
    *s = json!(p.token);
    app.mcp.objects.rez = Some(p);
    Ok(None)
}
fn received(app: &mut App, name: &str, a: &Value, p: &mut Pending) -> Result<Option<Value>, Error> {
    let w = &app.world;
    if w.main_region != Some(p.region) {
        return Err(busy("region changed during operation"));
    }
    if name == "object.take" {
        let mut items = w.inventory.items.values().filter(|i| {
            i.asset_type == 6 && i.parent == p.original && !p.before.contains(&i.id) && (p.label.is_empty() || p.label == i.name)
        });
        let Some(i) = items.next() else { return Ok(None) };
        if items.next().is_some() {
            return Err(busy("ambiguous inventory arrival"));
        }
        return Ok(Some(
            json!({"item_id":i.id,"name":i.name,"copy":a["copy"]==true,"folder_id":i.parent}),
        ));
    }
    if name == "object.attach" {
        let Some((_, o)) = w.objects.iter().find(|(i, o)| {
            o.attachment_item_id().is_some()
                && (o.attachment_item_id() == Some(p.original) || o.full_id == p.original)
                && wearer(w, *i) == Some(w.agent_id)
        }) else {
            return Ok(None);
        };
        return Ok(Some(
            json!({"object_id":o.full_id,"item_id":o.attachment_item_id(),"point":POINTS.get(o.attachment_point() as usize)}),
        ));
    }
    // As in the reference viewer, a new root's properties must agree with
    // the requested object before a follow-up transform can be issued.
    // Never change a nearby arrival just because it belongs to the agent.
    let label = if name == "object.create" { "Object" } else { p.label.as_str() };
    let mut candidates = Vec::new();
    let mut requests = Vec::new();
    let mut waiting = false;
    for (i, o) in w.objects.iter() {
        if o.key.region != p.region
            || o.pcode != 9
            || o.is_client_preview()
            || o.parent_id != 0
            || o.update_flags & flags::OBJECT_YOU_OWNER == 0
            || p.before.contains(&o.full_id)
            || o.position.distance(p.position) >= if name == "object.drop" { 6. } else { 2. }
            || p.scale.is_some_and(|sc| !sc.abs_diff_eq(o.scale, 0.002))
        {
            continue;
        }
        match props(app, o.full_id) {
            Some(prop) if prop.name == label && prop.owner_id == w.agent_id => candidates.push(i),
            Some(_) => {}
            None => {
                waiting = true;
                if p.asked.len() >= 32 && !p.asked.contains(&o.full_id) {
                    return Err(busy("too many object arrivals"));
                }
                if p.asked.insert(o.full_id) {
                    requests.push(o.full_id);
                }
            }
        }
    }
    if waiting {
        for object in requests {
            app.send(NetCommand::RequestObjectProperties { object, handle: p.region });
        }
        return Ok(None);
    }
    let i = match candidates.as_slice() {
        [] => return Ok(None),
        [i] => *i,
        _ => return Err(busy("multiple matching object arrivals")),
    };
    let o = prim(w, i)?;
    let mut data = json!({"object_id":o.full_id,"name":label,"position":o.position.to_array(),"rotation":angles(o.rotation),"scale":o.scale.to_array()});
    if name == "object.drop" {
        data["kept_uuid"] = json!(o.full_id == p.original);
    }
    if name == "object.duplicate" {
        data["original_id"] = json!(p.original);
    }
    if name == "object.rez" {
        data["item_consumed"] = json!(p.consumed);
    }
    if name == "object.create" {
        data["shape"] = json!(p.label);
    }
    if matches!(name, "object.rez" | "object.create") {
        let editable = check_edit(app, i).is_ok() && app.build.can_modify(w, i);
        let position = (name == "object.create" && !o.position.abs_diff_eq(p.position, 0.001)).then_some(p.position);
        let rotation = p.rotation.filter(|q| q.dot(o.rotation).abs() < 0.99999);
        let handle = o.key.region;
        let local_id = o.key.local_id;
        let flags = o.update_flags;
        let mut commands = Vec::new();
        if position.is_some() || rotation.is_some() {
            if editable && build::can_transform(w, i, false, build::EditMode::Move) && w.rlva_can_place_at(p.position) {
                commands.push(BuildCmd::Transform {
                    handle,
                    updates: vec![TransformUpdate {
                        local_id,
                        position,
                        rotation,
                        scale: None,
                        linked: true,
                        uniform: false,
                    }],
                });
                if let Some(pos) = position {
                    data["position"] = json!(pos.to_array());
                }
                if let Some(rot) = rotation {
                    data["rotation"] = json!(angles(rot));
                }
            } else {
                if position.is_some() {
                    data["position_skipped"] = json!("object locked or arrival unconfirmed");
                }
                if rotation.is_some() {
                    data["rotation_skipped"] = json!("object locked or arrival unconfirmed");
                }
            }
        }
        if a["temporary"] == true {
            if editable {
                commands.push(BuildCmd::SetFlags {
                    handle,
                    local_id,
                    temporary: true,
                    physics: flags & build::edits::FLAGS_USE_PHYSICS != 0,
                    phantom: flags & build::edits::FLAGS_PHANTOM != 0,
                });
            } else {
                data["temporary_skipped"] = json!("object locked or arrival unconfirmed");
            }
        }
        for cmd in commands {
            build_cmd(app, cmd)?;
        }
    }
    Ok(Some(data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_placement_above_ground_does_not_claim_a_surface_hit() {
        let target = Vec3::new(72.0, 115.0, 3000.0);
        let prim = prim_at(1, Uuid::nil(), &build::shapes::shapes()[0], target, Vec3::splat(0.5), None);
        assert_eq!(prim.ray_start, target);
        assert_eq!(prim.ray_end, target);
        assert!(prim.bypass_raycast && !prim.ray_end_is_intersection && prim.ray_target.is_nil());
    }

    #[test]
    fn only_current_placement_alerts_reach_tool_content() {
        let now = Instant::now();
        let mut p = Pending {
            token: Uuid::new_v4(),
            until: millis() + 30000,
            before: HashSet::new(),
            region: 1,
            asked: HashSet::new(),
            position: Vec3::ZERO,
            rotation: None,
            scale: None,
            label: String::new(),
            original: Uuid::nil(),
            consumed: false,
            placement_started: None,
            rejection: None,
        };
        let alert = "Failed to place object at specified location.  Please try again.";
        p.observe_alert(alert, now);
        assert!(p.rejection.is_none());
        p.placement_started = Some(now);
        p.observe_alert(alert, now - Duration::from_millis(1));
        p.observe_alert("Unrelated message", now);
        assert!(p.rejection.is_none());
        p.observe_alert(alert, now);
        p.observe_alert("Another message", now);
        let reply = placement_failure(error(PLACEMENT_FAILED, p.rejection.unwrap()));
        assert_eq!(reply["isError"], true);
        assert!(reply["content"][0]["text"].as_str().unwrap().contains("Failed to place object"));
        assert_eq!(reply["structuredContent"]["code"], PLACEMENT_FAILED);
        assert!(placement_rejection("Can't rez object: failed to calculate rez position.").is_some());
    }
}
