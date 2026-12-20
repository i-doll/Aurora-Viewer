// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/fslslbridge.cpp
//     Copyright (C) 2011-2017, The Phoenix Firestorm Project, Inc.
//     originally LGPL 2.1 only
//   [Firestorm] newview/idmcptools_chat.cpp
//     No copyright line in Five's custom fork source, originally LGPL 2.1
//   [Firestorm] newview/fs_resources/EBEDD1D2-A320-43f5-88CF-DD47BBCA5DFB.lsltxt
//     Tozh Taurog, Arrehn Oberlander, Tonya Souther, originally LGPL 2.1
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! The optional Firestorm 2.33 chat protocol. Only an already-worn bridge
//! can introduce its endpoint. The MCP client never supplies or sees a URL.
use super::*;
use aurora_net::{ChatSourceType, ChatType, bridge::valid_url};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::collections::{HashMap, VecDeque};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct State {
    candidate: Option<(Instant, Handshake)>,
    link: Option<Link>,
}
struct Handshake {
    object: Uuid,
    owner: Uuid,
    folder: Uuid,
    url: String,
}
struct Link {
    peer: Handshake,
    runtime: tokio::runtime::Handle,
    listens: HashMap<i32, Listen>,
    requests: HashMap<Uuid, (Instant, oneshot::Receiver<bool>)>,
    epoch: Instant,
}
struct Listen {
    expiry: Instant,
    opened: bool,
    buffer: VecDeque<Value>,
}

impl Handshake {
    fn parse(object: Uuid, owner: Uuid, message: &str) -> Option<Self> {
        let (url, folder) = message
            .strip_prefix("<bridgeURL>")?
            .strip_suffix("</bridgeAuth><bridgeVer>2.33</bridgeVer>")?
            .split_once("</bridgeURL><bridgeAuth>")?;
        let folder = Uuid::parse_str(folder).ok()?;
        if !valid_url(url) || folder.is_nil() || object.is_nil() || owner.is_nil() {
            return None;
        }
        Some(Self {
            object,
            owner,
            folder,
            url: url.to_owned(),
        })
    }
    fn worn(&self, w: &crate::world::World) -> bool {
        let Some(obj) = w.objects.index_of_uuid(&self.object).and_then(|i| w.objects.get(i)) else {
            return false;
        };
        let Some(item) = obj.attachment_item_id() else { return false };
        let inv = &w.inventory;
        self.owner == w.agent_id
            && Some(obj.key.region) == w.main_region
            && w.worn_attachment(&item) == w.objects.index_of_uuid(&self.object)
            && inv
                .items
                .get(&item)
                .is_some_and(|entry| entry.name == "#Firestorm LSL Bridge v2.33" && entry.parent == self.folder)
            && inv.folders.get(&self.folder).is_some_and(|f| {
                !f.library
                    && f.info.name == "#LSL Bridge"
                    && inv
                        .folders
                        .get(&f.info.parent)
                        .is_some_and(|root| !root.library && root.info.name == "#Firestorm" && root.info.parent == inv.root)
            })
            && crate::world::bridge::viewer_bridge(w, item, obj.attachment_point())
    }
}

impl Link {
    // ChatSend's only free text is base64. Do not accept raw command strings from clients.
    fn post(&self, command: String) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        let url = self.peer.url.clone();
        self.runtime.spawn(async move {
            let body = format!("<llsd><string>{command}</string></llsd>");
            let _ = tx.send(aurora_net::bridge::post_chat(&url, body).await.is_ok());
        });
        rx
    }

    fn observe(&mut self, text: &str) {
        if let Some(payload) = text.strip_prefix("<bridgeChat>").and_then(|v| v.strip_suffix("</bridgeChat>")) {
            let Some((chan, value)) = reply(payload, self.epoch.elapsed()) else {
                return;
            };
            if let Some(l) = self.listens.get_mut(&chan)
                && Instant::now() < l.expiry
            {
                if l.buffer.len() == 100 {
                    l.buffer.pop_front();
                }
                l.buffer.push_back(value);
            }
            return;
        }
        let Some((tag, rest)) = text.strip_suffix('>').and_then(|v| v.split_once(" channel=")) else {
            return;
        };
        let Some(chan) = rest.split_ascii_whitespace().next().and_then(|v| v.parse::<i32>().ok()) else {
            return;
        };
        match tag {
            "<bridgeChatOpened" => {
                if let Some(l) = self.listens.get_mut(&chan) {
                    l.opened = true
                }
            }
            "<bridgeChatError" => {
                self.listens.remove(&chan);
            }
            // A stop removes the local entry synchronously. A late acknowledgement
            // must not tear down a fresh listen on the same channel.
            _ => {}
        }
    }
    fn close(&mut self) {
        if !self.listens.is_empty() {
            self.listens.clear();
            drop(self.post("ChatStopListen|all".into()));
        }
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.close()
    }
}
fn reply(payload: &str, at: Duration) -> Option<(i32, Value)> {
    let mut fields = payload.split('|');
    let chan = fields.next()?.parse().ok()?;
    let from = Uuid::parse_str(fields.next()?).ok()?;
    let name = String::from_utf8(STANDARD.decode(fields.next()?).ok()?).ok()?;
    let text = String::from_utf8(STANDARD.decode(fields.next()?).ok()?).ok()?;
    fields
        .next()
        .is_none()
        .then(|| (chan, json!({"from_id":from,"from_name":name,"text":text,"time":at.as_secs_f64()})))
}

