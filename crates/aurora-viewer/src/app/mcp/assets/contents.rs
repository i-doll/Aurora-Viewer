// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_inventory.cpp, newview/idmcptools_appearance.cpp,
//   newview/idmcptools_contents.cpp, newview/idmcptools_gesture.cpp,
//   newview/idmcptools_wearable.cpp, newview/idmcptools_manage.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! Inventory and object documents. Requests are bound to an item, its
//! current asset revision and (for task contents) the containing prim.
use super::*;
use aurora_net::{
    RegionHandle,
    build::BuildCmd,
    inventory::notecard::{FIRST_EMBEDDED_CHAR, Notecard},
    scripts::{CompileTarget, ScriptOptions, ScriptTarget},
};
use base64::{Engine, engine::general_purpose::STANDARD};

pub(super) fn observe(event: &NetEvent, state: &mut Value) {
    let req = request(state);
    let matches = |item: Uuid, object: Uuid| state["item"] == json!(item) && state["object"] == json!(object);
    match event {
        NetEvent::InventoryPreview { item, asset, result } if matches(*item, Uuid::nil()) && state["asset"] == json!(asset) => match result
        {
            Ok(data) => state["bytes"] = json!(STANDARD.encode(data)),
            Err(_) => state["failed"] = json!(true),
        },
        NetEvent::TaskNotecardPreview {
            item,
            object,
            asset,
            result,
        } if matches(*item, *object) && state["asset"] == json!(asset) => match result {
            Ok(data) => state["bytes"] = json!(STANDARD.encode(data)),
            Err(_) => state["failed"] = json!(true),
        },
        NetEvent::TaskNotecardSaved { request, result, .. } if req == Some(*request) => {
            if result.is_ok() {
                state["result"] = json!({"accepted":true})
            } else {
                state["failed"] = json!(true)
            }
        }
        NetEvent::ScriptLoaded { request, result, .. } if req == Some(*request) => match result {
            Ok(text) => state["source"] = json!(text),
            Err(_) => state["failed"] = json!(true),
        },
        NetEvent::ScriptSaved { request, result, .. } if req == Some(*request) => match result {
            Ok(r) => state["result"] = json!({"accepted":true,"compiled":r.compiled,"errors":r.errors}),
            Err(_) => state["failed"] = json!(true),
        },
        NetEvent::ScriptRunning {
            object_id,
            item_id,
            running,
            compile,
        } if matches(*item_id, *object_id) => {
            state["running"] = json!(running);
            state["compile"] = json!(compile.map(|c| c.name()));
        }
        NetEvent::ScriptExperiences { request, result, .. } if req == Some(*request) => match result.associated.as_ref() {
            Ok(association) => state["association"] = json!(association),
            Err(_) => state["failed"] = json!(true),
        },
        _ => {}
    }
}

pub(super) fn download(
    app: &mut App,
    state: &mut Value,
    it: InvItem,
    object: Uuid,
    handle: RegionHandle,
) -> Result<Option<Vec<u8>>, Error> {
    if let Some(data) = state.get("bytes").and_then(Value::as_str) {
        if state["asset"] != json!(it.asset_id) || state["item"] != json!(it.id) || state["object"] != json!(object) {
            return Err(busy("asset changed during download"));
        }
        return STANDARD.decode(data).map(Some).map_err(|_| invalid("invalid document data"));
    }
    if state.get("item").is_none() {
        *state = json!({"item":it.id,"asset":it.asset_id,"object":object});
        if object.is_nil() {
            app.send(NetCommand::PreviewInventoryItem(it))
        } else {
            app.send(NetCommand::PreviewTaskNotecard {
                handle,
                object,
                item: Box::new(it),
            })
        }
    }
    Ok(None)
}

fn read_note(note: &Notecard) -> Value {
    let mut text = String::new();
    let mut items = Vec::new();
    let mut positions = std::collections::HashMap::new();
    for ch in note.text.chars() {
        if let Some(entry) = note.attachment(ch) {
            let idx = positions.entry(ch).or_insert_with(|| {
                let index = items.len();
                items.push(
                    json!({"index":index,"item_id":entry.item.id,"name":entry.item.name,"asset_type":asset_name(entry.item.asset_type)}),
                );
                index
            });
            text.push_str(&format!("{{{{item:{idx}}}}}"));
        } else {
            text.push(ch)
        }
    }
    json!({"text":text,"has_embedded_items":!items.is_empty(),"embedded_items":items})
}

