use super::*;
use crate::build::{contents_drop, task_inventory};
use crate::world::inventory::actions;
use aurora_net::{
    build::TaskItem,
    scripts::{CompileTarget, ScriptOptions, ScriptSaved, ScriptTarget},
};
#[derive(Default)]
pub(super) struct Scripts {
    loading: HashMap<Uuid, (Instant, Option<Result<String, String>>)>,
    saving: HashMap<Uuid, (Instant, Option<Result<ScriptSaved, String>>)>,
}
use std::time::Instant;
impl Scripts {
    pub(super) fn observe(&mut self, event: &NetEvent) {
        match event {
            NetEvent::ScriptLoaded { request, result, .. } => {
                if let Some((_, reply)) = self.loading.get_mut(request) {
                    *reply = Some(result.clone());
                }
            }
            NetEvent::ScriptSaved { request, result, .. } => {
                if let Some((_, reply)) = self.saving.get_mut(request) {
                    *reply = Some(result.clone());
                }
            }
            _ => {}
        }
    }
}
fn item_value(t: &TaskItem) -> Value {
    json!({"item_id":t.item_id,"name":t.name,"type":match t.asset_type{0=>"texture",1=>"sound",3=>"landmark",5|13=>"wearable",6=>"object",7=>"notecard",10=>"script",20=>"animation",21=>"gesture",57=>"material",_=>"other"},
        "permissions":permissions(t.owner_id,t.base_mask,t.owner_mask,t.group_mask,t.everyone_mask,t.next_owner_mask)})
}
fn match_item(t: &TaskItem, s: &str) -> bool {
    t.name == s || Uuid::parse_str(s) == Ok(t.item_id)
}
pub(super) fn run(app: &mut App, name: &str, a: &Value, s: &mut Value) -> Result<Option<Value>, Error> {
    let idx = target(&app.world, a)?;
    let object = prim(&app.world, idx)?.full_id;
    let scripts = matches!(
        name,
        "object.resetScripts" | "object.setScriptsRunning" | "object.getScriptsRunning"
    );
    let indices = if scripts && a.get("link").is_none() {
        build::family(&app.world, idx)
    } else {
        vec![idx]
    };
    if indices.len() > 256 {
        return Err(invalid("too many links"));
    }
    for &i in &indices {
        check_edit(app, i)?;
        if !app.build.contents_items_editable(&app.world, i)
            || (name == "object.resetScripts" && !app.build.contents_editable(&app.world, i))
        {
            return Err(denied("object contents are protected"));
        }
    }
    if s.is_null() {
        for i in indices {
            app.build.request_contents(&app.world, i, true);
        }
        app.flush_build();
        *s = json!({"object":object,"at":millis()});
        return Ok(None);
    }
    if id(s, "object")? != object {
        return Err(missing("link changed during request"));
    }
    if scripts && s.get("result").is_some() {
        return script_readback(app, s);
    }
    let mut all = Vec::new();
    for i in indices {
        let o = prim(&app.world, i)?;
        let Some(inv) = app.build.contents.objects.get(&o.full_id).filter(|inv| !inv.loading) else {
            return Ok(None);
        };
        all.extend(inv.items.iter().filter(|t| !t.is_folder).map(|t| (i, t.clone())));
    }
    if scripts {
        return script_action(app, name, a, s, object, &all);
    }
    let items: Vec<_> = all.into_iter().map(|(_, t)| t).collect();
    let w = &app.world;
    let o = prim(w, idx)?;
    let handle = o.key.region;
    let local_id = o.key.local_id;
    match name {
        "object.contents" => {
            return Ok(Some(
                json!({"object_id":object,"items":items.iter().map(item_value).collect::<Vec<_>>()}),
            ));
        }
        "object.setScriptExperience" => return experience(app, a, s, idx, &items),
        "object.renameContents" => {
            let wanted = string(a, "item")?;
            let new = actions::clean_name(string(a, "new_name")?).map_err(|_| invalid("invalid name"))?;
            if let Some(old) = s.get("old") {
                let Some(t) = items.iter().find(|t| {
                    t.name == new && (json!(t.item_id) == s["item_id"] || !items.iter().any(|u| json!(u.item_id) == s["item_id"]))
                }) else {
                    return refresh(app, s, idx);
                };
                return Ok(Some(
                    json!({"object_id":object,"item_id":t.item_id,"old_name":old,"name":new,"item_id_changed":s["item_id"]!=json!(t.item_id)}),
                ));
            }
            let t = items
                .iter()
                .find(|t| match_item(t, wanted))
                .ok_or_else(|| missing("item not found"))?;
            if !build::contents::item_renameable(w, t) {
                return Err(denied("item cannot be renamed"));
            }
            if items.iter().any(|u| u.item_id != t.item_id && u.name == new) {
                return Err(invalid("name already in use"));
            }
            s["old"] = json!(t.name);
            s["item_id"] = json!(t.item_id);
            app.build.rename_item(w, idx, t.item_id, &new);
        }
        "object.removeContents" => {
            if a["confirm"] != true {
                return Err(invalid("confirm:true required to delete contents"));
            }
            if !app.build.contents_removable(w, idx) {
                return Err(denied("removal denied"));
            }
            let selected = ids(a, "item_ids", 32)?;
            if s.get("sent").is_some() {
                let mut waiting = false;
                let rows: Vec<_> = selected
                    .iter()
                    .map(|u| {
                        if !s["deleting"].as_array().is_some_and(|v| v.contains(&json!(u))) {
                            return json!({"item_id":u,"result":"missing"});
                        }
                        let there = items.iter().any(|t| t.item_id == *u);
                        waiting |= there;
                        json!({"item_id":u,"result":if there{"still_there"}else{"removed"}})
                    })
                    .collect();
                if waiting && elapsed(s) < 20000 {
                    return refresh(app, s, idx);
                }
                return Ok(Some(json!({"object_id":object,"items":rows})));
            }
            let present: Vec<_> = selected.into_iter().filter(|id| items.iter().any(|t| t.item_id == *id)).collect();
            if present.is_empty() {
                return Err(missing("requested items absent"));
            }
            s["deleting"] = json!(present);
            for item in present {
                app.build.remove_item(w, idx, item);
            }
        }
        "object.addContents" => {
            if let Some(sent) = s["sent"].as_array() {
                let mut waiting = false;
                let mut used = std::collections::HashSet::new();
                let rows: Vec<_> = sent
                    .iter()
                    .map(|row| {
                        if row.get("result").is_some() {
                            return row.clone();
                        }
                        let found = items.iter().any(|t| {
                            !s["before"].as_array().is_some_and(|v| v.contains(&json!(t.item_id)))
                                && t.name == row["name"]
                                && used.insert(t.item_id)
                        });
                        waiting |= !found;
                        json!({"item_id":row["item_id"],"name":row["name"],"result":if found{"added"}else{"not_found"}})
                    })
                    .collect();
                if waiting && elapsed(s) < 20000 {
                    return refresh(app, s, idx);
                }
                return Ok(Some(json!({"object_id":object,"items":rows})));
            }
            let selected = ids(a, "item_ids", 32)?;
            let mut drops = Vec::new();
            let mut sent = Vec::new();
            for u in selected {
                let Some(item) = w.inventory.items.get(&u) else {
                    sent.push(json!({"item_id":u,"result":"missing"}));
                    continue;
                };
                if let Ok(mut allowed) = contents_drop::plan(w, &[u], idx, true, contents_drop::Target::Panel)
                    && allowed.len() == 1
                {
                    drops.append(&mut allowed);
                    sent.push(json!({"item_id":u,"name":item.name}));
                } else {
                    sent.push(json!({"item_id":u,"name":item.name,"result":"permission"}));
                }
            }
            if drops.is_empty() {
                return Err(denied("no transferable items"));
            }
            for drop in &mut drops {
                if let BuildCmd::RezScript { enabled, .. } = &mut drop.command {
                    *enabled = a["running"] != false;
                }
                if !w.rlva_allows_build(&drop.command) {
                    return Err(denied("drop blocked"));
                }
            }
            s["sent"] = json!(sent);
            s["before"] = json!(items.iter().map(|t| t.item_id).collect::<Vec<_>>());
            app.build.drop_inventory(&mut app.world, idx, drops);
        }
        "object.copyContents" => {
            if let Some(sent) = s["sent"].as_array() {
                let mut rows = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let mut waiting = false;
                for r in sent {
                    if r.get("folder").is_none() {
                        rows.push(r.clone());
                        continue;
                    }
                    let folder = id(r, "folder")?;
                    let item = w.inventory.items.values().find(|t| {
                        t.parent == folder
                            && r["name"] == t.name
                            && !r["before"].as_array().is_some_and(|v| v.contains(&json!(t.id)))
                            && seen.insert(t.id)
                    });
                    waiting |= item.is_none();
                    rows.push(json!({"item_id":r["item_id"],"name":r["name"],"result":if item.is_some(){r["result"].as_str().unwrap_or("copied")}else{"not_found"},"new_item_id":item.map(|t|t.id)}));
                }
                if waiting && elapsed(s) < 20000 {
                    return Ok(None);
                }
                return Ok(Some(json!({"object_id":object,"items":rows})));
            }
            let selected = if a.get("item_ids").is_none() {
                items.iter().map(|t| t.item_id).collect()
            } else {
                ids(a, "item_ids", 32)?
            };
            if selected.len() > 32 {
                return Err(invalid("copy at most 32 items"));
            }
            let mut sent = Vec::new();
            let mut commands = Vec::new();
            for u in selected {
                let Some(item) = items.iter().find(|t| t.item_id == u) else {
                    sent.push(json!({"item_id":u,"result":"missing"}));
                    continue;
                };
                let Ok(kind) = app.build.task_transfer_kind(w, object, item) else {
                    sent.push(json!({"item_id":u,"name":item.name,"result":"permission"}));
                    continue;
                };
                let folder = match a["dest"].as_str() {
                    None => actions::system(&w.inventory, item.asset_type as i32).unwrap_or(w.inventory.root),
                    Some("root") => w.inventory.root,
                    _ => id(a, "dest")?,
                };
                if !task_inventory::destination(&w.inventory, folder, item) || !w.rlva_wear_locks().folder_allows(folder, true) {
                    sent.push(json!({"item_id":u,"name":item.name,"result":"destination"}));
                    continue;
                }
                let before: Vec<_> = w
                    .inventory
                    .items
                    .values()
                    .filter(|t| t.parent == folder && t.name == item.name)
                    .map(|t| t.id)
                    .collect();
                sent.push(json!({"item_id":u,"folder":folder,"name":item.name,"before":before,"result":if kind==task_inventory::TransferKind::Copy{"copied"}else{"moved"}}));
                commands.push(BuildCmd::MoveTaskInventory {
                    handle,
                    local_id,
                    item_id: u,
                    folder_id: folder,
                });
            }
            if commands.is_empty() {
                return Err(denied("no transferable items"));
            }
            for cmd in commands {
                build_cmd(app, cmd)?;
            }
            s["sent"] = json!(sent);
            return Ok(None);
        }
        _ => return Err(invalid("unknown contents operation")),
    }
    if s.get("sent").is_none() {
        s["sent"] = json!(true);
    }
    app.build.request_contents(&app.world, idx, true);
    app.flush_build();
    Ok(None)
}
fn elapsed(state: &Value) -> u64 {
    millis().saturating_sub(state["at"].as_u64().unwrap_or(0))
}
fn refresh(app: &mut App, s: &mut Value, idx: usize) -> Result<Option<Value>, Error> {
    if millis().saturating_sub(s["refresh"].as_u64().unwrap_or(0)) > 1200 {
        s["refresh"] = json!(millis());
        app.build.request_contents(&app.world, idx, true);
        app.flush_build();
    }
    Ok(None)
}
// A UUID selects only an inventory entry, even if another script is named
// after that UUID. Resolve the whole selection before sending any resets.
fn reset_targets<'a>(all: &'a [(usize, TaskItem)], args: &Value) -> Result<Vec<&'a (usize, TaskItem)>, Error> {
    let selector = args["script"].as_str();
    let item = if args.get("item_id").is_some() {
        if selector.is_some() {
            return Err(invalid("Specify either item_id or script"));
        }
        Some(id(args, "item_id")?)
    } else {
        selector.and_then(|v| Uuid::parse_str(v).ok())
    };
    if item.is_some_and(|v| v.is_nil()) || selector.is_some_and(|v| v.trim().is_empty()) {
        return Err(invalid("Expected a script name or non-zero item UUID"));
    }
    let targets: Vec<_> = all
        .iter()
        .filter(|(_, t)| {
            t.asset_type == 10
                && match item {
                    Some(uuid) => t.item_id == uuid,
                    None => selector.is_none_or(|v| v == t.name),
                }
        })
        .collect();
    if targets.is_empty() {
        return Err(missing("No matching script in this object or link"));
    }
    if (item.is_some() || selector.is_some()) && targets.len() > 1 {
        return Err(invalid("Multiple scripts match. Specify a link or unique item_id"));
    }
    Ok(targets)
}

