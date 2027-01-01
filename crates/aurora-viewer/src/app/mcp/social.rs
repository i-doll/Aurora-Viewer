// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_im.cpp, newview/idmcptools_profile.cpp,
//     newview/idmcptools_groups.cpp, newview/idmcptools_notifications.cpp,
//     newview/idmcptools_avatars.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! Social calls run on the viewer thread. Re-evaluate the gate while a reply
//! is pending, since e.g. a name may become hidden during a directory lookup.
use super::*;
use crate::world::{ChatKind, Origin, Speaker, World};
use std::collections::{HashMap, VecDeque};
use std::time::{Instant, SystemTime};

mod avatars;
mod directory;
mod groups;
mod notices;
mod profile;

pub(super) use avatars::particles;
// Accumulate only replies matching this call. Profile and group lists may
// arrive in several packets, and a stale UI list may still be displayed.
pub(super) fn observe(event: &NetEvent, state: &mut Value) {
    match event {
        NetEvent::GroupNotices { group, notices } if state["notices_group"] == json!(group) => {
            let Some(rows) = state["notices"].as_array_mut() else { return };
            for n in notices {
                if rows.len() >= 512 {
                    break;
                }
                let key = json!(n.id);
                if !rows.iter().any(|r| r["notice_id"] == key) {
                    rows.push(json!({"notice_id":key,"subject":n.subject,"from":n.from,"has_attachment":n.has_attachment,"timestamp":n.timestamp}));
                }
            }
            state["batch"] = json!(true);
        }
        NetEvent::AvatarClassifieds { target, list } if state["classifieds_owner"] == json!(target) => {
            let Some(rows) = state["ads"].as_array_mut() else { return };
            for (ad, _) in list {
                if rows.len() >= 256 {
                    break;
                }
                let id = json!(ad);
                if !ad.is_nil() && !rows.contains(&id) {
                    rows.push(id)
                }
            }
            state["batch"] = json!(true);
        }
        NetEvent::AvatarPicks { target, .. } if state["picks_owner"] == json!(target) => state["legacy_list"] = json!(true),
        NetEvent::ProfileSaveFailed { target, .. } if state["saving"] == json!(target) => state["failed"] = json!(true),
        NetEvent::AvatarProfile(profile) if state["saving"] == json!(profile.id) && state["checking"] == true => {
            state["verified"] = json!(profile::matches_update(profile, &state["fields"]));
        }
        NetEvent::DirReply(_) => directory::observe(event, state),
        _ => {}
    }
}

fn batch_ready(state: &mut Value, ms: u64) -> bool {
    if state["batch"] == true {
        state["batch"] = json!(false);
        state["received_at"] = json!(ms);
    }
    state["received_at"].as_u64().is_some_and(|t| ms.saturating_sub(t) >= 300)
}

#[derive(Default)]
pub(crate) struct Session {
    started: bool,
    cursors: HashMap<Uuid, (u64, u64)>,
    incoming: VecDeque<(Uuid, crate::world::ChatLine)>,
    epoch: Option<Instant>,
}

