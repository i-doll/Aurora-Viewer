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

//! Validate the same inventory plans as the viewer before handing them to
//! the existing inventory edit queue. Never send a second mutation on poll.
use super::*;
use aurora_llsd::llsd_map;

fn destination(inv: &Inventory, a: &Value, key: &str) -> Result<Uuid, Error> {
    let parent = folder(inv, string(a, key)?)?;
    if !rules::destination(inv, parent) || crate::world::marketplace::root(inv).is_some_and(|root| rules::under(inv, parent, root)) {
        return Err(denied("folder cannot receive inventory here"));
    }
    Ok(parent)
}

fn clean(a: &Value) -> Result<String, Error> {
    rules::clean_name(string(a, "name")?).map_err(|_| invalid("invalid inventory name"))
}

pub(super) fn create(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Step {
    let parent = destination(&app.world.inventory, a, "parent")?;
    let label = clean(a)?;
    let kind = match name {
        "gesture.create" => NewItem::Gesture,
        "wearable.create" => NewItem::Wearable(
            crate::world::inventory::wearable::kind_of(string(a, "type")?).ok_or_else(|| invalid("unknown wearable type"))?,
        ),
        _ => match string(a, "type")? {
            "notecard" => NewItem::Note,
            "script" => NewItem::Script,
            _ => return Err(invalid("expected notecard or script")),
        },
    };
    let check = NetCommand::CreateInventoryItem {
        parent,
        kind,
        name: label.clone(),
        permissions: None,
    };
    if !app.world.rlva_allows_command(&check, Uuid::nil()) {
        return Err(blocked(app, "attachthis"));
    }
    // InventoryCreated has no request ID. Two indistinguishable pending
    // creations must never claim the same incoming item.
    if app
        .mcp
        .pending
        .iter()
        .any(|p| p.state["parent"] == json!(parent) && p.state["name"] == label && p.state["type"] == kind.types().0)
    {
        return Err(busy("Another item with this name is being created here"));
    }
    let wearable = if let NewItem::Wearable(k) = kind { Some(k) } else { None };
    *state = json!({"type":kind.types().0,"parent":parent,"name":label,"owner":app.world.agent_id,"wearable":wearable});
    app.apply_inventory_action(crate::ui::inventory::InvAction::Create { parent, kind, name: label });
    Ok(None)
}

fn give(app: &mut App, name: &str, a: &Value) -> Step {
    let to = id(a, "to_agent")?;
    if to.is_nil() || to == app.world.agent_id {
        return Err(invalid("expected another resident"));
    }
    let is_folder = name == "inventory.giveFolder";
    let source = id(a, if is_folder { "folder_id" } else { "item_id" })?;
    if is_folder != app.world.inventory.folders.contains_key(&source) {
        return Err(missing("wrong inventory entry kind"));
    }
    if is_folder && !rules::request_tree(&mut app.world.inventory, source) {
        return Ok(None);
    }
    let inv = &app.world.inventory;
    let bucket = rules::offer_for_residents(inv, source, &worn(app), 1).map_err(|_| denied("item cannot be given"))?;
    if rules::offer_has_no_copy(inv, &bucket) {
        return Err(denied("giving originals requires manual confirmation"));
    }
    let context = app.world.inventory_offer_context(to);
    let session = app.world.login.as_ref().map(|l| l.session_id);
    let command = app
        .world
        .inventory
        .begin_offer(session, to, source, bucket, context)
        .map_err(|_| busy("inventory offer unavailable"))?;
    app.send(command);
    Ok(Some(json!({"accepted":true})))
}

fn masks(inv: &Inventory, it: &InvItem, a: &Value) -> Result<[u32; 3], Error> {
    let held = rules::held(inv, it);
    if inv.owner.is_nil() || it.group_owned || it.owner != inv.owner || !rules::mutable(inv, it.id) || matches!(it.asset_type, 2 | 24 | 25)
    {
        return Err(denied("permissions cannot be edited"));
    }
    let mut next = it.next_owner_mask;
    let mut group = it.group_mask;
    let mut everyone = it.everyone_mask;
    let share = rules::COPY | rules::TRANSFER;
    for (key, mask) in [("copy", rules::COPY), ("modify", rules::MODIFY), ("transfer", rules::TRANSFER)] {
        if let Some(on) = a["next_owner"][key].as_bool() {
            if !rules::next_owner_editable(it)
                || (on && (it.base_mask & held & mask == 0))
                || (mask == rules::COPY && it.asset_type == 56 && !on)
            {
                return Err(denied("next owner change is not permitted"));
            }
            if on { next |= mask } else { next &= !mask }
        }
    }
    if a.get("next_owner").is_some() && next & rules::COPY == 0 && next & rules::TRANSFER == 0 {
        if held & rules::TRANSFER == 0 || it.base_mask & rules::TRANSFER == 0 {
            return Err(denied("next owner needs copy or transfer"));
        }
        next |= rules::TRANSFER;
    }
    for (param, mask, out, needed) in [
        (&a["everyone"]["copy"], rules::COPY, &mut everyone, share),
        (&a["group"]["share"], rules::MODIFY | rules::MOVE | rules::COPY, &mut group, share),
    ] {
        if let Some(on) = param.as_bool() {
            if held & needed != needed {
                return Err(denied("copy and transfer required to share"));
            }
            if on { *out |= mask & held & it.base_mask } else { *out &= !mask }
        }
    }
    if let Some(on) = a["everyone"]["move"].as_bool() {
        if held & rules::MOVE == 0 {
            return Err(denied("move permission required"));
        }
        if on { everyone |= rules::MOVE } else { everyone &= !rules::MOVE }
    }
    Ok([next, group, everyone])
}

fn put_masks(row: &mut Value, [next, group, everyone]: [u32; 3]) {
    let share = rules::COPY | rules::MODIFY | rules::MOVE;
    row["next_owner"] = json!({"copy":next&rules::COPY!=0,"modify":next&rules::MODIFY!=0,"transfer":next&rules::TRANSFER!=0});
    row["group"] = json!({"share":group&share==share});
    row["everyone"] = json!({"copy":everyone&rules::COPY!=0,"move":everyone&rules::MOVE!=0});
}

// Report the authoritative readback, including when AIS accepted the
// operation but retained some old permission bits.
pub(super) fn readback(out: &mut Value, reply: &aurora_net::inventory::operations::Reply) {
    let Some(rows) = out.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    for row in rows.iter_mut().filter(|r| r["result"] == "set") {
        let item = row["item_id"].as_str().and_then(|v| v.parse::<Uuid>().ok());
        let Some(it) = reply.contents.iter().flat_map(|c| &c.items).find(|it| Some(it.id) == item) else {
            row["result"] = json!("not_loaded");
            continue;
        };
        let mut observed = row.clone();
        put_masks(&mut observed, [it.next_owner_mask, it.group_mask, it.everyone_mask]);
        if observed != *row {
            observed["result"] = json!("failed");
            *row = observed;
        }
    }
}

fn copy_folder(inv: &Inventory, root: Uuid, to: Uuid, response: &mut Value) -> Result<Mutation, String> {
    if to == root || rules::under(inv, to, root) {
        return Err("recursive copy".into());
    }
    let mut seen = HashSet::new();
    let mut todo = vec![(root, to)];
    let mut skipped = Vec::new();
    let mut change = Mutation {
        defer_folder_contents: true,
        ..Default::default()
    };
    while let Some((id, parent)) = todo.pop() {
        let folder = inv
            .folders
            .get(&id)
            .filter(|f| f.state == FetchState::Fetched)
            .ok_or("folder not loaded")?;
        if !seen.insert(id) {
            return Err("folder cycle".into());
        }
        let new = Uuid::new_v4();
        let type_default = if folder.info.type_default == appearance::FT_OUTFIT {
            appearance::FT_OUTFIT
        } else {
            -1
        };
        change.operations.push(Operation::Folder {
            id: new,
            parent,
            name: folder.info.name.clone(),
            type_default,
        });
        change.refresh.extend([parent, new]);
        todo.extend(folder.children.iter().map(|child| (*child, new)));
        for item in &folder.items {
            let it = inv.items.get(item).ok_or("missing folder item")?;
            if !matches!(it.asset_type, 24 | 25) && !rules::library(inv, *item) && rules::held(inv, it) & rules::COPY == 0 {
                skipped.push(json!({"item_id":item,"name":it.name}));
                continue;
            }
            let leaf = rules::copy_tree(inv, *item, new)?;
            change.copies.extend(leaf.copies);
            change.operations.extend(leaf.operations);
        }
    }
    response["skipped"] = json!(skipped);
    change.refresh.sort_unstable();
    change.refresh.dedup();
    Ok(change)
}

fn permissions(inv: &Inventory, a: &Value) -> Result<(Mutation, Value), Error> {
    if !["next_owner", "group", "everyone"]
        .iter()
        .any(|k| a[*k].as_object().is_some_and(|o| !o.is_empty()))
    {
        return Err(invalid("no permission change specified"));
    }
    let mut change = Mutation::default();
    let mut rows = vec![];
    let mut seen = HashSet::new();
    for entry in ids(a)? {
        let Some(item) = rules::original(inv, entry).and_then(|id| inv.items.get(&id)) else {
            rows.push(json!({"item_id":entry,"result":"not_loaded"}));
            continue;
        };
        if rules::library(inv, item.id) {
            rows.push(json!({"item_id":entry,"result":"not_found"}));
            continue;
        }
        if !seen.insert(item.id) {
            continue;
        }
        let Ok([next, group, everyone]) = masks(inv, item, a) else {
            rows.push(json!({"item_id":item.id,"name":item.name,"result":"permission"}));
            continue;
        };
        let same = [next, group, everyone] == [item.next_owner_mask, item.group_mask, item.everyone_mask];
        if !same {
            let patch=rules::patch(inv,item.id,llsd_map!{"permissions"=>llsd_map!{"next_owner_mask"=>next as i32,"group_mask"=>group as i32,"everyone_mask"=>everyone as i32}}).map_err(|_|invalid("invalid permission change"))?;
            change.operations.extend(patch.operations);
            change.refresh.extend(patch.refresh);
        }
        let mut row = json!({"item_id":item.id,"name":item.name,"result":if same{"unchanged"}else{"set"}});
        put_masks(&mut row, [next, group, everyone]);
        rows.push(row);
    }
    change.refresh.sort_unstable();
    change.refresh.dedup();
    Ok((change, json!({"items":rows})))
}

pub(super) fn change(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Step {
    if name.starts_with("inventory.give") {
        return give(app, name, a);
    }
    if app.inventory_ui.pending.is_some() || app.world.inventory.undo.busy() {
        return Err(busy("an inventory edit is pending"));
    }
    let inv = &app.world.inventory;
    let protected = &app.settings.inventory.protected;
    let mut response = json!({"accepted":true});
    let mut change = match name {
        "inventory.createFolder" => rules::create_folder(destination(inv, a, "parent")?, &clean(a)?),
        "inventory.rename" => {
            let target = id(a, "id")?;
            if !rules::renameable(inv, target) {
                return Err(denied("cannot rename this entry"));
            }
            rules::patch(inv, target, llsd_map! {"name"=>clean(a)?})
        }
        "inventory.move" => rules::move_selection(inv, &[id(a, "id")?], destination(inv, a, "dest")?, protected, &worn(app)),
        "inventory.copy" => {
            let target = id(a, "id")?;
            if inv.folders.contains_key(&target) && !rules::request_tree(&mut app.world.inventory, target) {
                return Ok(None);
            }
            let inv = &app.world.inventory;
            let dest = destination(inv, a, "dest")?;
            if inv.folders.contains_key(&target) {
                copy_folder(inv, target, dest, &mut response)
            } else {
                rules::paste(inv, &[target], dest, false, false, protected, &worn(app))
            }
        }
        "inventory.delete" => {
            if a["confirm"] != true {
                return Err(invalid("confirm must be true"));
            }
            let target = id(a, "id")?;
            let trash = folder(inv, "trash")?;
            let purge = a["purge"] == true;
            if purge && !app.settings.mcp.purge_enabled {
                return Err(denied("Permanent deletion is disabled in MCP preferences"));
            }
            let worn = worn(app);
            if !rules::removable(inv, target, protected)
                || worn.contains(&target)
                || rules::worn_ancestors(inv, &worn).contains(&target)
                || appearance::base(inv).is_some_and(|outfit| rules::under(inv, outfit, target))
            {
                return Err(denied("cannot delete protected or worn inventory"));
            }
            response = json!({"accepted":true,"purged":purge,"trash_id":trash});
            if purge {
                Ok(Mutation {
                    operations: vec![Operation::Delete {
                        id: target,
                        folder: inv.folders.contains_key(&target),
                    }],
                    removed: vec![target],
                    refresh: rules::parent(inv, target).into_iter().collect(),
                    ..Default::default()
                })
            } else {
                rules::move_selection(inv, &[target], trash, protected, &worn)
            }
        }
        "inventory.setPermissions" => {
            let (change, out) = permissions(inv, a)?;
            response = out;
            if change.operations.is_empty() {
                return Ok(Some(response));
            }
            Ok(change)
        }
        _ => return Err(invalid("unknown inventory operation")),
    }
    .map_err(|_| denied("inventory edit refused"))?;
    let delete = name == "inventory.delete";
    let allowed = if delete {
        app.world.rlva_inventory_delete_allowed(&change, Uuid::nil())
    } else {
        app.world.rlva_inventory_mutation_allowed(&change, Uuid::nil())
    };
    if !allowed {
        return Err(blocked(app, "attachthis"));
    }
    if name == "inventory.copy" && change.operations.is_empty() && change.copies.len() == 1 {
        let mut copy = change.copies.remove(0);
        if a.get("name").is_some() {
            copy.name = clean(a)?
        }
        let request = Uuid::new_v4();
        *state = json!({"request":request});
        app.send(NetCommand::CopyInventoryItem { request, copy });
        return Ok(None);
    }
    let created = change
        .operations
        .iter()
        .find_map(|op| if let Operation::Folder { id, .. } = op { Some(*id) } else { None });
    app.edit_inventory(change, false, Uuid::nil());
    let request = app.inventory_ui.pending.ok_or_else(|| busy("viewer has not accepted the edit"))?;
    *state = json!({"request":request,"response":response,"folder":created});
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::inventory::Folder;

    fn fixture() -> (Inventory, InvItem) {
        let mut inv = Inventory {
            owner: Uuid::new_v4(),
            ..Default::default()
        };
        let item = InvItem {
            id: Uuid::new_v4(),
            parent: Uuid::new_v4(),
            owner: inv.owner,
            asset_type: 6,
            inv_type: 6,
            base_mask: rules::FULL | rules::MOVE,
            owner_mask: rules::FULL | rules::MOVE,
            next_owner_mask: rules::COPY,
            ..Default::default()
        };
        inv.folders.insert(
            item.parent,
            Folder {
                info: aurora_net::inventory::InvFolder {
                    id: item.parent,
                    type_default: -1,
                    ..Default::default()
                },
                state: FetchState::Fetched,
                children: vec![],
                items: vec![item.id],
                library: false,
            },
        );
        inv.items.insert(item.id, item.clone());
        (inv, item)
    }
    #[test]
    fn sharing_never_grants_an_unheld_right() {
        let (mut inv, item) = fixture();
        let everyone = json!({"everyone":{"copy":true}});
        let group = json!({"group":{"share":true}});
        let next = json!({"next_owner":{"copy":false}});
        let [n, g, e] = masks(&inv, &item, &everyone).unwrap();
        assert_eq!((n, g, e), (rules::COPY, 0, rules::COPY));
        assert_eq!(masks(&inv, &item, &next).unwrap()[0], rules::TRANSFER);
        for bit in [rules::COPY, rules::TRANSFER] {
            let mut limited = item.clone();
            limited.owner_mask &= !bit;
            assert!(masks(&inv, &limited, &everyone).is_err());
        }
        let mut other = item.clone();
        other.owner = Uuid::new_v4();
        assert!(masks(&inv, &other, &group).is_err());
        let mut grouped = item.clone();
        grouped.group_owned = true;
        assert!(masks(&inv, &grouped, &everyone).is_err());
        let mut locked = item.clone();
        locked.owner_mask &= !rules::MODIFY;
        assert_eq!(masks(&inv, &locked, &group).unwrap()[1] & rules::MODIFY, 0);
        assert!(masks(&inv, &locked, &json!({"next_owner":{"modify":true}})).is_err());
        inv.folders.get_mut(&item.parent).unwrap().library = true;
        assert!(masks(&inv, &item, &everyone).is_err());
    }
    #[test]
    fn an_uncopyable_original_is_named_and_left_in_place() {
        let (mut inv, item) = fixture();
        inv.items.get_mut(&item.id).unwrap().owner_mask &= !rules::COPY;
        let mut response = json!({});
        let plan = copy_folder(&inv, item.parent, Uuid::new_v4(), &mut response).unwrap();
        assert_eq!(response["skipped"][0]["item_id"], json!(item.id));
        assert_eq!(plan.operations.len(), 1);
        assert!(plan.copies.is_empty() && plan.removed.is_empty());
        assert!(copy_folder(&inv, item.parent, item.parent, &mut response).is_err());
    }
}