fn script_action(
    app: &mut App,
    name: &str,
    a: &Value,
    s: &mut Value,
    object: Uuid,
    all: &[(usize, TaskItem)],
) -> Result<Option<Value>, Error> {
    let w = &app.world;
    let mut commands = Vec::new();
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    let family = build::family(w, w.objects.linkset_root(target(w, a)?));
    let targets = if name == "object.resetScripts" {
        reset_targets(all, a)?
    } else {
        all.iter()
            .filter(|(_, t)| t.asset_type == 10 && a["script"].as_str().is_none_or(|v| match_item(t, v)))
            .collect()
    };
    for (i, t) in targets {
        let o = prim(w, *i)?;
        let object_id = o.full_id;
        let item_id = t.item_id;
        let handle = o.key.region;
        if name != "object.getScriptsRunning" && actions::task_agent_mask(t, w.agent_id) & perm::MODIFY == 0 {
            skipped.push(item_id);
            continue;
        }
        match name {
            "object.resetScripts" => commands.push(BuildCmd::ScriptReset {
                handle,
                object_id,
                item_id,
            }),
            "object.setScriptsRunning" => commands.push(BuildCmd::SetScriptRunning {
                handle,
                object_id,
                item_id,
                running: a["running"].as_bool().ok_or_else(|| invalid("running required"))?,
            }),
            _ => {}
        }
        commands.push(BuildCmd::GetScriptRunning {
            handle,
            object_id,
            item_id,
        });
        rows.push(json!({"object_id":object_id,"link":family.iter().position(|j|j==i).unwrap_or(0)+1,"item_id":item_id,"name":t.name}));
    }
    if name == "object.resetScripts" && rows.is_empty() {
        return Err(denied("No matching script has modify permission"));
    }
    if commands.len() > 512 {
        return Err(invalid("too many scripts"));
    }
    for cmd in commands {
        if let BuildCmd::GetScriptRunning { object_id, item_id, .. } = &cmd {
            app.build.contents.running.remove(&(*object_id, *item_id));
        }
        build_cmd(app, cmd)?;
    }
    // Inventory can change while the region answers. Only report the
    // original targets and never resubmit a reset on a later poll.
    s["result"] = json!({"object_id":object,"scripts":rows,"reset":if name=="object.resetScripts"{rows.len()}else{0},"skipped":skipped});
    script_readback(app, s)
}