fn write_note(inv: &Inventory, mut note: Notecard, a: &Value) -> Result<Vec<u8>, Error> {
    let mut text = a["text"].as_str().ok_or_else(|| invalid("notecard text required"))?.to_owned();
    if text.chars().any(|ch| u32::from(ch) >= FIRST_EMBEDDED_CHAR) {
        return Err(invalid("use {{item:N}} markers for embedded items"));
    }
    let mut markers = vec![];
    if let Some(entries) = a["embedded_item_ids"].as_array() {
        note = Notecard::default();
        let mut tmp = String::new();
        for (pos, entry) in entries.iter().enumerate() {
            let item = entry
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok())
                .and_then(|id| inv.items.get(&id))
                .ok_or_else(|| missing("embedded item not found"))?;
            if rules::held(inv, item) & rules::FULL != rules::FULL {
                return Err(denied("embedded items require full permissions"));
            }
            markers.push(note.insert_attachment(&mut tmp, pos, item).map_err(denied)?);
        }
    } else {
        for c in note.text.chars() {
            if note.attachment(c).is_some() && !markers.contains(&c) {
                markers.push(c);
            }
        }
    }
    for (n, marker) in markers.into_iter().enumerate() {
        text = text.replace(&format!("{{{{item:{n}}}}}"), &marker.to_string());
    }
    if text.contains("{{item:") {
        return Err(invalid("unknown embedded item marker"));
    }
    note.encode(&text).map_err(invalid)
}

struct Document {
    it: InvItem,
    object: Uuid,
    handle: RegionHandle,
}
fn resolve(app: &mut App, a: &Value, state: &mut Value, script: bool, write: bool) -> Result<Option<Document>, Error> {
    let w = &app.world;
    let kind = if script { 10 } else { 7 };
    let need = rules::COPY | if script || write { rules::MODIFY } else { 0 };
    if a.get("object_id").is_none() {
        let it = rules::original(&w.inventory, id(a, "item_id")?)
            .and_then(|oid| w.inventory.items.get(&oid))
            .filter(|i| i.asset_type == kind)
            .ok_or_else(|| missing("document not found"))?;
        if rules::held(&w.inventory, it) & need != need || (write && !crate::world::inventory::preview::can_edit(&w.inventory, it.id, 0)) {
            return Err(denied("document permission denied"));
        }
        return Ok(Some(Document {
            it: it.clone(),
            object: Uuid::nil(),
            handle: w.main_region.unwrap_or_default(),
        }));
    }
    if a.get("item_id").is_some() {
        return Err(invalid("supply an object or an inventory item, not both"));
    }
    if w.rlva.has("interact") {
        return Err(blocked(app, "interact"));
    }
    let idx = super::super::objects::target(w, a)?;
    super::super::objects::check_edit(app, idx)?;
    let prim = w.objects.get(idx).ok_or_else(|| missing("object not found"))?;
    if !app.build.can_modify(w, idx) || !app.build.contents_items_editable(w, idx) {
        return Err(denied("object is not editable"));
    }
    let object = prim.full_id;
    // A previous build session can leave cached contents. Fetch once per
    // call before resolving a name, then keep the same prim through save.
    if state.is_null() {
        *state = json!({"object":object});
        app.build.request_contents(w, idx, true);
        app.flush_build();
        return Ok(None);
    }
    if state["object"] != json!(object) {
        return Err(busy("link changed during task inventory request"));
    }
    let Some(list) = app.build.contents.objects.get(&object).filter(|l| !l.loading && l.generation != 0) else {
        return Ok(None);
    };
    let key = string(a, "item")?;
    let task = list
        .items
        .iter()
        .find(|it| i32::from(it.asset_type) == kind && (it.name == key || key.parse() == Ok(it.item_id)))
        .ok_or_else(|| missing("document not in object"))?;
    let it = task.to_inv_item().ok_or_else(|| missing("not a document"))?;
    let group = w.groups.group(&it.group_id).filter(|_| !it.group_id.is_nil());
    let manipulate = group.is_some_and(|g| g.powers & (1 << 38) != 0);
    let held = if script {
        rules::task_script_mask(task, w.agent_id, group.is_some(), manipulate)
    } else {
        rules::task_notecard_mask(&it, w.agent_id, group.is_some(), manipulate)
    };
    if held & need != need {
        return Err(denied("object document permission denied"));
    }
    Ok(Some(Document {
        it,
        object,
        handle: prim.key.region,
    }))
}

