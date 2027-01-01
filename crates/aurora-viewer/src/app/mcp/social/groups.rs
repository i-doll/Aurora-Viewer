// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_groups.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

use super::*;
use aurora_net::groups::powers;

pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value, ms: u64) -> Option<Reply> {
    let w = &mut app.world;
    if name == "group.list" {
        let groups = w
            .groups
            .groups
            .iter()
            .map(|g| json!({"id":g.id,"name":w.rlva_filter_text(&g.name),"accept_notices":g.accept_notices}))
            .collect::<Vec<_>>();
        return Some(Ok(json!({"groups":groups,"active":w.groups.active})));
    }
    let group = match id(a, "group_id") {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if name == "group.getInfo" {
        if let Some(g) = w.search.groups.get(&group) {
            return Some(Ok(
                json!({"id":group,"name":w.rlva_filter_text(&g.name),"charter":w.rlva_filter_text(&g.charter),"member_count":g.members}),
            ));
        }
        if state["requested"] != true {
            state["requested"] = json!(true);
            app.send(NetCommand::GroupProfileRequest(group));
        }
        return (ms > 15000).then(|| Err(missing("Group profile unavailable")));
    }
    let Some(member) = w.groups.group(&group) else {
        return Some(Err(denied("Not a member of this group")));
    };
    if name == "group.getNotices" {
        if member.powers & powers::NOTICES_RECEIVE == 0 {
            return Some(Err(denied("Group role cannot receive notices")));
        }
        if state["requested"] != true {
            state["requested"] = json!(true);
            state["notices_group"] = json!(group);
            state["notices"] = json!([]);
            app.send(NetCommand::GroupNoticesListRequest(group));
            return None;
        }
        if batch_ready(state, ms) {
            let notices = state["notices"].as_array_mut()?;
            notices.sort_by_key(|n| std::cmp::Reverse(n["timestamp"].as_u64().unwrap_or_default()));
            for item in notices.iter_mut() {
                item["subject"] = json!(w.rlva_filter_text(item["subject"].as_str().unwrap_or_default()));
                if w.rlva.has("shownames") {
                    item["from"] = json!("");
                }
            }
            return Some(Ok(json!({"group_id":group,"notices":notices})));
        }
        return (ms > 15000).then(|| Err(missing("No response to notice request")));
    }
    Some(send(app, name, a, group))
}

fn send(app: &mut App, name: &str, a: &Value, group: Uuid) -> Reply {
    let w = &mut app.world;
    match name {
        "group.activate" => app.send(NetCommand::ActivateGroup(group)),
        "group.sendIM" => {
            let text = string(a, "message")?;
            if text.is_empty() || text.len() > 1023 {
                return Err(invalid("Group message must be 1 to 1023 bytes"));
            }
            if w.mutes.group_chat_muted(&group) {
                return Err(denied("Group chat is blocked"));
            }
            if w.groups.sessions.get(&group).is_none_or(|s| s.closed || !s.active) {
                w.start_group_chat(group, false);
            }
            w.send_session_im(group, text);
        }
        "group.sendNotice" => {
            if w.groups.group(&group).is_none_or(|g| g.powers & powers::NOTICES_SEND == 0) {
                return Err(denied("Group role cannot send notices"));
            }
            let subject = string(a, "subject")?;
            let text = string(a, "message")?;
            if subject.trim().is_empty() || subject.contains('|') || !subject.is_ascii() || subject.len() + text.len() > 1022 {
                return Err(invalid("Invalid notice subject or length"));
            }
            let (message, bucket) = aurora_net::groups::notice_to_send(subject, text, None);
            app.send(NetCommand::SendImDialog {
                to: group,
                dialog: crate::world::notifications::im::GROUP_NOTICE,
                id: Uuid::nil(),
                message,
                bucket,
            });
        }
        _ => return Err(missing("Unknown group tool")),
    }
    Ok(json!({"accepted":true}))
}
