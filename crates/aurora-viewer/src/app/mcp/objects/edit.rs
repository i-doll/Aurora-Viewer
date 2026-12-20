use super::*;
use aurora_net::build::{TransformUpdate, perm_field};
fn checked_text(a: &Value, k: &str) -> Result<Option<String>, Error> {
    let Some(v) = a.get(k) else { return Ok(None) };
    let s = v
        .as_str()
        .filter(|s| s.len() <= if k == "name" { 63 } else { 127 })
        .ok_or_else(|| invalid("invalid or overlong object text"))?;
    if s.bytes().any(|b| !(32..=126).contains(&b) || b == b'|') || k == "name" && s.trim().is_empty() {
        return Err(invalid("expected printable ASCII without pipes"));
    }
    Ok(Some(s.to_owned()))
}
// Like Area Search, request full properties without disturbing the user's
// current selection. A family-properties reply lacks inventory and link flags.
pub(super) fn request_full(app: &mut App, indices: &[usize]) -> Result<(), Error> {
    let mut by_region = HashMap::new();
    for &idx in indices {
        let o = prim(&app.world, idx)?;
        let (select, deselect) = by_region.entry(o.key.region).or_insert_with(|| (Vec::new(), Vec::new()));
        select.push(o.key.local_id);
        if !app.build.is_selected(&o.key) {
            deselect.push(o.key.local_id);
        }
    }
    for (handle, (select, deselect)) in by_region {
        for ids in select.chunks(32) {
            build_cmd(
                app,
                BuildCmd::Select {
                    handle,
                    local_ids: ids.to_vec(),
                },
            )?;
        }
        for ids in deselect.chunks(32) {
            build_cmd(
                app,
                BuildCmd::Deselect {
                    handle,
                    local_ids: ids.to_vec(),
                },
            )?;
        }
    }
    Ok(())
}
pub(super) fn run(app: &mut App, name: &str, a: &Value, s: &mut Value) -> Result<Option<Value>, Error> {
    let w = &app.world;
    if name == "object.link" {
        let objects = ids(a, "object_ids", 256)?;
        if objects.len() < 2 {
            return Err(invalid("link needs two objects"));
        }
        let mut roots = Vec::new();
        let mut local_ids = Vec::new();
        let handle = prim(w, index(w, objects[0])?)?.key.region;
        for u in objects {
            let i = index(w, u)?;
            let o = prim(w, i)?;
            if o.key.region != handle
                || wearer(w, i).is_some()
                || o.update_flags & flags::OBJECT_YOU_OWNER == 0
                || !app.build.can_modify(w, i)
            {
                return Err(denied("requires owned editable objects in one region"));
            }
            roots.push(i);
            local_ids.push(o.key.local_id);
        }
        let root = roots[0];
        if s["sent"] == true {
            if roots.iter().all(|i| w.objects.linkset_root(*i) == root) {
                return Ok(Some(
                    json!({"object_id":prim(w,root)?.full_id,"link_count":build::family(w,root).len()}),
                ));
            }
            return Ok(None);
        }
        if roots.iter().any(|i| w.objects.linkset_root(*i) != *i)
            || roots.iter().map(|i| build::family(w, *i).len()).sum::<usize>() > w.link_limit()
        {
            return Err(invalid("need separate root prims within link limit"));
        }
        if !app.build.link_allowed(w, &roots) {
            if !s.is_null() {
                return Ok(None);
            }
            request_full(app, &roots)?;
            *s = json!({"properties":true});
            return Ok(None);
        }
        build_cmd(app, BuildCmd::Link { handle, local_ids })?;
        *s = json!({"sent":true});
        return Ok(None);
    }
    if name == "object.unlink" && s.get("unlinked").is_some() {
        let targets = ids(s, "unlinked", 4096)?;
        let mut object_ids = Vec::new();
        for object in &targets {
            let idx = index(w, *object)?;
            if w.objects.linkset_root(idx) != idx {
                return Ok(None);
            }
            object_ids.push(*object);
        }
        if let Some(others) = s["remaining"].as_array().filter(|v| !v.is_empty()) {
            let mut root = None;
            for value in others {
                let u = value
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .ok_or_else(|| invalid("invalid link id"))?;
                let i = index(w, u)?;
                let parent = prim(w, w.objects.linkset_root(i))?.full_id;
                if targets.contains(&parent) || root.is_some_and(|r| r != parent) {
                    return Ok(None);
                }
                root = Some(parent);
            }
            object_ids.extend(root);
        }
        return Ok(Some(json!({"object_ids":object_ids})));
    }
    let i = target(w, a)?;
    let o = prim(w, i)?;
    let handle = o.key.region;
    let local_id = o.key.local_id;
    let object = o.full_id;
    if !app.build.can_modify(w, i) {
        return Err(denied("object requires modify permission"));
    }
    match name {
        "object.unlink" => {
            let family = build::family(w, w.objects.linkset_root(i));
            if family.len() < 2 {
                return Err(invalid("object is not linked"));
            }
            let indices = if a.get("link").is_some() { vec![i] } else { family.clone() };
            let remaining: Vec<Uuid> = family
                .iter()
                .filter(|j| !indices.contains(j))
                .filter_map(|j| w.objects.get(*j).map(|o| o.full_id))
                .collect();
            let mut local_ids = Vec::new();
            let mut objects = Vec::new();
            for idx in indices {
                check_edit(app, idx)?;
                let obj = prim(w, idx)?;
                if wearer(w, idx).is_some()
                    || obj.update_flags & flags::OBJECT_YOU_OWNER == 0
                    || !w.rlva_can_unlink(idx)
                    || !app.build.can_modify(w, idx)
                {
                    return Err(denied("unlink not allowed"));
                }
                local_ids.push(obj.key.local_id);
                objects.push(obj.full_id);
            }
            build_cmd(app, BuildCmd::Delink { handle, local_ids })?;
            *s = json!({"unlinked":objects,"remaining":remaining});
            Ok(None)
        }
        "object.setFaces" => faces(app, a, i),
        "object.setPermissions" => set_permissions(app, a, s, i),
        "object.edit" => {
            let linked = a.get("link").is_some();
            let position = a.get("position").map(vec3).transpose()?;
            let rotation = a.get("rotation").map(rotation).transpose()?;
            let scale = a.get("scale").map(vec3).transpose()?;
            let label = checked_text(a, "name")?;
            let desc = checked_text(a, "description")?;
            if !s.is_null() {
                if id(s, "object")? != object {
                    return Err(missing("object changed"));
                }
                let p = props(app, object);
                if position.is_some_and(|v| v.distance(o.position) > 0.01)
                    || rotation.is_some_and(|q| q.dot(o.rotation).abs() < 0.9999)
                    || scale.is_some_and(|v| v.distance(o.scale) > 0.01)
                    || label.as_ref().is_some_and(|v| p.is_none_or(|p| p.name != *v))
                    || desc.as_ref().is_some_and(|v| p.is_none_or(|p| p.description != *v))
                {
                    return Ok(None);
                }
                return Ok(Some(
                    json!({"object_id":object,"position":o.position.to_array(),"rotation":angles(o.rotation),"scale":o.scale.to_array(),"name":p.map(|p|&p.name),"description":p.map(|p|&p.description)}),
                ));
            }
            let mut commands = Vec::new();
            if position.is_some() || rotation.is_some() || scale.is_some() {
                if scale.is_some_and(|v| v.min_element() < 0.01 || v.max_element() > 64.) {
                    return Err(invalid("scale must be 0.01 to 64 metres"));
                }
                if !build::can_transform(
                    w,
                    i,
                    linked,
                    if scale.is_some() {
                        build::EditMode::Stretch
                    } else {
                        build::EditMode::Move
                    },
                ) {
                    return Err(denied("object transform is locked"));
                }
                if position.is_some_and(|p| !w.rlva_can_place_at(p)) {
                    return Err(blocked(app, "fartouch"));
                }
                commands.push(BuildCmd::Transform {
                    handle,
                    updates: vec![TransformUpdate {
                        local_id,
                        position,
                        rotation,
                        scale,
                        linked: !linked,
                        uniform: false,
                    }],
                });
            }
            if let Some(name) = label {
                commands.push(BuildCmd::SetName {
                    handle,
                    local_ids: vec![local_id],
                    name,
                });
            }
            if let Some(description) = desc {
                commands.push(BuildCmd::SetDescription {
                    handle,
                    local_ids: vec![local_id],
                    description,
                });
            }
            if commands.is_empty() {
                return Err(invalid("missing edit"));
            }
            *s = json!({"object":object});
            for cmd in commands {
                build_cmd(app, cmd)?;
            }
            request_full(app, &[i])?;
            Ok(None)
        }
        _ => Err(invalid("unknown edit")),
    }
}
fn set_permissions(app: &mut App, a: &Value, s: &mut Value, i: usize) -> Result<Option<Value>, Error> {
    let w = &app.world;
    let o = prim(w, i)?;
    if o.update_flags & flags::OBJECT_YOU_OWNER == 0 || o.parent_id != 0 {
        return Err(denied("requires owned rezzed object"));
    }
    let object = o.full_id;
    let local_id = o.key.local_id;
    let handle = o.key.region;
    if let Some(result) = s.get("result") {
        let Some(p) = props(app, object).filter(|p| p.full) else {
            return Ok(None);
        };
        return Ok(
            (s["next"] == p.next_owner_mask && s["group"] == p.group_mask && s["everyone"] == p.everyone_mask).then(|| result.clone()),
        );
    }
    if a["contents"] == true && s["inventory"] != true {
        app.build.request_contents(w, i, true);
        app.flush_build();
        *s = json!({"inventory":true});
        return Ok(None);
    }
    let Some(p) = props(app, object).filter(|p| p.full) else {
        if s["select"] != true {
            request_full(app, &[i])?;
            if s.is_null() {
                *s = json!({});
            }
            s["select"] = json!(true);
        }
        return Ok(None);
    };
    if p.owner_id != w.agent_id {
        return Err(denied("owner changed"));
    }
    let mut commands = Vec::new();
    let mut next = p.next_owner_mask;
    let mut group = p.group_mask;
    let mut all = p.everyone_mask;
    for (field, key, mask, pairs) in [
        (
            perm_field::NEXT_OWNER,
            "next_owner",
            &mut next,
            &[("modify", perm::MODIFY), ("copy", perm::COPY), ("transfer", perm::TRANSFER)][..],
        ),
        (
            perm_field::GROUP,
            "group",
            &mut group,
            &[("share", perm::MODIFY | perm::MOVE | perm::COPY)][..],
        ),
        (
            perm_field::EVERYONE,
            "everyone",
            &mut all,
            &[("copy", perm::COPY), ("move", perm::MOVE)][..],
        ),
    ] {
        for &(k, bit) in pairs {
            if let Some(set) = a[key][k].as_bool() {
                let required = if key == "everyone" && k == "copy" {
                    bit | perm::TRANSFER
                } else {
                    bit
                };
                if set && p.owner_mask & required != required {
                    return Err(denied("permission not held"));
                }
                if set {
                    *mask |= bit
                } else {
                    *mask &= !bit
                }
                commands.push(BuildCmd::SetPermissions {
                    handle,
                    local_ids: vec![local_id],
                    field,
                    set,
                    mask: bit,
                });
            }
        }
    }
    if commands.is_empty() {
        return Err(invalid("no permission changes"));
    }
    if next & (perm::COPY | perm::TRANSFER) == 0 {
        if p.owner_mask & perm::TRANSFER == 0 {
            return Err(denied("next owner needs copy or transfer"));
        }
        next |= perm::TRANSFER;
        commands.push(BuildCmd::SetPermissions {
            handle,
            local_ids: vec![local_id],
            field: perm_field::NEXT_OWNER,
            set: true,
            mask: perm::TRANSFER,
        });
    }
    let mut results = Vec::new();
    if a["contents"] == true {
        if !app.build.contents_editable(w, i) {
            return Err(denied("contents locked"));
        }
        let Some(inv) = app.build.contents.objects.get(&object).filter(|v| !v.loading) else {
            return Ok(None);
        };
        for t in inv.items.iter().filter(|t| !t.is_folder) {
            let held = crate::world::inventory::actions::task_agent_mask(t, w.agent_id);
            let mut item = t.clone();
            for (k, b) in [("copy", perm::COPY), ("modify", perm::MODIFY), ("transfer", perm::TRANSFER)] {
                if let Some(on) = a["next_owner"][k].as_bool() {
                    if on {
                        item.next_owner_mask |= b & held & t.base_mask
                    } else {
                        item.next_owner_mask &= !b
                    }
                }
            }
            if item.next_owner_mask & (perm::COPY | perm::TRANSFER) == 0 {
                item.next_owner_mask |= held & t.base_mask & perm::TRANSFER;
            }
            if t.asset_type == 6 {
                item.flags = crate::world::inventory::actions::object_permission_flags(
                    item.flags,
                    [t.group_mask, t.everyone_mask, t.next_owner_mask],
                    [t.group_mask, t.everyone_mask, item.next_owner_mask],
                );
            }
            let result = if t.owner_id != w.agent_id || item.next_owner_mask & (perm::COPY | perm::TRANSFER) == 0 {
                "permission"
            } else if item.next_owner_mask == t.next_owner_mask {
                "unchanged"
            } else {
                commands.push(BuildCmd::UpdateTaskInventory {
                    handle,
                    local_id,
                    item: Box::new(item),
                });
                "sent"
            };
            results.push(json!({"item_id":t.item_id,"name":t.name,"result":result}));
        }
    }
    for cmd in commands {
        build_cmd(app, cmd)?;
    }
    request_full(app, &[i])?;
    *s = json!({"next":next,"group":group,"everyone":all,"result":{"object_id":object,"next_owner":rights(next),"group":{"share":group&perm::MODIFY!=0},"everyone":{"move":all&perm::MOVE!=0,"copy":all&perm::COPY!=0},"contents":results}});
    Ok(None)
}
// Face edits use the Build panel's Modify and worn-item rules. The
// surface_allowed check is for rezzing onto a world object, not editing it.
fn editable_face(tool: &build::BuildTool, w: &World, idx: usize, raw: Option<Uuid>, material: bool) -> Result<(), Error> {
    use crate::world::inventory::actions;
    prim(w, idx)?;
    let (_, worn) = build::contents_drop::linkset(w, idx).ok_or_else(|| missing("incomplete object hierarchy"))?;
    if !tool.can_modify(w, idx) {
        return Err(denied("object requires modify permission"));
    }
    if worn && let Some(asset) = raw {
        // A raw UUID must not bypass the inventory item's worn restrictions.
        let builtin = !material && (build::texture_copy::predefined(asset) || asset == aurora_prim::te::TRANSPARENT_TEXTURE);
        if !asset.is_nil()
            && !builtin
            && !w.inventory.items.values().any(|item| {
                item.asset_id == asset
                    && item.asset_type == if material { 57 } else { 0 }
                    && actions::held(&w.inventory, item) & actions::FULL == actions::FULL
                    && !w.inventory.in_folder_type(item.id, 53)
                    && !build::contents_drop::worn_refused(w, idx, item)
            })
        {
            return Err(denied("asset cannot be applied to a worn object"));
        }
    }
    Ok(())
}