fn script_call(app: &mut App, a: &Value, state: &mut Value, doc: Document, write: bool) -> Step {
    let Document { it, object, handle } = doc;
    let target = ScriptTarget { object, item: it.id };
    if state.get("item").is_some()
        && (state["item"] != json!(it.id) || state["object"] != json!(object) || state["asset"] != json!(it.asset_id))
    {
        return Err(busy("script changed during request"));
    }
    if !write {
        if let Some(text) = state.get("source") {
            return Ok(Some(json!({"text":text})));
        }
        if state.get("request").is_none() {
            let request = Uuid::new_v4();
            *state = json!({"request":request,"item":it.id,"object":object,"asset":it.asset_id,"next":"source"});
            app.send(NetCommand::LoadScript {
                request,
                target,
                handle,
                owner: it.owner,
                asset: it.asset_id,
            });
        }
        return Ok(None);
    }
    let source = a["text"]
        .as_str()
        .filter(|s| s.len() <= aurora_net::scripts::MAX_SOURCE && !s.contains('\0'))
        .ok_or_else(|| invalid("invalid source text"))?;
    let (running, experience) = if object.is_nil() {
        (false, Uuid::nil())
    } else {
        if state.get("request").is_none() {
            let request = Uuid::new_v4();
            *state = json!({"request":request,"item":it.id,"object":object,"asset":it.asset_id,"next":"metadata"});
            app.send(NetCommand::Build(BuildCmd::GetScriptRunning {
                handle,
                object_id: object,
                item_id: it.id,
            }));
            app.send(NetCommand::LoadScriptExperiences { request, target, handle });
        }
        let Some(running) = state["running"].as_bool() else {
            return Ok(None);
        };
        let Some(experience) = state["association"].as_str().and_then(|v| v.parse::<Uuid>().ok()) else {
            return Ok(None);
        };
        (running, experience)
    };
    let compile = match a["target"].as_str().or_else(|| state["compile"].as_str()) {
        Some("lsl2") => CompileTarget::Lsl2,
        Some("mono") => CompileTarget::Mono,
        Some("luau") => CompileTarget::Luau,
        Some("lsl-luau") => CompileTarget::LslLuau,
        None => CompileTarget::for_item(it.flags),
        _ => return Err(invalid("unsupported compiler")),
    };
    if matches!(compile, CompileTarget::Luau | CompileTarget::LslLuau) && !app.world.regions.get(&handle).is_some_and(|r| r.lua_scripts) {
        return Err(denied("region does not support Luau"));
    }
    if !object.is_nil() && !app.world.rlva_can_save_script(object) {
        return Err(blocked(app, "editobj"));
    }
    let request = Uuid::new_v4();
    *state = json!({"request":request});
    app.send(NetCommand::SaveScript {
        request,
        target,
        handle,
        options: ScriptOptions {
            compile,
            running,
            experience,
        },
        source: source.into(),
    });
    Ok(None)
}

pub(super) fn call(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Step {
    let script = name.starts_with("script.");
    let write = name.ends_with(".write");
    let Some(doc) = resolve(app, a, state, script, write)? else {
        return Ok(None);
    };
    if script {
        return script_call(app, a, state, doc, write);
    }
    let Document { it, object, handle } = doc;
    let item = it.id;
    let note = if write && a.get("embedded_item_ids").is_some() {
        Notecard::default()
    } else {
        let Some(bytes) = download(app, state, it, object, handle)? else {
            return Ok(None);
        };
        if bytes.is_empty() {
            Notecard::default()
        } else {
            Notecard::decode(&bytes).map_err(invalid)?
        }
    };
    if !write {
        return Ok(Some(read_note(&note)));
    }
    let data = write_note(&app.world.inventory, note, a)?;
    let request = Uuid::new_v4();
    *state = json!({"request":request});
    let cmd = if object.is_nil() {
        NetCommand::SaveInventoryContent {
            request,
            item,
            asset_type: 7,
            lua: false,
            data,
        }
    } else {
        NetCommand::SaveTaskNotecard {
            request,
            handle,
            object,
            item,
            data,
        }
    };
    app.send(cmd);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_replacement_is_reversible_and_cannot_expose_an_asset_id() {
        let mut inv = Inventory {
            owner: Uuid::new_v4(),
            ..Default::default()
        };
        let item = InvItem {
            id: Uuid::new_v4(),
            owner: inv.owner,
            asset_type: 0,
            asset_id: Uuid::new_v4(),
            owner_mask: rules::FULL,
            next_owner_mask: rules::FULL,
            base_mask: rules::FULL,
            ..Default::default()
        };
        inv.add_items(vec![item.clone()]);
        let text = "a{{item:0}}b{{item:0}}";
        let args = json!({"text":text,"embedded_item_ids":[item.id]});
        let bytes = write_note(&inv, Notecard::default(), &args).unwrap();
        let result = read_note(&Notecard::decode(&bytes).unwrap());
        assert_eq!(result["text"], text);
        assert!(!result.to_string().contains(&item.asset_id.to_string()));
        assert!(write_note(&inv, Notecard::default(), &json!({"text":"{{item:999}}"})).is_err());
    }
}
