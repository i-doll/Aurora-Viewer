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

//! Edit a private copy of the downloaded wearable. No partial save when
//! any field is out of range or references a restricted texture.
use super::*;
use crate::wearable_editor::{bake::TEXTURES, color_params, worn as is_worn};
use aurora_assets::wearable::Wearable;

fn slot(kind: u8, name: &str) -> Result<u32, Error> {
    TEXTURES
        .iter()
        .find(|(_, key, k)| *k == kind && *key == name)
        .map(|e| e.0)
        .ok_or_else(|| invalid("unknown texture slot for wearable type"))
}
fn number(value: &Value, min: f32, max: f32) -> Result<f32, Error> {
    value
        .as_f64()
        .map(|n| n as f32)
        .filter(|n| n.is_finite() && (min..=max).contains(n))
        .ok_or_else(|| invalid("wearable value out of range"))
}

fn describe(app: &App, it: &InvItem, asset: &Wearable) -> Value {
    let mut textures = json!({});
    let mut colors = json!({});
    for &(index, name, kind) in TEXTURES {
        if kind != asset.kind {
            continue;
        }
        if let Some(texture) = asset.textures.get(&index)
            && rules::asset_uuid_shown(&app.world.inventory, *texture)
        {
            textures[name] = json!(texture);
        }
        if let Some(channels) = color_params(kind) {
            colors[name] = json!(channels.map(|c| asset.params.get(&c).copied().unwrap_or(1.0)));
        }
    }
    let mut params=app.world.avatar_lib.shape_params.wearable_params(asset.kind).filter(|p|matches!(p.group,0|3)).map(|p|json!({
        "id":p.id,"name":p.name,"label":p.display,"value":asset.params.get(&p.id).copied().unwrap_or(p.default),"min":p.min,"max":p.max,"default":p.default
    })).collect::<Vec<_>>();
    params.sort_by_key(|v| v["id"].as_i64());
    json!({"type":crate::world::inventory::wearable::type_name(asset.kind),"name":it.name,"worn":is_worn(&app.world,it.id),"textures":textures,"colors":colors,"params":params})
}

fn edit(app: &App, a: &Value, asset: &mut Wearable) -> Result<(), Error> {
    if let Some(map) = a["textures"].as_object() {
        for (name, value) in map {
            let index = slot(asset.kind, name)?;
            let texture = value
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok())
                .ok_or_else(|| invalid("expected a texture UUID"))?;
            if !texture.is_nil() && !rules::asset_uuid_shown(&app.world.inventory, texture) {
                return Err(denied("texture is not available with full permissions"));
            }
            asset.textures.insert(index, texture);
        }
    }
    if let Some(map) = a["colors"].as_object() {
        for (name, value) in map {
            slot(asset.kind, name)?;
            let channels = color_params(asset.kind).ok_or_else(|| invalid("slot cannot be tinted"))?;
            let rgb = value
                .as_array()
                .filter(|v| v.len() == 3)
                .ok_or_else(|| invalid("color must be RGB"))?;
            for (channel, val) in channels.into_iter().zip(rgb) {
                asset.params.insert(channel, number(val, 0., 1.)?);
            }
        }
    }
    if let Some(map) = a["params"].as_object() {
        for (name, value) in map {
            let p = app
                .world
                .avatar_lib
                .shape_params
                .wearable_params(asset.kind)
                .find(|p| matches!(p.group, 0 | 3) && (name.parse() == Ok(p.id) || name.eq_ignore_ascii_case(p.name)))
                .ok_or_else(|| invalid("unknown wearable parameter"))?;
            asset.params.insert(p.id, number(value, p.min, p.max)?);
        }
    }
    Ok(())
}

pub(super) fn call(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Step {
    let inv = &app.world.inventory;
    let item = rules::original(inv, id(a, "item_id")?).ok_or_else(|| missing("wearable not found"))?;
    let it = inv
        .items
        .get(&item)
        .filter(|it| matches!(it.asset_type, 5 | 13))
        .ok_or_else(|| missing("wearable not found"))?;
    let write = name == "wearable.write";
    if rules::held(inv, it) & rules::FULL != rules::FULL || (write && (!is_worn(&app.world, item) || !rules::mutable(inv, item))) {
        return Err(denied("wearables require full permissions and must be worn to edit"));
    }
    let Some(bytes) = contents::download(app, state, it.clone(), Uuid::nil(), app.world.main_region.unwrap_or_default())? else {
        return Ok(None);
    };
    let it = app.world.inventory.items.get(&item).ok_or_else(|| missing("wearable gone"))?;
    let mut asset = Wearable::parse(&bytes).map_err(|_| invalid("cannot decode wearable"))?;
    if u32::from(asset.kind) != it.flags & 255 {
        return Err(invalid("wearable type mismatch"));
    }
    if !write {
        return Ok(Some(describe(app, it, &asset)));
    }
    edit(app, a, &mut asset)?;
    let label = if a.get("name").is_some() {
        rules::clean_name(string(a, "name")?).map_err(invalid)?
    } else {
        it.name.clone()
    };
    let data = asset.encode(&label).map_err(invalid)?;
    let request = Uuid::new_v4();
    *state = json!({"request":request});
    let mut updated = it.clone();
    updated.name = label;
    app.send(NetCommand::SaveWearable {
        request,
        item: Box::new(updated),
        data,
        copy_name: None,
    });
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slot_and_range_are_validated_before_edit() {
        assert_eq!(slot(4, "upper_shirt").ok(), Some(1));
        assert!(slot(5, "upper_shirt").is_err());
        assert!(number(&json!(-0.1), 0., 1.).is_err());
        assert!(number(&json!(1.), 0., 1.).is_ok());
    }
}
