// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_notifications.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

use super::*;
use crate::world::notifications::{Data, Notification, Response};

// A stale card identifier must not refer to another account's first notification.
fn token(me: Uuid, n: &Notification) -> String {
    let time = n.time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    Uuid::from_u128(me.as_u128() ^ time ^ ((n.id as u128) << 64)).to_string()
}

fn describe(w: &World, n: &Notification) -> Option<Value> {
    let (kind, name, buttons, payload) = match &n.data {
        Data::Dialog {
            object,
            buttons,
            channel,
            own_object,
            ..
        } => {
            let mut choices = buttons
                .iter()
                .map(|label| w.rlva_filter_text(label).into_owned())
                .collect::<Vec<_>>();
            choices.push("Ignore".into());
            if !own_object {
                choices.push("Block".into());
            }
            (
                "script_dialog",
                "ScriptDialog",
                json!(choices),
                json!({"object_id":object,"chat_channel":channel}),
            )
        }
        Data::TextBox { object, channel, .. } => (
            "script_textbox",
            "ScriptDialog",
            json!(["Ignore"]),
            json!({"object_id":object,"chat_channel":channel}),
        ),
        Data::Friend { from, .. } if w.rlva_can_name(*from) => (
            "offer_friendship",
            "OfferFriendship",
            json!(["Accept", "Decline"]),
            json!({"from_id":from}),
        ),
        Data::Inventory { from, task, .. } if w.rlva_can_name(*from) && !w.rlva.has("showinv") => (
            "offer_inventory",
            if *task { "ObjectGiveItem" } else { "UserGiveItem" },
            json!(["Keep", "Discard"]),
            json!({"from_id":from}),
        ),
        Data::Group { group, fee, .. } => (
            "invite_group",
            "JoinGroup",
            if *fee > 0 {
                json!(["Decline"])
            } else {
                json!(["Accept", "Decline"])
            },
            json!({"group_id":group,"fee":fee}),
        ),
        Data::Lure { from, change_rating, .. } if w.rlva_can_name(*from) => (
            "offer_teleport",
            "TeleportOffered",
            if *change_rating {
                json!(["Decline"])
            } else {
                json!(["Accept", "Decline"])
            },
            json!({"from_id":from}),
        ),
        Data::GroupNotice { group, .. } => (
            "group_notice",
            "GroupNotice",
            if n.offered_attachment().is_some() {
                json!(["Keep"])
            } else {
                json!([])
            },
            json!({"group_id":group}),
        ),
        Data::None => ("other", "SystemMessage", json!([]), json!({})),
        // Permission dialogs, experience prompts and external URLs require the viewer.
        _ => return None,
    };
    let body = w.rlva_filter_text(&n.body);
    Some(json!({"id":token(w.agent_id,n),"name":name,"type":kind,"message":body,"buttons":buttons,"payload":payload}))
}

fn find<'a>(w: &'a World, a: &Value) -> Result<&'a Notification, Error> {
    let key = string(a, "id")?;
    w.notifications
        .list
        .iter()
        .find(|n| token(w.agent_id, n) == key && describe(w, n).is_some())
        .ok_or_else(|| missing("Notification unavailable"))
}

