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

//! Gesture editor operations. Re-read permissions after asynchronous loads.
use super::*;
use aurora_assets::gesture::{ANIM_STOP, Gesture, Step as G, WAIT_ANIMATIONS, WAIT_RELEASE, WAIT_TIME};

pub(super) fn encode(g: &Gesture) -> Value {
    let steps = g
        .steps
        .iter()
        .map(|s| match s {
            G::Animation { name, asset, flags } => {
                json!({"type":"animation","animation":name,"asset_id":asset,"action":if flags&ANIM_STOP!=0{"stop"}else{"start"}})
            }
            G::Sound { name, asset, .. } => json!({"type":"sound","sound":name,"asset_id":asset}),
            G::Chat { text, .. } => json!({"type":"chat","text":text}),
            G::Wait { seconds, flags } => {
                json!({"type":"wait","seconds":seconds,"for_animations":flags&WAIT_ANIMATIONS!=0,"for_key_release":flags&WAIT_RELEASE!=0})
            }
        })
        .collect::<Vec<_>>();
    json!({"trigger":g.trigger,"replace_with":g.replacement,"key":g.key,"mask":g.mask,"steps":steps})
}

fn asset(inv: &Inventory, s: &Value, key: &str, kind: i32) -> Result<(String, Uuid), Error> {
    let spec = s
        .get("asset_id")
        .and_then(Value::as_str)
        .or_else(|| s[key].as_str())
        .ok_or_else(|| invalid("expected step asset or name"))?;
    let uuid = spec.parse::<Uuid>().ok();
    let it = inv
        .items
        .values()
        .find(|it| {
            it.asset_type == kind
                && (uuid == Some(it.id) || uuid == Some(it.asset_id) || it.name == spec)
                && rules::gesture_asset_allowed(inv, it)
        })
        .ok_or_else(|| denied("a matching full-permission gesture asset is required"))?;
    Ok((it.name.clone(), it.asset_id))
}

