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

//! Inventory MCP calls. State belongs to one caller and is dropped at logout.
//! Only the viewer thread can submit an effect. The network observer records
//! the matching answer and never submits a second operation.
use super::*;
use crate::world::{
    appearance,
    inventory::{FetchState, Inventory, actions as rules},
};
use aurora_net::{
    NetEvent,
    inventory::{
        InvItem,
        operations::{Mutation, NewItem, Operation},
    },
};
use std::collections::HashSet;

mod contents;
mod edits;
mod gestures;
mod wearable;

type Step = Result<Option<Value>, Error>;

fn ids(a: &Value) -> Result<Vec<Uuid>, Error> {
    let list = a["item_ids"]
        .as_array()
        .filter(|v| !v.is_empty() && v.len() <= 512)
        .ok_or_else(|| invalid("expected 1 to 512 item_ids"))?;
    list.iter()
        .map(|v| {
            v.as_str()
                .and_then(|s| s.parse::<Uuid>().ok())
                .filter(|x| !x.is_nil())
                .ok_or_else(|| invalid("bad item UUID"))
        })
        .collect()
}

pub(super) fn gate(app: &App, name: &str, a: &Value) -> Result<(), Error> {
    let world = &app.world;
    let r = &world.rlva;
    if r.has("showinv") {
        return Err(blocked(app, "showinv"));
    }
    for (prefix, rule) in [("script.", "viewscript"), ("notecard.", "viewnote")] {
        if name.starts_with(prefix) && r.has(rule) {
            return Err(blocked(app, rule));
        }
    }
    if (name.ends_with(".write") || name.ends_with(".create") || name == "inventory.setPermissions") && r.has("edit") {
        return Err(blocked(app, "edit"));
    }
    if name == "wearable.write" && r.has("editappearance") {
        return Err(blocked(app, "editappearance"));
    }
    if name == "gesture.play" && r.has("sendgesture") {
        return Err(blocked(app, "sendgesture"));
    }
    if name.starts_with("inventory.give") && !r.allows("share", string(a, "to_agent")?) {
        return Err(blocked(app, "share"));
    }
    if let Some(object) = a.get("object_id").and_then(Value::as_str).and_then(|s| s.parse().ok())
        && let Some(i) = world.objects.index_of_uuid(&object)
        && (!world.rlva_can_edit(i) || world.rlva_locked_attachment(i))
    {
        return Err(blocked(app, "editobj"));
    }
    if matches!(name, "appearance.wearItems" | "appearance.detachItems") {
        let locks = world.rlva_wear_locks();
        for item in ids(a)? {
            if name == "appearance.detachItems" {
                let target = rules::original(&world.inventory, item).unwrap_or(item);
                if !locks.can_remove(target) || !world.rlva_can_remove(target, Uuid::nil()) {
                    return Err(blocked(app, "detach"));
                }
            } else {
                let wear = locks.wear(&world.inventory, item, 0);
                if !(if a["replace"] == true { wear.replace } else { wear.add }) {
                    return Err(blocked(app, "addattach"));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn folder(inv: &Inventory, spec: &str) -> Result<Uuid, Error> {
    let id = match spec.to_ascii_lowercase().as_str() {
        "root" | "my_inventory" => Some(inv.root),
        "cof" | "current_outfit" => appearance::cof(inv),
        "outfits" | "my_outfits" => rules::system(inv, 48),
        "library" => Some(inv.lib_root),
        "trash" => rules::system(inv, 14),
        "textures" | "texture" => rules::system(inv, 0),
        "sounds" | "sound" => rules::system(inv, 1),
        "objects" | "object" => rules::system(inv, 6),
        "animations" | "animation" => rules::system(inv, 20),
        "materials" | "material" => rules::system(inv, 57),
        _ => spec.parse().ok(),
    };
    id.filter(|id| !id.is_nil() && inv.folders.contains_key(id))
        .ok_or_else(|| missing("inventory folder not found"))
}

fn asset_name(ty: i32) -> &'static str {
    match ty {
        0 => "texture",
        1 => "sound",
        2 => "calling card",
        3 => "landmark",
        5 => "clothing",
        6 => "object",
        7 => "notecard",
        10 => "script",
        13 => "body part",
        20 => "animation",
        21 => "gesture",
        24 => "link",
        25 => "folder link",
        49 => "mesh",
        56 => "settings",
        57 => "material",
        _ => "unknown",
    }
}
fn item_json(inv: &Inventory, it: &InvItem, worn: &HashSet<Uuid>) -> Value {
    let link = matches!(it.asset_type, 24 | 25);
    let mut o = json!({"id":it.id,"name":it.name,"asset_type":asset_name(it.asset_type),"is_link":link,"worn":worn.contains(&it.id)||(link&&worn.contains(&it.asset_id))});
    o["item_id"] = json!(it.id);
    // Apply the inventory menu's type and permission checks without admin overrides.
    o["asset_id"] = json!(crate::ui::inventory::copyable_asset_uuid(inv, it, false));
    // Inventory link targets identify entries, not the underlying asset.
    if link {
        o["linked_id"] = json!(it.asset_id)
    }
    o
}
fn folder_json(f: &crate::world::inventory::Folder) -> Value {
    let kind = match f.info.type_default {
        8 => "root_inv",
        14 => "trash",
        46 => "current",
        47 => "outfit",
        48 => "my_otfts",
        -1 => "none",
        x => asset_name(x),
    };
    json!({"id":f.info.id,"name":f.info.name,"folder_type":kind,"is_folder":true})
}
fn worn(app: &App) -> HashSet<Uuid> {
    crate::ui::appearance::items::worn_labels(&app.world).into_keys().collect()
}
fn search(app: &App, a: &Value) -> Reply {
    let inv = &app.world.inventory;
    let needle = string(a, "name")?.to_lowercase();
    let limit = a["limit"].as_u64().unwrap_or(100).clamp(1, 500) as usize;
    let lib = a["root"] == "library";
    let worn = worn(app);
    let mut categories = inv
        .folders
        .values()
        .filter(|f| f.library == lib && f.info.name.to_lowercase().contains(&needle))
        .take(limit + 1)
        .map(folder_json)
        .collect::<Vec<_>>();
    let mut items = inv
        .items
        .values()
        .filter(|i| i.name.to_lowercase().contains(&needle) && inv.folders.get(&i.parent).is_some_and(|f| f.library == lib))
        .take(limit + 1)
        .map(|it| item_json(inv, it, &worn))
        .collect::<Vec<_>>();
    let truncated = items.len() > limit || categories.len() > limit;
    categories.truncate(limit);
    items.truncate(limit);
    Ok(json!({"items":items,"categories":categories,"truncated":truncated}))
}
fn fetched(app: &mut App, f: Uuid) -> Result<bool, Error> {
    let inv = &mut app.world.inventory;
    match inv.folders.get(&f).ok_or_else(|| missing("folder not found"))?.state {
        FetchState::Fetched => Ok(true),
        FetchState::Failed => Err(busy("folder fetch failed")),
        _ => {
            inv.request(f);
            Ok(false)
        }
    }
}

fn view(app: &mut App, name: &str, a: &Value) -> Step {
    let inv = &app.world.inventory;
    let key = match name {
        "inventory.getFolder" => string(a, "folder")?,
        "appearance.getWorn" => "cof",
        _ => "outfits",
    };
    let f = folder(inv, key)?;
    if !fetched(app, f)? {
        return Ok(None);
    }
    let inv = &app.world.inventory;
    let dir = &inv.folders[&f];
    let children = dir.children.iter().filter_map(|id| inv.folders.get(id));
    if name == "appearance.listOutfits" {
        let outfits = inv
            .folders
            .values()
            .filter(|x| x.info.type_default == appearance::FT_OUTFIT && rules::under(inv, x.info.id, f))
            .map(|x| json!({"id":x.info.id,"name":x.info.name}))
            .collect::<Vec<_>>();
        return Ok(Some(json!({"outfits":outfits})));
    }
    if name == "appearance.getWorn" {
        let items = appearance::folder_links(inv, f)
            .into_iter()
            .filter(|l| !l.folder)
            .map(|l| {
                let it = inv.items.get(&l.target);
                json!({"id":l.target,"item_id":l.target,"asset_id":it.and_then(|i| crate::ui::inventory::copyable_asset_uuid(inv,i,false)),"name":it.map_or("",|i|i.name.as_str()),"asset_type":it.map(|i|asset_name(i.asset_type))})
            })
            .collect::<Vec<_>>();
        return Ok(Some(json!({"worn":items})));
    }
    let worn = worn(app);
    let items = dir
        .items
        .iter()
        .filter_map(|id| inv.items.get(id))
        .map(|i| item_json(inv, i, &worn))
        .collect::<Vec<_>>();
    Ok(Some(
        json!({"folder_id":f,"name":dir.info.name,"categories":children.map(folder_json).collect::<Vec<_>>(),"items":items}),
    ))
}

fn wear(app: &mut App, name: &str, a: &Value) -> Step {
    use appearance::Action;
    if app.appearance_ui.pending.is_some() {
        return Err(busy("outfit update in progress"));
    }
    let inv = &app.world.inventory;
    let (action, count) = if name == "appearance.wearOutfit" {
        let root = folder(inv, "outfits")?;
        let f = if let Some(spec) = a["folder"].as_str() {
            folder(inv, spec)?
        } else {
            appearance::descendant_named(inv, root, string(a, "name")?).ok_or_else(|| missing("outfit not found"))?
        };
        if inv.folders[&f].info.type_default != appearance::FT_OUTFIT || !rules::under(inv, f, root) {
            return Err(invalid("expected a saved outfit"));
        }
        let append = match a["mode"].as_str().unwrap_or("replace") {
            "replace" => false,
            "add" => true,
            _ => return Err(invalid("unknown wear mode")),
        };
        if !appearance::complete_for_wear(inv, f) {
            for cmd in appearance::prepare_contents(&mut app.world.inventory, app.world.agent_id, f) {
                app.send(cmd)
            }
            return Ok(None);
        }
        (Action::Wear(f, append), 1)
    } else {
        let items = ids(a)?;
        let n = items.len();
        if items.iter().any(|i| !inv.items.contains_key(i)) {
            return Err(missing("inventory item not found"));
        }
        (
            if name == "appearance.detachItems" {
                Action::RemoveItems(items)
            } else {
                Action::WearItems {
                    items,
                    replace: a["replace"] == true,
                    point: 0,
                }
            },
            n,
        )
    };
    let (change, _) =
        appearance::plan(inv, action.clone(), &app.world.outfit_attachment_points()).map_err(|_| denied("invalid outfit change"))?;
    if !app
        .world
        .rlva_outfit_allowed(&appearance::folder_links(inv, change.folder), &change.links, Uuid::nil())
    {
        return Err(blocked(app, "detach"));
    }
    app.apply_appearance_action(action);
    Ok(Some(json!({"accepted":true,"count":count})))
}

fn request(state: &Value) -> Option<Uuid> {
    state["request"].as_str()?.parse().ok()
}
pub(super) fn observe(event: &NetEvent, state: &mut Value) {
    if state.is_null() || state.get("result").is_some() || state["failed"] == true {
        return;
    }
    let req = request(state);
    let item = state["item"].as_str().and_then(|s| s.parse::<Uuid>().ok());
    match event {
        NetEvent::InventoryEdited { request, result } if req == Some(*request) => match result {
            Ok(r) => {
                let mut out = state["response"].clone();
                edits::readback(&mut out, r);
                if let Some(key) = state["folder"].as_str().and_then(|s| s.parse::<Uuid>().ok()) {
                    out["folder_id"] = json!(r.created.get(&key).unwrap_or(&key));
                }
                state["result"] = out;
            }
            Err(_) => state["failed"] = json!(true),
        },
        NetEvent::InventoryItemCopied { request, result }
        | NetEvent::WearableSaved { request, result }
        | NetEvent::InventoryContentSaved { request, result, .. }
            if req == Some(*request) =>
        {
            match result {
                Ok(it) => state["result"] = json!({"accepted":true,"item_id":it.id}),
                Err(_) => state["failed"] = json!(true),
            }
        }
        NetEvent::InventoryCreated(it)
            if state.get("created").is_none()
                && state["parent"] == json!(it.parent)
                && state["name"] == it.name
                && state["type"] == it.asset_type
                && state["owner"] == json!(it.owner)
                && state["wearable"].as_u64().is_none_or(|k| k == u64::from(it.flags & 255)) =>
        {
            state["created"] = json!(it.id);
        }
        NetEvent::InventoryItems(items) if items.iter().any(|it| Some(it.id) == item) => state["fetched"] = json!(true),
        NetEvent::InventoryItemsFailed { items, .. } | NetEvent::InventoryItemsMissing { items, .. }
            if item.is_some_and(|i| items.contains(&i)) =>
        {
            state["failed"] = json!(true)
        }
        NetEvent::GestureLoaded { item: id, asset, result } if Some(*id) == item && state["asset"] == json!(asset) => match result {
            Ok(g) => state["gesture"] = gestures::encode(g),
            Err(_) => state["failed"] = json!(true),
        },
        _ => contents::observe(event, state),
    }
}

pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Option<Reply> {
    inner(app, name, a, state).transpose()
}
fn inner(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Step {
    gate(app, name, a)?;
    if state["failed"] == true {
        return Err(missing("inventory or asset request failed"));
    }
    if let Some(result) = state.get("result") {
        return Ok(Some(result.clone()));
    }
    if let Some(created) = state["created"].as_str().and_then(|x| x.parse::<Uuid>().ok()) {
        let want_wear = name == "wearable.create" && a["wear"] != false;
        let requested =
            want_wear && app.appearance_ui.pending.is_none() && app.world.rlva_wear_locks().wear(&app.world.inventory, created, 0).add;
        if requested {
            app.apply_appearance_action(appearance::Action::WearItem {
                item: created,
                replace: false,
                point: 0,
            });
        }
        return Ok(Some(json!({"accepted":true,"item_id":created,"wear_requested":requested})));
    }
    if state.get("parent").is_some() || (state.get("request").is_some() && state.get("result").is_none() && state.get("next").is_none()) {
        return Ok(None);
    }
    match name {
        "inventory.getFolder" | "appearance.listOutfits" | "appearance.getWorn" => view(app, name, a),
        "inventory.search" => search(app, a).map(Some),
        "inventory.getItem" | "inventory.refresh" => {
            let item = id(a, "item_id")?;
            let inv = &app.world.inventory;
            if let Some(it) = inv.items.get(&item)
                && (name == "inventory.getItem" || state["fetched"] == true)
            {
                return Ok(Some(if name == "inventory.getItem" {
                    item_json(inv, it, &worn(app))
                } else {
                    json!({"refreshed":true,"has_asset":!it.asset_id.is_nil()})
                }));
            }
            if state.get("item").is_none() {
                let owner = if rules::library(inv, item) {
                    inv.lib_owner
                } else {
                    app.world.agent_id
                };
                *state = json!({"item":item});
                app.send(NetCommand::FetchItems { items: vec![item], owner });
            }
            Ok(None)
        }
        "inventory.createItem" | "gesture.create" | "wearable.create" => edits::create(app, name, a, state),
        "appearance.wearItems" | "appearance.detachItems" | "appearance.wearOutfit" => wear(app, name, a),
        _ if name.starts_with("inventory.") => edits::change(app, name, a, state),
        _ if name.starts_with("gesture.") => gestures::call(app, name, a, state),
        _ if name.starts_with("wearable.") => wearable::call(app, name, a, state),
        _ => contents::call(app, name, a, state),
    }
}

#[cfg(test)]
mod uuid_tests {
    use super::*;

    #[test]
    fn inventory_ids_keep_links_and_protected_assets_distinct() {
        let inv = Inventory {
            owner: Uuid::new_v4(),
            ..Default::default()
        };
        let mut item = InvItem {
            id: Uuid::new_v4(),
            asset_id: Uuid::new_v4(),
            owner: inv.owner,
            asset_type: 0,
            owner_mask: rules::FULL,
            ..Default::default()
        };
        let row = |it: &InvItem| item_json(&inv, it, &HashSet::new());
        let value = row(&item);
        assert_eq!(value["id"], json!(item.id));
        assert_eq!(value["item_id"], json!(item.id));
        assert_eq!(value["asset_id"], json!(item.asset_id));
        let hidden = |it: &InvItem| {
            let value = row(it);
            assert_eq!(value["item_id"], json!(it.id));
            assert_eq!(value.get("asset_id"), Some(&Value::Null));
            assert!(!value.to_string().contains(&it.asset_id.to_string()));
        };
        for bit in [rules::COPY, rules::MODIFY, rules::TRANSFER] {
            item.owner_mask = rules::FULL & !bit;
            hidden(&item);
        }
        item.owner_mask = rules::FULL;
        item.group_owned = true;
        hidden(&item);
        item.group_owned = false;
        item.owner = Uuid::new_v4();
        hidden(&item);
        item.owner = inv.owner;
        for kind in [6, 10] {
            item.asset_type = kind;
            hidden(&item);
        }
        for kind in [24, 25] {
            item.asset_type = kind;
            let value = row(&item);
            assert_eq!(value["linked_id"], json!(item.asset_id));
            assert!(value["asset_id"].is_null());
        }
        item.asset_type = 0;
        item.asset_id = Uuid::nil();
        hidden(&item);
    }
}