pub(super) fn gate(app: &App, a: &Value) -> Result<(), Error> {
    let w = &app.world;
    let n = find(w, a)?;
    let button = a["button"].as_str().unwrap_or_default();
    match &n.data {
        Data::Dialog { channel, .. } | Data::TextBox { channel, .. } => {
            if *channel == 0 && w.rlva.has("sendchat") {
                return Err(blocked(app, "sendchat"));
            }
            if *channel != 0 && !w.rlva.allows_channel(*channel) {
                return Err(blocked(app, "sendchannel"));
            }
        }
        Data::Group { .. } if button == "Accept" && !w.rlva_can_join_groups() => return Err(blocked(app, "editgroups")),
        Data::Lure { from, .. } if button == "Accept" && !w.rlva_can_accept_teleport(*from, false) => {
            return Err(blocked(
                app,
                if w.agent.is_sitting() && w.rlva.has("unsit") {
                    "unsit"
                } else {
                    "tplure"
                },
            ));
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn call(app: &mut App, name: &str, a: &Value) -> Reply {
    let w = &mut app.world;
    match name {
        "notifications.list" => {
            let notifications = w.notifications.list.iter().filter_map(|n| describe(w, n)).collect::<Vec<_>>();
            Ok(json!({"notifications":notifications}))
        }
        "notifications.dismiss" => {
            let wanted = if a.get("id").is_some() { Some(find(w, a)?.id) } else { None };
            // Response::Dismiss sends decline packets for several kinds of offers.
            // Here we are only removing a card, never accepting or declining.
            let ids = w
                .notifications
                .list
                .iter()
                .filter(|n| wanted.is_none_or(|id| id == n.id) && describe(w, n).is_some())
                .map(|n| n.id)
                .collect::<std::collections::HashSet<_>>();
            w.notifications.list.retain(|n| !ids.contains(&n.id));
            Ok(json!({"dismissed":ids.len()}))
        }
        "notifications.respond" => {
            let n = find(w, a)?;
            let nid = n.id;
            let button = a["button"].as_str().unwrap_or_default();
            let text = a["text"].as_str();
            if text.is_some() && (!button.is_empty() || !matches!(n.data, Data::TextBox { .. })) {
                return Err(invalid("Text is only for a text box without a button"));
            }
            let mut truncated = false;
            let response = match (&n.data, button) {
                (Data::Dialog { buttons, own_object, .. }, b) => {
                    if let Some(index) = buttons.iter().position(|label| w.rlva_filter_text(label) == b) {
                        Response::Button(index)
                    } else if !own_object && b == "Block" {
                        Response::Block
                    } else if b == "Ignore" {
                        Response::Dismiss
                    } else {
                        return Err(invalid("Unknown script dialog button"));
                    }
                }
                (Data::TextBox { .. }, "Ignore") => Response::Dismiss,
                (Data::TextBox { .. }, "") if text.is_some() => {
                    let mut reply = text.unwrap_or_default().to_owned();
                    let original = reply.len();
                    crate::world::notifications::clamp_text_box_reply(&mut reply);
                    truncated = reply.len() != original;
                    w.notifications
                        .list
                        .iter_mut()
                        .find(|n| n.id == nid)
                        .ok_or_else(|| missing("Notification unavailable"))?
                        .text = reply;
                    Response::SendText
                }
                (Data::Inventory { .. }, "Keep")
                | (Data::GroupNotice { attachment: Some(_), .. }, "Keep")
                | (Data::Friend { .. } | Data::Group { fee: 0, .. } | Data::Lure { change_rating: false, .. }, "Accept") => {
                    Response::Accept
                }
                (Data::Inventory { .. }, "Discard") | (Data::Friend { .. } | Data::Group { .. } | Data::Lure { .. }, "Decline") => {
                    Response::Decline
                }
                _ => return Err(invalid("Choose an available notification button")),
            };
            let (commands, _) = w.respond_notification(nid, response);
            for command in commands {
                app.send(command);
            }
            Ok(json!({"responded":true,"button":if text.is_some(){"Send"}else{button},"truncated":truncated}))
        }
        _ => Err(missing("Unknown notification tool")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::notifications::Kind;

    #[test]
    fn permission_grants_and_membership_fees_stay_in_the_viewer() {
        let mut w = World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        w.agent_id = Uuid::from_u128(99);
        let invite = w.notifications.push(
            Kind::Group,
            "",
            "",
            Data::Group {
                group: Uuid::from_u128(50),
                tx: Uuid::from_u128(51),
                offline: false,
                fee: 20,
                confirming: true,
            },
        );
        let grant = w.notifications.push(
            Kind::Permissions,
            "",
            "",
            Data::Permissions {
                task: Uuid::from_u128(52),
                item: Uuid::from_u128(53),
                questions: 0x10,
                region: 42,
                experience: None,
                caution: None,
            },
        );
        let card = |id| w.notifications.list.iter().find(|n| n.id == id).unwrap();
        assert_eq!(describe(&w, card(invite)).unwrap()["buttons"], json!(["Decline"]));
        assert!(describe(&w, card(grant)).is_none());
        assert_ne!(token(w.agent_id, card(invite)), token(Uuid::from_u128(101), card(invite)));
    }
}