fn stamp(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn im_session(me: Uuid, other: Uuid) -> Uuid {
    Uuid::from_u128(me.as_u128() ^ other.as_u128())
}

fn correspondent(w: &World, a: &Value) -> Result<Option<Uuid>, Error> {
    match (a.get("avatar_id"), a.get("session_id")) {
        (Some(_), Some(_)) => Err(invalid("Supply either avatar_id or session_id")),
        (Some(_), None) => Ok(Some(id(a, "avatar_id")?)),
        (None, Some(_)) => Ok(Some(im_session(w.agent_id, id(a, "session_id")?))),
        _ => Ok(None),
    }
}

fn visible(w: &World, who: Uuid) -> bool {
    w.rlva_can_name(who) && w.rlva_allows_im("recvim", who) && !w.mutes.is_muted_id(&who)
}

pub(super) fn tick(app: &mut App) {
    collect(&app.world, &mut app.mcp.social);
}

fn collect(w: &World, session: &mut Session) {
    session.epoch.get_or_insert_with(Instant::now);
    for im in &w.social.ims {
        let other = im.other;
        let end = im.clock.first + im.lines.len() as u64;
        let previous = session.cursors.insert(other, (im.clock.token, end));
        let from = match previous {
            Some((token, offset)) if token == im.clock.token => offset,
            None if session.started => im.clock.first,
            _ => continue,
        };
        if from >= end || w.is_group_session(&other) || !visible(w, other) {
            continue;
        }
        for line in im.lines.iter().skip(from.saturating_sub(im.clock.first) as usize) {
            if matches!(line.origin, Origin::Live)
                && matches!(line.kind, ChatKind::Im)
                && !line.blocked
                && line.speaker != Speaker::Hidden
                && line.source == other
            {
                if session.incoming.len() >= 500 {
                    session.incoming.pop_front();
                }
                session.incoming.push_back((other, line.clone()));
            }
        }
    }
    session.started = true;
    if session.cursors.len() > w.social.ims.len() {
        session.cursors.retain(|who, _| w.social.has_session(who));
    }
}

fn elapsed(app: &App, state: &mut Value) -> u64 {
    let now = app.mcp.social.epoch.map_or(0, |e| e.elapsed().as_millis() as u64);
    if !state.is_object() {
        *state = json!({});
    }
    let Some(start) = state["start"].as_u64() else {
        state["start"] = json!(now);
        return 0;
    };
    now.saturating_sub(start)
}

pub(super) fn gate(app: &App, name: &str, a: &Value) -> Result<(), Error> {
    let w = &app.world;
    let r = &w.rlva;
    let guard = |test: bool, which: &str| if test { Err(blocked(app, which)) } else { Ok(()) };
    if name.starts_with("search.") {
        guard(r.has("showsearch"), "showsearch")?;
        if name != "search.people" && name != "search.groups" {
            guard(r.has("showloc"), "showloc")?;
        }
    }
    if name.starts_with("avatars.") {
        guard(r.has("shownearby"), "shownearby")?;
        if name == "avatars.getNearby" {
            guard(r.has("showloc"), "showloc")?;
        }
    }
    if name.starts_with("profile.") || name.starts_with("avatars.") || name == "people.offerFriendship" {
        if a.get("avatar_id").is_some() {
            guard(!w.rlva_can_name(id(a, "avatar_id")?), "shownames")?;
        }
        if matches!(name, "profile.getPicks" | "profile.getClassifieds") {
            guard(r.has("showloc"), "showloc")?;
        }
    }
    match name {
        "profile.setSelf" => {
            guard(r.has("editprofile"), "editprofile")?;
            guard(
                (a.get("image_id").is_some() || a.get("fl_image_id").is_some()) && r.has("editpfp"),
                "editpfp",
            )?;
        }
        "im.send" | "people.offerFriendship" => {
            let peer = id(a, "avatar_id")?;
            guard(!w.rlva_can_name(peer), "shownames")?;
            guard(!w.rlva_can_start_im(peer), "startim")?;
            guard(!w.rlva_allows_im("sendim", peer), "sendim")?;
        }
        "im.replies" | "im.getMessages" => {
            if let Some(peer) = correspondent(w, a)? {
                guard(!w.rlva_can_name(peer), "shownames")?;
                guard(!w.rlva_allows_im("recvim", peer), "recvim")?;
            }
        }
        "people.getFriends" => guard(r.has("showcontacts"), "showcontacts")?,
        "group.activate" => guard(!w.rlva_can_change_group(), "setgroup")?,
        "group.sendIM" | "group.sendNotice" => {
            let group = id(a, "group_id")?;
            guard(!w.rlva_can_start_im(group), "startim")?;
            guard(!w.rlva_can_send_session(group), "sendim")?;
            guard(name == "group.sendNotice" && r.has("sendgroupnotice"), "sendgroupnotice")?;
        }
        "notifications.respond" => notices::gate(app, a)?,
        _ => {}
    }
    Ok(())
}

pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Option<Reply> {
    let ms = elapsed(app, state);
    match name.split('.').next()? {
        "profile" => profile::poll(app, name, a, state, ms),
        "people" => Some(profile::people(app, name, a)),
        "search" => directory::poll(app, name, a, state, ms),
        "group" => groups::poll(app, name, a, state, ms),
        "avatars" => avatars::poll(app, name, a, state, ms),
        "notifications" => Some(notices::call(app, name, a)),
        "im" => {
            let result = im(app, name, a);
            if name == "im.replies"
                && ms < a["wait_seconds"].as_u64().unwrap_or(0).min(30) * 1000
                && result.as_ref().is_ok_and(|v| v["replies"].as_array().is_some_and(Vec::is_empty))
            {
                None
            } else {
                Some(result)
            }
        }
        _ => Some(Err(missing("Unknown social tool"))),
    }
}

fn im(app: &mut App, name: &str, a: &Value) -> Reply {
    let w = &mut app.world;
    let me = w.agent_id;
    let peer = correspondent(w, a)?;
    let session = |other| im_session(me, other);
    match name {
        "im.send" => {
            let to = id(a, "avatar_id")?;
            let message = string(a, "message")?.to_owned();
            if to.is_nil() || to == me || w.is_group_session(&to) || message.contains('\0') || message.len() > 1023 {
                return Err(invalid("Expected a resident and a nonempty IM of at most 1023 bytes"));
            }
            if w.mutes.is_muted_id(&to) {
                return Err(denied("Unblock this resident in the viewer first"));
            }
            w.own_im(to, &message);
            app.send(NetCommand::SendIm { to, message });
            Ok(json!({"sent":true,"session_id":session(to)}))
        }
        "im.getConversations" => {
            let conversations = w
                .social
                .ims
                .iter()
                .filter(|s| !w.is_group_session(&s.other) && visible(w, s.other))
                .map(|s| json!({"session_id":session(s.other),"avatar_id":s.other,"name":w.social.name_of(&s.other),"num_unread":s.unread}))
                .collect::<Vec<_>>();
            Ok(json!({"conversations":conversations}))
        }
        "im.getMessages" => {
            let other = peer.ok_or_else(|| invalid("Specify avatar_id or session_id"))?;
            let im = w
                .social
                .ims
                .iter()
                .find(|s| s.other == other && !w.is_group_session(&other) && visible(w, other))
                .ok_or_else(|| missing("No such conversation"))?;
            let messages=im.lines.iter().rev().filter(|l|!l.blocked && l.speaker!=Speaker::Hidden && (l.kind.is_own() || matches!(l.kind,ChatKind::Im)))
                .take(a["limit"].as_u64().unwrap_or(20).clamp(1,500) as usize).map(|line|{
                    let from=if line.kind.is_own(){me}else{other};
                    json!({"from":w.social.name_of(&from),"from_id":from,"message":w.rlva_filter_text(&line.text),"time":crate::ui::chat::hhmm(line.time),"timestamp":stamp(line.time),"is_history":!matches!(line.origin,Origin::Live)})
                }).collect::<Vec<_>>();
            Ok(json!({"session_id":session(other),"messages":messages}))
        }
        "im.replies" => {
            let mut replies = Vec::new();
            app.mcp.social.incoming.retain(|(other,line)|{
                if !visible(w,*other){return false;}
                if peer.is_some_and(|p|p!=*other){return true;}
                replies.push(json!({"from_id":other,"from":w.social.name_of(other),"text":w.rlva_filter_text(&line.text),"time":stamp(line.time),"session_id":session(*other)}));
                false
            });
            Ok(json!({"replies":replies}))
        }
        _ => Err(missing("Unknown IM tool")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn im_session_round_trip() {
        let me = Uuid::from_u128(13);
        let peer = Uuid::from_u128(58);
        assert_eq!(im_session(me, im_session(me, peer)), peer);
        assert_eq!(im_session(me, peer), im_session(peer, me));
    }

    #[test]
    fn only_new_visible_live_im_is_queued_once() {
        let mut w = World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        w.agent_id = Uuid::from_u128(99);
        w.rlva.configure(true);
        let other = Uuid::from_u128(42);
        let push = |w: &mut World, origin| {
            w.conversation_line(
                other,
                crate::world::ChatLine {
                    time: SystemTime::now(),
                    from: "Test Resident".into(),
                    text: "sample".into(),
                    kind: ChatKind::Im,
                    source: other,
                    origin,
                    blocked: false,
                    beyond_range: false,
                    speaker: Speaker::Named,
                    private_history: false,
                },
            )
        };
        let mut session = Session::default();
        push(&mut w, Origin::Live);
        collect(&w, &mut session);
        push(&mut w, Origin::Log);
        push(&mut w, Origin::Live);
        collect(&w, &mut session);
        collect(&w, &mut session);
        assert_eq!(session.incoming.len(), 1);
        w.rlva_console_input("@recvim=n");
        push(&mut w, Origin::Live);
        collect(&w, &mut session);
        assert_eq!(session.incoming.len(), 1);
    }
}