fn script_readback(app: &App, s: &mut Value) -> Result<Option<Value>, Error> {
    let mut waiting = false;
    for row in s["result"]["scripts"].as_array_mut().expect("script result rows") {
        let key = (id(row, "object_id")?, id(row, "item_id")?);
        let status = app.build.contents.running.get(&key);
        waiting |= status.is_none();
        row["running"] = json!(status.map(|v| v.0));
        row["mono"] = json!(status.and_then(|v| v.1).map(|vm| vm == CompileTarget::Mono));
    }
    if waiting && elapsed(s) < 10000 {
        return Ok(None);
    }
    Ok(Some(s["result"].take()))
}
fn experience(app: &mut App, a: &Value, s: &mut Value, idx: usize, items: &[TaskItem]) -> Result<Option<Value>, Error> {
    let w = &app.world;
    let o = prim(w, idx)?;
    let item = id(a, "item_id")?;
    let t = items
        .iter()
        .find(|t| t.item_id == item && t.asset_type == 10)
        .ok_or_else(|| missing("missing script"))?;
    let mask = perm::COPY | perm::MODIFY;
    if actions::task_agent_mask(t, w.agent_id) & mask != mask || !w.rlva_can_save_script(o.full_id) || w.rlva_task_open_blocked(idx, 10) {
        return Err(denied("script access denied"));
    }
    let xp = if a["experience_id"] == "none" {
        Uuid::nil()
    } else {
        id(a, "experience_id")?
    };
    if !xp.is_nil()
        && !w
            .experiences
            .lists
            .get(&aurora_net::experience::ExperienceListKind::Contributor)
            .and_then(Option::as_ref)
            .is_some_and(|list| list.contains(&xp))
    {
        return Err(denied("call experience.list first and choose a contributor experience"));
    }
    let target = ScriptTarget { object: o.full_id, item };
    let handle = o.key.region;
    let scripts = &mut app.mcp.objects.scripts;
    if s.get("save").is_some() {
        let request = id(s, "save")?;
        let Some(result) = scripts.saving.remove(&request) else {
            return Err(missing("request expired"));
        };
        let Some(reply) = result.1 else {
            scripts.saving.insert(request, result);
            return Ok(None);
        };
        let saved = reply.map_err(|_| denied("script update failed"))?;
        return Ok(Some(
            json!({"object_id":target.object,"item_id":item,"name":t.name,"experience_id":xp,"running":s["running"],"target":s["target"],"compiled":saved.compiled,"errors":saved.errors}),
        ));
    }
    if s.get("load").is_none() {
        scripts.loading.retain(|_, v| v.0.elapsed().as_secs() < 35);
        scripts.saving.retain(|_, v| v.0.elapsed().as_secs() < 35);
        let request = Uuid::new_v4();
        scripts.loading.insert(request, (Instant::now(), None));
        s["load"] = json!(request);
        s["asset"] = json!(t.asset_id);
        send(
            app,
            NetCommand::LoadScript {
                request,
                target,
                handle,
                owner: t.owner_id,
                asset: t.asset_id,
            },
        )?;
        return Ok(None);
    }
    let Some((running, vm)) = app.build.contents.running.get(&(target.object, item)) else {
        return Ok(None);
    };
    let running = a["running"].as_bool().unwrap_or(*running);
    let compile = match a["target"].as_str() {
        Some("mono") => CompileTarget::Mono,
        Some("lsl2") => CompileTarget::Lsl2,
        Some("lsl-luau") => CompileTarget::LslLuau,
        Some("luau") => CompileTarget::Luau,
        None => vm.unwrap_or_else(|| CompileTarget::for_item(t.flags)),
        _ => return Err(invalid("invalid compiler")),
    };
    if s["asset"] != json!(t.asset_id) {
        return Err(denied("script changed while loading"));
    }
    let Some(source) = scripts.loading.get_mut(&id(s, "load")?).and_then(|v| v.1.take()) else {
        return Ok(None);
    };
    let request = Uuid::new_v4();
    s["save"] = json!(request);
    s["running"] = json!(running);
    s["target"] = json!(compile.name());
    scripts.saving.insert(request, (Instant::now(), None));
    send(
        app,
        NetCommand::SaveScript {
            request,
            target,
            handle,
            source: source.map_err(|_| denied("script load failed"))?,
            options: ScriptOptions {
                running,
                compile,
                experience: xp,
            },
        },
    )?;
    Ok(None)
}

