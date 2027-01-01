// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_profile.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

use super::*;
use crate::world::inventory::asset_ids::AssetIds;
use aurora_llsd::{Llsd, Map};

fn ids(a: &Value, key: &str) -> Result<Vec<Uuid>, Error> {
    let values = a[key].as_array().ok_or_else(|| invalid("Expected an array of UUIDs"))?;
    if values.len() > 256 {
        return Err(invalid("Too many identifiers"));
    }
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok())
                .filter(|u| !u.is_nil())
                .ok_or_else(|| invalid("Invalid UUID"))
        })
        .collect()
}

fn rights(bits: i32) -> Value {
    json!({"online":bits&1!=0,"map":bits&2!=0,"modify":bits&4!=0})
}

pub(super) fn people(app: &mut App, name: &str, a: &Value) -> Reply {
    let w = &mut app.world;
    match name {
        "people.getNames" => {
            let names=ids(a,"ids")?.into_iter().map(|who|{
                if !w.rlva_can_name(who) {return json!({"id":who,"hidden":true});}
                if let Some(n)=w.social.avatar_names.get(&who){
                    json!({"id":who,"username":n.user_name(),"display_name":n.display_name,"complete":w.social.name_of(&who),"cached":true})
                }else{
                    w.social.want_name(who);
                    json!({"id":who,"cached":false})
                }
            }).collect::<Vec<_>>();
            Ok(json!({"names":names}))
        }
        "people.getFriends" => {
            let online_only = a["online_only"] == true;
            let friends=w.social.friends.iter().filter_map(|f|{
                let online=f.online && f.rights_has&1!=0;
                if (online_only&&!online)||!w.rlva_can_name(f.id){return None;}
                Some(json!({"id":f.id,"name":w.social.name_of(&f.id),"online":online,"i_grant_them":rights(f.rights_given),"they_grant_me":rights(f.rights_has)}))
            }).collect::<Vec<_>>();
            Ok(json!({"count":friends.len(),"friends":friends}))
        }
        "people.offerFriendship" => {
            let who = id(a, "avatar_id")?;
            if who == w.agent_id || who.is_nil() || w.social.is_friend(&who) || w.mutes.is_muted_id(&who) {
                return Err(denied("Cannot offer friendship to this resident"));
            }
            let message = a["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| aurora_i18n::tr!("ui-contacts-would-you-like-to-be-my-friend").to_string());
            if message.len() > 1023 {
                return Err(invalid("Friendship message is too long"));
            }
            let offer = crate::ui::contacts::friendship_offer(who, message, w.calling_card_folder());
            app.send(offer);
            Ok(json!({"sent":true}))
        }
        _ => Err(missing("Unknown people tool")),
    }
}

fn update(app: &mut App, a: &Value) -> Result<(), Error> {
    let w = &mut app.world;
    let target = w.agent_id;
    let mut data = Map::new();
    for (key, field) in [("about_text", "sl_about_text"), ("fl_about_text", "fl_about_text")] {
        if a.get(key).is_some() {
            let value = a[key].as_str().ok_or_else(|| invalid("Expected profile text"))?;
            if value.len() > 65000 {
                return Err(invalid("Profile text exceeds 65000 bytes"));
            }
            data.insert(field.into(), Llsd::String(value.to_owned()));
        }
    }
    for key in ["allow_publish", "hide_age"] {
        if let Some(flag) = a[key].as_bool() {
            data.insert(key.into(), Llsd::Boolean(flag));
        }
    }
    for (key, field) in [("image_id", "sl_image_id"), ("fl_image_id", "fl_image_id")] {
        if a.get(key).is_some() {
            let asset = Uuid::parse_str(string(a, key)?).map_err(|_| invalid("Invalid profile image UUID"))?;
            if !asset.is_nil()
                && (!AssetIds::diagnostics(w).shown(&asset)
                    || !w
                        .inventory
                        .items
                        .keys()
                        .any(|item| crate::world::inventory::actions::texture_asset(&w.inventory, *item) == Some(asset)))
            {
                return Err(denied("Choose a permitted texture in your inventory"));
            }
            data.insert(field.into(), Llsd::Uuid(asset));
        }
    }
    if data.is_empty() {
        return Err(invalid("Supply a profile field"));
    }
    let data = Llsd::Map(data);
    let update = w.save_profile(target, data);
    app.send(update);
    Ok(())
}

pub(super) fn matches_update(profile: &aurora_net::profile::AvatarProfile, fields: &Value) -> bool {
    fields.as_object().is_some_and(|updates| {
        updates.iter().all(|(key, value)| match key.as_str() {
            "allow_publish" => value.as_bool() == Some(profile.allow_publish()),
            "hide_age" => value.as_bool() == profile.hide_age,
            "fl_about_text" => value.as_str() == Some(&profile.fl_about),
            "about_text" => value.as_str() == Some(&profile.sl_about),
            "image_id" | "fl_image_id" => {
                value.as_str().and_then(|id| Uuid::parse_str(id).ok())
                    == Some(if key == "image_id" { profile.sl_image } else { profile.fl_image })
            }
            _ => false,
        })
    })
}

// UpdateProfile applies optimistically and only emits errors. Confirm via
// a fresh server profile, never the optimistic copy or a second write.
fn save(app: &mut App, a: &Value, state: &mut Value, ms: u64) -> Option<Reply> {
    let me = app.world.agent_id;
    if state["saving"].is_null() {
        if let Err(e) = update(app, a) {
            return Some(Err(e));
        }
        state["saving"] = json!(me);
        state["fields"] = a.clone();
        return None;
    }
    if state["failed"] == true {
        return Some(Err(denied("Profile update rejected")));
    }
    if state["verified"] == true {
        return Some(Ok(json!({"saved":true})));
    }
    if ms >= 12000 {
        return Some(Err(busy("Profile update sent, server confirmation unavailable")));
    }
    let attempt = state["attempt"].as_u64().unwrap_or_default() as usize;
    if [500, 2500, 6500].get(attempt).is_some_and(|&start| ms >= start) {
        state["checking"] = json!(true);
        state["attempt"] = json!(attempt + 1);
        app.world.profiles.refresh(me);
    }
    None
}

pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value, ms: u64) -> Option<Reply> {
    if name == "profile.setSelf" {
        return save(app, a, state, ms);
    }
    let who = if a.get("avatar_id").is_some() {
        match id(a, "avatar_id") {
            Ok(v) if !v.is_nil() => v,
            _ => return Some(Err(invalid("Invalid avatar_id"))),
        }
    } else {
        app.world.agent_id
    };
    let profiles = &mut app.world.profiles;
    let classifieds = name == "profile.getClassifieds";
    let key = if classifieds { "classified_ids" } else { "pick_ids" };
    let explicit = a.get(key).is_some();
    if !explicit && state["requested"] != true {
        state["requested"] = json!(true);
        if classifieds {
            state["classifieds_owner"] = json!(who);
            state["ads"] = json!([]);
            app.send(NetCommand::ClassifiedsRequest(who));
        } else {
            state["picks_owner"] = json!(who);
            profiles.refresh(who);
        }
        return None;
    }
    let w = &app.world;
    if name == "profile.get" {
        if ms < 12000 && (w.profiles.awaiting(&who) || w.profiles.get(&who).is_none()) {
            return None;
        }
        let Some(p) = w.profiles.get(&who) else {
            return Some(Err(missing("Profile unavailable")));
        };
        let assets = AssetIds::diagnostics(w);
        let groups = p
            .groups
            .iter()
            .map(|g| json!({"id":g.id,"name":w.rlva_filter_text(&g.name)}))
            .collect::<Vec<_>>();
        let picks = p
            .picks
            .iter()
            .map(|(id, name)| json!({"id":id,"name":w.rlva_filter_text(name)}))
            .collect::<Vec<_>>();
        let partner = w.rlva_can_name(p.partner).then_some(p.partner);
        return Some(Ok(
            json!({"avatar_id":who,"about_text":w.rlva_filter_text(&p.sl_about),"fl_about_text":w.rlva_filter_text(&p.fl_about),
            "image_id":assets.id(p.sl_image).to_string(),"fl_image_id":assets.id(p.fl_image).to_string(),"partner_id":partner,
            "profile_url":"","born_on":p.born.filter(|_|p.hide_age!=Some(true)||who==w.agent_id).map(|v|Llsd::Date(v).to_string_value()),"hide_age":p.hide_age,
            "allow_publish":p.allow_publish(),"notes":p.notes.as_deref().map(|s|w.rlva_filter_text(s)),"groups":groups,"picks":picks}),
        ));
    }
    let listing = if classifieds {
        if batch_ready(state, ms) {
            Some(ids(state, "ads").unwrap_or_default())
        } else {
            None
        }
    } else {
        w.profiles
            .get(&who)
            .filter(|p| !w.profiles.awaiting(&who) && (!p.legacy || state["legacy_list"] == true))
            .map(|p| p.picks.iter().take(256).map(|(id, _)| *id).collect())
    };
    if listing.is_none() && !explicit && ms < 10000 {
        return None;
    }
    let listing_answered = explicit || listing.is_some();
    let requested = if explicit {
        match ids(a, key) {
            Ok(ids) => ids,
            Err(e) => return Some(Err(e)),
        }
    } else {
        listing.unwrap_or_default()
    };
    if !requested.is_empty() && state["details"] != true {
        state["details"] = json!(true);
        for item in requested {
            if classifieds {
                app.send(NetCommand::ClassifiedInfoRequest(item));
            } else if !matches!(
                app.world.profiles.pick_read(who, item, Instant::now()),
                crate::world::profiles::PickRead::Wait
            ) {
                app.send(NetCommand::PickInfoRequest { creator: who, pick: item });
            }
        }
        return None;
    }
    let assets = AssetIds::diagnostics(w);
    let mut found = vec![];
    let mut absent = vec![];
    for id in requested {
        if classifieds {
            if let Some(c) = w.profiles.classifieds.get(&id).filter(|c| c.creator == who) {
                let g = c.pos_global;
                found.push(json!({"id":id,"name":w.rlva_filter_text(&c.name),"description":w.rlva_filter_text(&c.desc),"snapshot_id":assets.id(c.snapshot).to_string(),
                    "parcel_id":c.parcel,"parcel_name":c.parcel_name,"sim_name":c.sim_name,"pos_global":{"x":g.x,"y":g.y,"z":g.z},"category":c.category,
                    "creation_date":c.creation_date,"expiration_date":c.expiration_date,"flags":c.flags,"price_for_listing":c.price}));
                continue;
            }
        } else if let Some(p) = w.profiles.picks.get(&id).filter(|p| p.creator == who) {
            let g = p.pos_global;
            found.push(json!({"id":id,"name":w.rlva_filter_text(&p.name),"desc":w.rlva_filter_text(&p.desc),"snapshot_id":assets.id(p.snapshot).to_string(),
                "parcel_id":p.parcel,"sim_name":p.sim_name,"pos_global":{"x":g.x,"y":g.y,"z":g.z},"sort_order":p.sort_order,"enabled":p.enabled,
                "original_name":w.profiles.parcels.get(&p.parcel).map(|parcel|&parcel.name)}));
            continue;
        }
        absent.push(id);
    }
    if !absent.is_empty() && ms < 15000 {
        return None;
    }
    let key = if classifieds { "classifieds" } else { "picks" };
    Some(Ok(
        json!({"avatar_id":who,(key):found,"listing_answered":listing_answered,"missing":absent}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn save_confirmation_compares_only_requested_fields() {
        let profile = aurora_net::profile::AvatarProfile {
            sl_about: "Sample".into(),
            ..Default::default()
        };
        assert!(matches_update(&profile, &json!({"about_text":"Sample"})));
        assert!(!matches_update(&profile, &json!({"about_text":"Different"})));
        assert!(!matches_update(&profile, &json!({"hide_age":true})));
    }
    #[test]
    fn friend_rights_do_not_imply_see_online() {
        assert_eq!(rights(6), json!({"online":false,"map":true,"modify":true}));
    }
}