fn parse_step(inv: &Inventory, s: &Value) -> Result<G, Error> {
    Ok(match string(s, "type")? {
        "animation" => {
            let (name, asset) = asset(inv, s, "animation", 20)?;
            let flags = match s["action"].as_str().unwrap_or("start") {
                "start" => 0,
                "stop" => ANIM_STOP,
                _ => return Err(invalid("invalid animation action")),
            };
            G::Animation { name, asset, flags }
        }
        "sound" => {
            let (name, asset) = asset(inv, s, "sound", 1)?;
            G::Sound { name, asset, flags: 0 }
        }
        "chat" => G::Chat {
            text: string(s, "text")?.into(),
            flags: 0,
        },
        "wait" => {
            let seconds = s["seconds"].as_f64().unwrap_or(0.) as f32;
            if !seconds.is_finite() || seconds < 0. {
                return Err(invalid("invalid wait duration"));
            }
            let mut flags = if seconds > 0. { WAIT_TIME } else { 0 };
            if s["for_animations"] == true {
                flags |= WAIT_ANIMATIONS
            }
            if s["for_key_release"] == true {
                flags |= WAIT_RELEASE
            }
            G::Wait { seconds, flags }
        }
        _ => return Err(invalid("unknown gesture step")),
    })
}
pub(super) fn call(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Step {
    let inv = &app.world.inventory;
    let manager = &app.gesture_state.manager;
    if name == "gesture.list" {
        let gestures = manager
            .active
            .iter()
            .filter_map(|id| {
                let it = inv.items.get(id)?;
                let trigger = manager.entries.get(id).map_or("", |e| e.definition.trigger.as_str());
                Some(json!({"item_id":id,"name":it.name,"trigger":trigger,"playing":manager.is_playing(*id)}))
            })
            .collect::<Vec<_>>();
        return Ok(Some(json!({"gestures":gestures})));
    }
    let item = rules::original(inv, id(a, "item_id")?).ok_or_else(|| missing("gesture not found"))?;
    let it = inv
        .items
        .get(&item)
        .filter(|it| it.asset_type == 21)
        .ok_or_else(|| missing("gesture not found"))?;
    let active = manager.active.contains(&item);
    match name {
        "gesture.activate" | "gesture.deactivate" => {
            let on = name == "gesture.activate";
            if rules::library(inv, item) || (on && rules::in_type(inv, item, 14)) {
                return Err(denied("gesture must be in active inventory"));
            }
            app.gesture_action(crate::ui::gestures::Action::Active(vec![item], on));
            return Ok(Some(json!({"accepted":true,"active":on})));
        }
        "gesture.play" => {
            if !active {
                return Err(denied("gesture is inactive"));
            }
            app.gesture_play(item, None);
            return Ok(Some(json!({"accepted":true})));
        }
        _ => {}
    }
    let rights = rules::held(inv, it);
    if rights & rules::COPY == 0 || (name == "gesture.write" && (!rules::mutable(inv, item) || rights & rules::MODIFY == 0)) {
        return Err(denied("gesture permissions refused"));
    }
    let mut g = if let Some(data) = state.get("gesture") {
        if state["asset"] != json!(it.asset_id) {
            return Err(busy("gesture changed during load"));
        }
        data.clone()
    } else if it.asset_id.is_nil() {
        encode(&Gesture::default())
    } else if let Some(entry) = manager.entries.get(&item).filter(|e| e.asset == it.asset_id) {
        encode(&entry.definition)
    } else {
        if state.get("item").is_none() {
            *state = json!({"item":item,"asset":it.asset_id});
            app.send(NetCommand::LoadGesture { item, asset: it.asset_id });
        }
        return Ok(None);
    };
    if name == "gesture.read" {
        for step in g["steps"].as_array_mut().into_iter().flatten() {
            if let Some(asset) = step["asset_id"].as_str().and_then(|v| v.parse().ok())
                && !rules::asset_uuid_shown(inv, asset)
            {
                step.as_object_mut().unwrap().remove("asset_id");
            }
        }
        g["active"] = json!(active);
        g["name"] = json!(it.name);
        return Ok(Some(g));
    }
    for k in ["trigger", "replace_with", "key", "mask", "steps"] {
        if let Some(v) = a.get(k) {
            g[k] = v.clone()
        }
    }
    let definition = Gesture {
        key: g["key"]
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(|| invalid("key must fit in a byte"))?,
        mask: g["mask"].as_u64().filter(|&v| v <= 7).ok_or_else(|| invalid("invalid key mask"))? as u32,
        trigger: g["trigger"].as_str().unwrap_or_default().into(),
        replacement: g["replace_with"].as_str().unwrap_or_default().into(),
        steps: g["steps"]
            .as_array()
            .ok_or_else(|| invalid("invalid gesture steps"))?
            .iter()
            .map(|s| parse_step(inv, s))
            .collect::<Result<_, _>>()?,
    };
    let data = definition.encode().map_err(|_| invalid("invalid gesture"))?;
    if data.len() > 1000 {
        return Err(invalid("gesture exceeds 1000 bytes"));
    }
    let request = Uuid::new_v4();
    *state = json!({"request":request});
    app.send(NetCommand::SaveInventoryContent {
        request,
        item,
        asset_type: 21,
        lua: false,
        data,
    });
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gesture_steps_round_trip_without_asset_disclosure() {
        let inv = Inventory::default();
        for step in [
            G::Chat {
                text: "hello".into(),
                flags: 0,
            },
            G::Wait {
                seconds: 0.5,
                flags: WAIT_TIME | WAIT_RELEASE,
            },
        ] {
            let g = Gesture {
                steps: vec![step.clone()],
                ..Default::default()
            };
            assert!(parse_step(&inv, &encode(&g)["steps"][0]).is_ok_and(|s| s == step));
        }
        assert!(parse_step(&inv, &json!({"type":"sound","asset_id":Uuid::new_v4()})).is_err());
    }
}