impl State {
    pub(super) fn observe(&mut self, event: &NetEvent) {
        let NetEvent::Chat(c) = event else { return };
        if !matches!(c.source_type, ChatSourceType::Object) || c.chat_type != ChatType::OwnerSay {
            return;
        }
        if let Some(hello) = Handshake::parse(c.source_id, c.owner_id, &c.message) {
            self.candidate = Some((Instant::now(), hello));
        } else if let Some(link) = &mut self.link
            && link.peer.object == c.source_id
            && link.peer.owner == c.owner_id
        {
            link.observe(&c.message)
        }
    }
}

pub(super) fn tick(app: &mut App) {
    let enabled = app.settings.mcp.bridge_chat && !app.demo;
    let restricted = actions::gate(app, "chat.replies", &Value::Null).is_err() || app.world.rlva.has("recvemote");
    let b = &mut app.mcp.bridge;
    if !enabled {
        *b = State::default();
        return;
    }
    if b.link.as_ref().is_some_and(|l| !l.peer.worn(&app.world)) {
        b.link = None
    }
    if let Some((start, peer)) = b.candidate.take() {
        if peer.worn(&app.world) {
            let link = Link {
                peer,
                runtime: app.net.runtime().clone(),
                listens: HashMap::new(),
                requests: HashMap::new(),
                epoch: Instant::now(),
            };
            drop(link.post("URL Confirmed".into()));
            b.link = Some(link);
        } else if start.elapsed() < Duration::from_secs(45) {
            b.candidate = Some((start, peer));
        }
    }
    if let Some(link) = &mut b.link {
        if restricted {
            link.close()
        }
        let now = Instant::now();
        link.requests.retain(|_, (until, _)| *until > now);
        while let Some(chan) = link.listens.iter().find_map(|(&chan, l)| (l.expiry <= now).then_some(chan)) {
            link.listens.remove(&chan);
            drop(link.post(format!("ChatStopListen|{chan}")));
        }
    }
}
pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Option<Reply> {
    match step(app, name, a, state) {
        Ok(value) => value.map(Ok),
        Err(e) => Some(Err(e)),
    }
}
fn step(app: &mut App, name: &str, a: &Value, s: &mut Value) -> Result<Option<Value>, Error> {
    if !app.settings.mcp.bridge_chat {
        return Err(denied("Bridge chat disabled"));
    }
    if matches!(name, "chat.listen" | "chat.replies") && app.world.rlva.has("recvemote") {
        return Err(blocked(app, "recvemote"));
    }
    let l = app
        .mcp
        .bridge
        .link
        .as_mut()
        .filter(|l| l.peer.worn(&app.world))
        .ok_or_else(|| missing("Wear Firestorm LSL Bridge v2.33 and wait for its handshake"))?;
    let now = Instant::now();
    let t = l.epoch.elapsed().as_secs_f64();
    let all = name == "chat.stopListen" && a.get("channel").is_none();
    let chan = if all {
        0
    } else {
        a["channel"]
            .as_i64()
            .and_then(|i| i32::try_from(i).ok())
            .ok_or_else(|| invalid("Invalid channel"))?
    };
    if name == "chat.replies" {
        let Some(listen) = l.listens.get_mut(&chan) else {
            if s.is_null() {
                return Err(missing("Call chat.listen first"));
            }
            return Ok(Some(json!({"channel":chan,"listening":false,"replies":[]})));
        };
        if s.is_null() {
            *s = json!({"until":t+a["wait_seconds"].as_u64().unwrap_or(0).min(30) as f64})
        }
        if listen.buffer.is_empty() && s["until"].as_f64().unwrap_or(0.) > t {
            return Ok(None);
        }
        return Ok(Some(
            json!({"channel":chan,"listening":true,"replies":std::mem::take(&mut listen.buffer)}),
        ));
    }
    if s.is_null() {
        if l.requests.len() >= 32 {
            return Err(busy("Bridge busy"));
        }
        let command = match name {
            "chat.send" => {
                let msg = string(a, "message")?;
                if msg.is_empty() || msg.len() > 1023 || msg.contains('\0') {
                    return Err(invalid("Expected 1–1023 UTF-8 bytes"));
                }
                let ty = a["type"].as_str().unwrap_or("say");
                if !matches!(ty, "say" | "shout" | "whisper") {
                    return Err(invalid("Invalid chat type"));
                }
                format!("ChatSend|{chan}|{ty}|{}", STANDARD.encode(msg))
            }
            "chat.listen" => {
                if !l.listens.contains_key(&chan) && l.listens.len() >= 4 {
                    return Err(busy("Four active bridge listeners"));
                }
                let secs = a["seconds"].as_u64().filter(|s| *s > 0).unwrap_or(30).min(120);
                let expiry = now + Duration::from_secs(secs);
                let listen = l.listens.entry(chan).or_insert_with(|| Listen {
                    expiry,
                    opened: false,
                    buffer: VecDeque::new(),
                });
                listen.expiry = expiry;
                listen.opened = false;
                format!("ChatListen|{chan}|{secs}")
            }
            "chat.stopListen" if all => {
                l.listens.clear();
                "ChatStopListen|all".into()
            }
            "chat.stopListen" => {
                l.listens.remove(&chan);
                format!("ChatStopListen|{chan}")
            }
            _ => return Err(invalid("Unknown bridge chat operation")),
        };
        let request = Uuid::new_v4();
        let rx = l.post(command);
        l.requests.insert(request, (now + Duration::from_secs(15), rx));
        *s = json!({"request":request,"until":t+5.});
        return Ok(None);
    }
    if s["delivered"] != true {
        let request = id(s, "request")?;
        let (_, rx) = l.requests.get_mut(&request).ok_or_else(|| missing("Bridge request expired"))?;
        let ok = match rx.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return Ok(None),
            result => result.unwrap_or(false),
        };
        l.requests.remove(&request);
        if !ok {
            if name == "chat.listen" {
                l.listens.remove(&chan);
            }
            return Err(busy("Bridge delivery failed"));
        }
        s["delivered"] = json!(true);
    }
    match name {
        "chat.send" => Ok(Some(json!({"sent":true}))),
        "chat.stopListen" => Ok(Some(json!({"stopped":true}))),
        _ => {
            let listen = l.listens.get(&chan).ok_or_else(|| missing("Bridge listener closed or refused"))?;
            if !listen.opened && t < s["until"].as_f64().unwrap_or_default() {
                return Ok(None);
            }
            Ok(Some(
                json!({"channel":chan,"listening":true,"confirmed":listen.opened,"expires_in":listen.expiry.saturating_duration_since(now).as_secs_f64()}),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bridge_reply_decodes_utf8_and_protocol_characters() {
        let sender = Uuid::new_v4();
        let payload = format!("-4|{sender}|{}|{}", STANDARD.encode("Name"), STANDARD.encode("α|<x>"));
        let (chan, result) = reply(&payload, Duration::ZERO).unwrap();
        assert_eq!(chan, -4);
        assert_eq!(result["text"], "α|<x>");
        assert!(reply(&(payload + "|extra"), Duration::ZERO).is_none());
        assert!(reply("1|bad|name|data", Duration::ZERO).is_none());
    }
    #[test]
    fn reject_untrusted_bridge_urls() {
        let user = Uuid::new_v4();
        let message =
            format!("<bridgeURL>https://example.invalid/cap/{user}</bridgeURL><bridgeAuth>{user}</bridgeAuth><bridgeVer>2.33</bridgeVer>");
        assert!(Handshake::parse(user, user, &message).is_none());
    }
}