#[cfg(test)]
mod reset_tests {
    use super::*;
    #[test]
    fn reset_resolves_one_script_before_sending_or_all_by_default() {
        let script = |name: &str| TaskItem {
            name: name.into(),
            item_id: Uuid::new_v4(),
            asset_type: 10,
            ..Default::default()
        };
        let first = script("main");
        let key = first.item_id;
        let all = vec![
            (1, first),
            (2, script("main")),
            (3, script(&key.to_string())),
            (
                3,
                TaskItem {
                    asset_type: 7,
                    ..script("note")
                },
            ),
        ];
        let args = json!({"object_id":Uuid::new_v4(),"item_id":key});
        assert!(valid(schema("object.resetScripts").unwrap(), &args));
        for a in [args, json!({"script":key}), json!({"script":"main","link":1})] {
            let scope = if a.get("link").is_some() { &all[..1] } else { &all };
            assert_eq!(reset_targets(scope, &a).unwrap(), vec![&all[0]]);
        }
        assert_eq!(reset_targets(&all, &json!({})).unwrap().len(), 3);
        for a in [
            json!({"script":"main"}),
            json!({"script":"note"}),
            json!({"script":""}),
            json!({"item_id":"bad"}),
            json!({"item_id":key,"script":"main"}),
            json!({"item_id":Uuid::new_v4()}),
        ] {
            assert!(reset_targets(&all, &a).is_err());
        }
    }
}