fn faces(app: &mut App, a: &Value, i: usize) -> Result<Option<Value>, Error> {
    let w = &app.world;
    let root = w.objects.linkset_root(i);
    let whole = build::family(w, root);
    let all = a["faces"] == "all";
    let indices = if all && a.get("link").is_none() { whole.clone() } else { vec![i] };
    let color = a.get("color").map(vector::<3>).transpose()?;
    let alpha = a["alpha"].as_f64().map(|v| v as f32);
    let repeats = a.get("repeats").map(vector::<2>).transpose()?;
    let offset = a.get("offset").map(vector::<2>).transpose()?;
    let rotation = a["rotation"].as_f64().map(|v| (v as f32).to_radians());
    if color.into_iter().flatten().chain(alpha).any(|n| !(0.0..=1.0).contains(&n)) {
        return Err(invalid("color and alpha must be 0 to 1"));
    }
    if rotation.is_some_and(|r| !r.is_finite()) {
        return Err(invalid("invalid rotation"));
    }
    let mapping = repeats.is_some() || offset.is_some() || rotation.is_some();
    if !mapping && color.is_none() && alpha.is_none() && a.get("texture").is_none() && a.get("material").is_none() {
        return Err(invalid("missing surface changes"));
    }
    let mut targets = Vec::new();
    let mut inventory = None;
    let mut raw = None;
    let material = a.get("material").is_some();
    if material && a.get("texture").is_some() {
        return Err(invalid("set either material or texture"));
    }
    if material || a.get("texture").is_some() {
        if w.rlva.has("showinv") {
            return Err(blocked(app, "showinv"));
        }
        if a["material"] == "none" {
            raw = Some(Uuid::nil());
        } else {
            let u = id(a, if material { "material" } else { "texture" })?;
            if let Some(t) = w.inventory.items.get(&u) {
                if t.asset_type != (if material { 57 } else { 0 }) || w.inventory.in_folder_type(u, 53) {
                    return Err(denied("invalid surface item"));
                }
                if indices.len() > 1 && !build::contents_drop::copyable(t, w.agent_id) {
                    return Err(denied("cannot reuse a no-copy item"));
                }
                if material && mapping && crate::world::inventory::actions::held(&w.inventory, t) & perm::MODIFY == 0 {
                    return Err(denied("material cannot be modified"));
                }
                inventory = Some(t.clone());
            } else if crate::world::inventory::actions::asset_uuid_shown(&w.inventory, u) {
                raw = Some(u)
            } else {
                return Err(denied("protected asset"));
            }
        }
    }
    for idx in indices {
        check_edit(app, idx)?;
        editable_face(&app.build, w, idx, raw, material)?;
        let o = prim(w, idx)?;
        let count = app.build.num_faces(w, idx);
        let faces = if all {
            (0..count as u8).collect::<Vec<_>>()
        } else {
            a["faces"]
                .as_array()
                .ok_or_else(|| invalid("invalid faces"))?
                .iter()
                .map(|v| v.as_u64().and_then(|n| u8::try_from(n).ok()).ok_or_else(|| invalid("invalid face")))
                .collect::<Result<Vec<_>, _>>()?
        };
        if faces.is_empty()
            || faces
                .iter()
                .any(|f| *f as usize >= count || o.te.as_ref().is_none_or(|te| te.faces.len() <= *f as usize))
        {
            return Err(invalid("face unavailable"));
        }
        if inventory.as_ref().is_some_and(|t| build::contents_drop::worn_refused(w, idx, t)) {
            return Err(denied("inventory item cannot be applied to a worn object"));
        }
        if mapping && a.get("texture").is_none() && !material {
            for &face in &faces {
                if build::BuildTool::gltf_asset(w, idx, face).is_some() {
                    if !app.build.contents_ready(w, idx) {
                        app.flush_build();
                        return Ok(None);
                    }
                    if !app.build.material_edit_allowed(w, &[(idx, face)]) {
                        return Err(denied("material is protected"));
                    }
                }
            }
        }
        targets.push((idx, faces));
    }
    let mut rows = Vec::new();
    for (idx, faces) in targets {
        if let Some(item) = &inventory {
            if !app.apply_inventory_resource(item, idx, &faces, false, !material) {
                return Err(denied("item drop denied"));
            }
        } else if let Some(u) = raw {
            let mut env = crate::build::ui::Env {
                images: &app.ui_images,
                media: &mut app.media,
                scene: &mut app.scene,
                zoom_fraction: app.camera.zoom_fraction(),
                property_lines: &mut app.settings.world_overlays.property_lines,
                demo: app.demo,
            };
            app.build
                .apply_inventory_surface_with(&mut app.world, &mut env, idx, &faces, u, material, !material, true);
        }
        let mut gltf = Vec::new();
        let mut pbr_faces = std::collections::HashSet::new();
        if repeats.is_some() || offset.is_some() || rotation.is_some() {
            for &face in &faces {
                if build::BuildTool::gltf_asset(&app.world, idx, face).is_some() {
                    let mut over = build::BuildTool::gltf_override(&app.world, idx, face);
                    for map in &mut over.transforms {
                        if let Some(v) = repeats {
                            map.scale = v;
                        }
                        if let Some(v) = offset {
                            map.offset = v;
                        }
                        if let Some(r) = rotation {
                            map.rotation = r;
                        }
                    }
                    pbr_faces.insert(face);
                    gltf.push(build::materials::GltfUpdate {
                        object: idx,
                        face,
                        asset: None,
                        over: Some(over),
                    });
                }
            }
        }
        if !gltf.is_empty() {
            app.build.gltf_update(&mut app.world, gltf);
        }
        let o = app.world.objects.get_mut(idx).ok_or_else(|| missing("prim disappeared"))?;
        let te = std::sync::Arc::make_mut(o.te.as_mut().ok_or_else(|| missing("face disappeared"))?);
        for face in faces {
            let f = &mut te.faces[face as usize];
            if let Some(c) = color {
                f.color[..3].copy_from_slice(&c);
            }
            if let Some(v) = alpha {
                f.color[3] = v;
            }
            if !pbr_faces.contains(&face) {
                if let Some([u, v]) = repeats {
                    f.scale_s = u;
                    f.scale_t = v;
                }
                if let Some([u, v]) = offset {
                    f.offset_s = u;
                    f.offset_t = v;
                }
                if let Some(r) = rotation {
                    f.rotation = r;
                }
            }
            rows.push(json!({"link":whole.iter().position(|x|*x==idx).unwrap_or(0)+1,"face":face,"ok":true}));
        }
        o.material_dirty = true;
        o.render.needs_records = true;
        app.build.send_te(&app.world, idx);
    }
    app.flush_build();
    Ok(Some(json!({"object_id":a["object_id"],"faces":rows})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_edits_use_attachment_permissions_instead_of_rez_surface_rules() {
        let mut world = World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        for event in crate::demo::events() {
            world.apply(event);
        }
        let tool = build::BuildTool::default();
        let region = world.main_region.unwrap();
        for point in [5, 31] {
            let mut root = crate::demo::outfit_attachment(&aurora_net::AttachRequest {
                item_id: Uuid::from_u128(0x8000 + u128::from(point)),
                owner_id: world.agent_id,
                point,
                add: true,
                flags: u32::from(point),
                group_mask: 0,
                everyone_mask: 0,
                next_owner_mask: 0,
                name: String::new(),
                desc: String::new(),
            });
            root.update_flags |= flags::OBJECT_MODIFY;
            let idx = world.objects.upsert(region, root);
            assert!(build::contents_drop::surface_allowed(&world, idx).is_err());
            assert!(editable_face(&tool, &world, idx, None, false).is_ok());
            assert!(editable_face(&tool, &world, idx, Some(aurora_prim::te::BLANK_TEXTURE), false).is_ok());
            assert!(editable_face(&tool, &world, idx, Some(Uuid::from_u128(0x8100)), true).is_err());
            world.objects.get_mut(idx).unwrap().update_flags &= !flags::OBJECT_MODIFY;
            assert!(editable_face(&tool, &world, idx, None, false).is_err());
        }
    }
}
