// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_avatars.cpp, newview/idmcptools_object.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

use super::*;
use crate::scene::Scene;
use crate::world::inventory::asset_ids::AssetIds;

pub(in crate::app::mcp) fn particles(w: &World, bytes: Option<&[u8]>) -> Value {
    let Some(s) = bytes.and_then(aurora_prim::particles::parse) else {
        return Value::Null;
    };
    let p = &s.part;
    let assets = AssetIds::diagnostics(w);
    json!({
        "texture":assets.id(s.part_image_id).to_string(),"target_id":w.rlva_can_name(s.target_id).then_some(s.target_id),
        "pattern":s.pattern,"source_flags":s.flags,"burst_rate":s.burst_rate,"burst_count":s.burst_part_count,
        "burst_radius":s.burst_radius,"burst_speed_min":s.burst_speed_min,"burst_speed_max":s.burst_speed_max,
        "inner_angle":s.inner_angle,"outer_angle":s.outer_angle,"omega":s.angular_velocity.to_array(),
        "accel":s.part_accel.to_array(),"source_max_age":s.max_age,"part_flags":p.flags,"part_max_age":p.max_age,
        "start_color":&p.start_color[..3],"start_alpha":p.start_color[3],"end_color":&p.end_color[..3],"end_alpha":p.end_color[3],
        "start_scale":p.start_scale.to_array(),"end_scale":p.end_scale.to_array(),"start_glow":p.start_glow,
        "end_glow":p.end_glow,"blend_source":p.blend_func_source,"blend_dest":p.blend_func_dest
    })
}

fn nearby(app: &App, a: &Value) -> Reply {
    let w = &app.world;
    let origin = w.agent_global().ok_or_else(|| busy("Region origin unavailable"))? - w.agent.position.as_dvec3();
    let range = a["radius"].as_f64().unwrap_or(128.).clamp(0., 512.) as f32;
    let now = Instant::now();
    let mut avatars = Vec::new();
    for seen in crate::world::radar::sightings(w) {
        let distance = seen.position.distance(w.agent.position);
        if distance > range || !seen.altitude_known {
            continue;
        }
        let who = seen.id;
        let mut row = json!({"id":who,"distance":distance,"position":(origin+seen.position.as_dvec3()).to_array(),"is_loaded":seen.loaded});
        if let Some(index) = w.objects.index_of_uuid(&who) {
            if !w.rlva_object_visible(index) {
                continue;
            }
            if let Some((_, q, _)) = Scene::object_transform_unshifted(w, index, now) {
                let f = q * glam::Vec3::X;
                row["facing"] = json!(f.to_array());
                row["heading_deg"] = json!(f.y.atan2(f.x).to_degrees().rem_euclid(360.));
            }
        }
        if w.rlva_can_name(who) {
            row["name"] = json!(w.social.name_of(&who));
        } else {
            row["hidden"] = Value::Bool(true);
            row["id"] = Value::Null;
        }
        avatars.push(row);
    }
    Ok(json!({"avatars":avatars}))
}

pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value, ms: u64) -> Option<Reply> {
    if name == "avatars.getNearby" {
        return Some(nearby(app, a));
    }
    let w = &app.world;
    let who = match id(a, "avatar_id") {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let Some(avatar) = w
        .objects
        .index_of_uuid(&who)
        .filter(|i| w.rlva_object_visible(*i))
        .and_then(|i| w.objects.get(i))
        .filter(|o| o.is_avatar())
    else {
        return Some(Err(missing("Avatar is not loaded")));
    };
    if name == "avatars.getEffects" {
        let tex = avatar.tex_anim.map(
            |t| json!({"mode":t.mode,"face":t.face,"size_x":t.size_x,"size_y":t.size_y,"start":t.start,"length":t.length,"rate":t.rate}),
        );
        return Some(Ok(
            json!({"avatar_id":who,"texture_anim":tex,"particles":particles(w,avatar.particles.as_deref())}),
        ));
    }
    let resolve = a["resolve_names"] != false;
    let mut attachments = vec![];
    let mut requests = vec![];
    for &idx in w.objects.children_of(&avatar.key) {
        let Some(o) = w.objects.get(idx) else { continue };
        if !o.is_attachment() || w.objects.worn_on_hud(idx) || !w.rlva_object_visible(idx) || o.is_client_preview() {
            continue;
        }
        let point = o.attachment_point();
        let mut row = json!({"point_id":point,"point_name":w.avatar_lib.attach_names.get(&point),"object_id":o.full_id});
        if resolve {
            let props = app.build.props.get(&o.full_id).or_else(|| app.interactions.props.get(&o.full_id));
            if let Some(p) = props {
                row["name"] = json!(w.rlva_object_name(&p.name));
            } else {
                requests.push(NetCommand::RequestObjectProperties {
                    handle: o.key.region,
                    object: o.full_id,
                });
            }
        }
        attachments.push(row);
    }
    if !requests.is_empty() && ms < 5500 {
        if state["requested"] != true {
            state["requested"] = json!(true);
            for request in requests {
                app.send(request);
            }
        }
        return None;
    }
    Some(Ok(json!({"avatar_id":who,"is_loaded":true,"attachments":attachments})))
}
