// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm] newview/idmcptools_chat.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
//   [Firestorm] newview/fs_resources/EBEDD1D2-A320-43f5-88CF-DD47BBCA5DFB.lsltxt
//     Tozh Taurog, Arrehn Oberlander, Tonya Souther, originally LGPL 2.1
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! Chat on any channel for MCP clients, spoken and heard by Aurora's own
//! bridge (`world/bridge/query.lsl`). The client never supplies or sees a URL.
use super::*;
use aurora_net::{
    ChatSourceType, ChatType,
    bridge::{
        Endpoint,
        query::{self, ChatRequest, ChatVolume, MAX_CHAT_BYTES, MAX_CHAT_LISTENS, MAX_CHAT_SECONDS, POSE_STOP_CHANNEL, Query},
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::collections::{HashMap, HashSet, VecDeque};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct State {
    link: Option<Link>,
}
struct Link {
    object: Uuid,
    endpoint: Endpoint,
    /// The bridge answers now; its listeners outlive a short interruption.
    live: bool,
    runtime: tokio::runtime::Handle,
    listens: HashMap<i32, Listen>,
    /// Listens that ran to their end, kept until someone reads them.
    past: HashMap<i32, Listen>,
    requests: HashMap<Uuid, (Instant, oneshot::Receiver<bool>)>,
    epoch: Instant,
    /// One text at a time: the parts of two would mix, and so would their
    /// lines when [`Saying::seen`] looks for them.
    saying: Option<Saying>,
}
/// A `chat.ownerSay` on its way to the user's chat.
struct Saying {
    request: Uuid,
    until: Instant,
    object: Uuid,
    lines: usize,
    /// The first nearby line that can be one of its own.
    from: u64,
    since: std::time::SystemTime,
}
/// The longest `chat.listen`. The script holds one for MAX_CHAT_SECONDS only,
/// so that it closes by itself without a viewer: this side renews it.
const MAX_LISTEN_SECONDS: u32 = 3600;
const HOLD: Duration = Duration::from_secs(MAX_CHAT_SECONDS as u64);
const RENEW_RETRY: Duration = Duration::from_secs(5);
const MAX_LINES: usize = 100;
const MAX_PAST: usize = 16;

struct Listen {
    expiry: Instant,
    /// Until when the script certainly listens.
    held: Instant,
    /// The bridge answered the first request.
    confirmed: bool,
    /// A renewal on its way, and when it was sent.
    renewal: Option<(Instant, oneshot::Receiver<bool>)>,
    retry: Option<Instant>,
    /// The script did not listen for a while: a line may be missing.
    missed: bool,
    /// Lines a full buffer lost.
    dropped: usize,
    buffer: VecDeque<Line>,
    /// The first received half of a long line, by speaker.
    halves: HashMap<Uuid, (u8, Vec<u8>)>,
}

struct Line {
    from: Uuid,
    name: String,
    text: String,
    at: Duration,
    /// Already masked for @shownames, for @showloc.
    masked: [bool; 2],
}

impl Line {
    fn json(self) -> Value {
        json!({"from_id":self.from,"from_name":self.name,"text":self.text,"time":self.at.as_secs_f64()})
    }
}

impl Listen {
    fn new(expiry: Instant) -> Self {
        Self {
            expiry,
            held: expiry,
            confirmed: false,
            renewal: None,
            retry: None,
            missed: false,
            dropped: 0,
            buffer: VecDeque::new(),
            halves: HashMap::new(),
        }
    }
    /// The bridge got a request that ends at `expiry`, for the first time or
    /// again.
    fn ask(&mut self, now: Instant, expiry: Instant) {
        self.expiry = expiry;
        self.held = expiry.min(now + HOLD);
        self.renewal = None;
        self.retry = None;
    }
    /// Follows the renewals. True when one is to be sent now.
    fn renews(&mut self, now: Instant, live: bool) -> bool {
        if let Some((sent, rx)) = &mut self.renewal {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => {}
                Ok(true) => {
                    self.held = *sent + HOLD;
                    self.renewal = None;
                }
                _ => {
                    self.renewal = None;
                    self.retry = Some(now + RENEW_RETRY);
                }
            }
        }
        self.missed |= now >= self.held;
        live && self.confirmed
            && self.renewal.is_none()
            && self.retry.is_none_or(|at| now >= at)
            && self.expiry > self.held
            && self.held.saturating_duration_since(now) < HOLD / 2
    }
    /// The script closed its listeners, with a teleport or a reset.
    fn interrupt(&mut self, now: Instant) {
        self.held = now;
        self.renewal = None;
        self.retry = None;
        self.missed = true;
    }
    /// Drops the oldest lines of a full buffer. After [`hide_restricted`]: the
    /// count must not tell of lines it left out.
    fn trim(&mut self) {
        while self.buffer.len() > MAX_LINES {
            self.buffer.pop_front();
            self.dropped += 1;
        }
    }
    /// What `chat.replies` answers. Silence is told from lost lines.
    fn report(&mut self, channel: i32, now: Instant) -> Value {
        let expired = self.expiry <= now;
        let replies: Vec<_> = self.buffer.drain(..).map(Line::json).collect();
        let mut out = json!({"channel":channel,"listening":!expired && now < self.held,"replies":replies});
        if expired {
            out["expired"] = json!(true);
        } else {
            out["expires_in"] = json!(self.expiry.saturating_duration_since(now).as_secs_f64());
        }
        if std::mem::take(&mut self.missed) {
            out["interrupted"] = json!(true);
            out["note"] = json!(
                "The bridge stopped listening for a while (a teleport, a script reset or a lost connection), so lines may be missing. The viewer reopens the listen by itself until it expires."
            );
        }
        if self.dropped > 0 {
            out["dropped"] = json!(std::mem::take(&mut self.dropped));
        }
        out
    }
    fn hear(&mut self, line: Heard, at: Duration) {
        let bytes = if line.parts == 1 {
            line.text
        } else {
            match self.halves.remove(&line.from) {
                Some((1, first)) if line.part == 2 => [first, line.text].concat(),
                Some((2, second)) if line.part == 1 => [line.text, second].concat(),
                _ => {
                    if self.halves.len() < 100 {
                        self.halves.insert(line.from, (line.part, line.text));
                    }
                    return;
                }
            }
        };
        let Ok(text) = String::from_utf8(bytes) else { return };
        if self.buffer.len() >= 10 * MAX_LINES {
            self.buffer.pop_front();
        }
        self.buffer.push_back(Line {
            from: line.from,
            name: line.name,
            text,
            at,
            masked: [false; 2],
        });
    }
}

impl Link {
    fn post(&self, request: ChatRequest) -> oneshot::Receiver<bool> {
        self.post_all(vec![request])
    }
    /// One after the other, so that the lines arrive in order.
    fn post_all(&self, requests: Vec<ChatRequest>) -> oneshot::Receiver<bool> {
        self.post_after(Vec::new(), requests)
    }
    /// Once `earlier` are answered: a renewal still on its way would reopen
    /// the channel after its stop.
    fn post_after(&self, earlier: Vec<oneshot::Receiver<bool>>, requests: Vec<ChatRequest>) -> oneshot::Receiver<bool> {
        let (tx, rx) = oneshot::channel();
        let endpoint = self.endpoint.clone();
        self.runtime.spawn(async move {
            for sent in earlier {
                let _ = sent.await;
            }
            for request in requests {
                if query::send(endpoint.clone(), Query::Chat(request)).await.is_err() {
                    let _ = tx.send(false);
                    return;
                }
            }
            let _ = tx.send(true);
        });
        rx
    }
    fn observe(&mut self, text: &str) {
        if let Some(line) = Heard::parse(text)
            && let Some(listen) = self.listens.get_mut(&line.channel)
            && Instant::now() < listen.expiry
        {
            listen.hear(line, self.epoch.elapsed());
        }
    }
    fn stop(&mut self, channel: i32) -> (Option<Listen>, oneshot::Receiver<bool>) {
        let mut listen = self.listens.remove(&channel);
        let renewal = listen.as_mut().and_then(|l| l.renewal.take()).map(|(_, rx)| rx);
        (
            listen,
            self.post_after(renewal.into_iter().collect(), vec![ChatRequest::Stop(channel)]),
        )
    }
    fn stop_all(&mut self) -> oneshot::Receiver<bool> {
        let renewals = self.listens.drain().filter_map(|(_, l)| l.renewal).map(|(_, rx)| rx).collect();
        self.post_after(renewals, vec![ChatRequest::StopAll])
    }
    fn close(&mut self) {
        self.past.clear();
        if !self.listens.is_empty() {
            drop(self.stop_all());
        }
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.close()
    }
}

impl Saying {
    /// How many of its lines the user got, in the nearby chat and in the
    /// script debug window (which takes them with that preference on). The
    /// bridge says nothing else that shows.
    fn seen(&self, world: &crate::world::World) -> (usize, usize) {
        let ours = |line: &&crate::world::ChatLine| {
            line.source == self.object && matches!(line.kind, crate::world::ChatKind::Object(ChatType::OwnerSay))
        };
        let skip = self.from.saturating_sub(world.chat_clock.first) as usize;
        (
            world.chat.iter().skip(skip).filter(ours).count(),
            world
                .script_debug
                .lines
                .iter()
                .filter(|l| l.time >= self.since)
                .filter(ours)
                .count(),
        )
    }
}

const MAX_OWNER_SAY_BYTES: usize = 4096;

/// A line the viewer would take for RLV commands or for a bridge's own
/// message, instead of showing it.
fn swallowed(line: &str) -> bool {
    ["@", "<aurora", "<bridge", "<clientAO"].iter().any(|tag| line.starts_with(tag))
}

/// The lines `text` is said in: llOwnerSay cuts one at 1024 bytes. Split at a
/// space when there is one in the second half, always between characters, and
/// never so that a line starts with what [`swallowed`] refuses.
fn owner_lines(text: &str) -> Result<Vec<String>, &'static str> {
    let mut rest = text.trim();
    if rest.is_empty() || rest.len() > MAX_OWNER_SAY_BYTES || rest.contains('\0') {
        return Err("Expected 1–4096 UTF-8 bytes, not only spaces");
    }
    if swallowed(rest) {
        return Err(
            "The text can't start with @ (the viewer would run it as an RLV command) or with a bridge tag: put another character first",
        );
    }
    let mut lines = Vec::new();
    while rest.len() > MAX_CHAT_BYTES {
        let fits = |cut: &usize| !swallowed(rest[*cut..].trim_start());
        let cuts = || (1..=MAX_CHAT_BYTES).rev().filter(|cut| rest.is_char_boundary(*cut)).filter(fits);
        let cut = cuts()
            .take_while(|cut| *cut > MAX_CHAT_BYTES / 2)
            .find(|cut| rest[*cut..].starts_with(char::is_whitespace))
            .or_else(|| cuts().next())
            .ok_or("The text is too long to split without a line starting with @: shorten it")?;
        lines.push(rest[..cut].trim_end().to_owned());
        rest = rest[cut..].trim_start();
    }
    lines.push(rest.to_owned());
    Ok(lines)
}

/// One `<auroraBridgeChat>` line of `query.lsl`: a whole message or half.
#[derive(Debug, PartialEq)]
struct Heard {
    channel: i32,
    from: Uuid,
    name: String,
    part: u8,
    parts: u8,
    text: Vec<u8>,
}
impl Heard {
    fn parse(line: &str) -> Option<Self> {
        let body = line.strip_prefix("<auroraBridgeChat>")?.strip_suffix("</auroraBridgeChat>")?;
        let fields: Vec<_> = body.split('|').collect();
        let [channel, from, name, part, parts, text] = fields[..] else {
            return None;
        };
        let line = Self {
            channel: channel.parse().ok()?,
            from: Uuid::parse_str(from).ok()?,
            name: String::from_utf8(STANDARD.decode(name).ok()?).ok()?,
            part: part.parse().ok()?,
            parts: parts.parse().ok()?,
            text: STANDARD.decode(text).ok()?,
        };
        ((1..=2).contains(&line.parts) && (1..=line.parts).contains(&line.part)).then_some(line)
    }
}

impl State {
    pub(super) fn observe(&mut self, event: &NetEvent) {
        if let NetEvent::Chat(c) = event
            && let Some(link) = &mut self.link
            && matches!(c.source_type, ChatSourceType::Object)
            && c.chat_type == ChatType::OwnerSay
            && c.source_id == link.object
        {
            link.observe(&c.message);
        }
    }
}

/// The channels to close: expired, restricted since they were opened, or
/// never confirmed by the bridge.
fn ended(listens: &HashMap<i32, Listen>, rlva: &crate::world::rlva::Rlva, now: Instant) -> Vec<i32> {
    listens
        .iter()
        .filter(|(chan, l)| l.expiry <= now || (!l.confirmed && l.held <= now) || actions::listen_block(rlva, **chan).is_some())
        .map(|(chan, _)| *chan)
        .collect()
}

/// Leaves out of what was heard, without a sign of it, what a restriction
/// hides from the user. Under @shownearby, what other residents said (a
/// dialog's button comes from the avatar who pressed it): it would tell who is
/// around. Under @shownames and @showloc, all but what the user's own objects
/// said, worn or rezzed, whose names and places are masked as in the nearby
/// chat.
/// Residents speak on the positive channels: under any of the three, only the
/// user's own words stay there, as typed.
fn hide_restricted(channel: i32, listen: &mut Listen, world: &crate::world::World, around: &HashSet<Uuid>) {
    let active = ["shownames", "showloc"].map(|rule| world.rlva.has(rule));
    let private = active.contains(&true);
    if channel > 0 && (private || world.rlva.has("shownearby")) {
        listen.buffer.retain(|line| line.from == world.agent_id);
        return;
    }
    listen.buffer.retain_mut(|line| {
        if around.contains(&line.from) || private && !own_object(world, line.from) {
            return false;
        }
        // Once for each restriction: a stand-in is not masked again.
        if active.iter().zip(line.masked).any(|(active, masked)| *active && !masked) {
            line.name = world.rlva_filter_script_text(&line.name);
            line.text = world.rlva_filter_script_text(&line.text);
            line.masked = active;
        }
        true
    });
}

/// Whether `source` is a prim of the user's: worn, or in a rezzed linkset they
/// own. Never through an avatar: a resident sitting on such an object, and
/// what they wear, hang from it.
fn own_object(world: &crate::world::World, source: Uuid) -> bool {
    if world.rlva_own_attachment_root(source).is_some() {
        return true;
    }
    let mut object = world.objects.index_of_uuid(&source).and_then(|i| world.objects.get(i));
    let mut own = false;
    for _ in 0..64 {
        let Some(o) = object else { return own };
        if o.is_avatar() {
            return false;
        }
        own |= o.update_flags & crate::ui::context::flags::OBJECT_YOU_OWNER != 0;
        object = world.objects.parent_of(o).and_then(|i| world.objects.get(i));
    }
    false
}

/// The listens a renewed bridge takes over: its script closed them, and
/// [`Listen::renews`] opens them again.
fn carried(mut listens: HashMap<i32, Listen>, now: Instant) -> HashMap<i32, Listen> {
    listens.retain(|_, l| l.confirmed);
    listens.values_mut().for_each(|l| l.interrupt(now));
    listens
}

/// Keeps a listen that ran to its end readable.
fn retire(past: &mut HashMap<i32, Listen>, channel: i32, listen: Listen) {
    past.insert(channel, listen);
    if past.len() > MAX_PAST
        && let Some(oldest) = past.iter().min_by_key(|(_, l)| l.expiry).map(|(chan, _)| *chan)
    {
        past.remove(&oldest);
    }
}

/// The other residents around, for [`hide_restricted`]; none without
/// @shownearby.
fn residents_hidden(world: &crate::world::World) -> HashSet<Uuid> {
    if !world.rlva.has("shownearby") {
        return HashSet::new();
    }
    crate::world::radar::sightings(world)
        .into_iter()
        .map(|s| s.id)
        .filter(|id| *id != world.agent_id)
        .collect()
}

pub(super) fn tick(app: &mut App) {
    let enabled = app.settings.mcp.bridge_chat && !app.demo && app.in_world();
    let peer = app.bridge_runtime.chat_peer();
    let b = &mut app.mcp.bridge;
    if !enabled {
        *b = State::default();
        return;
    }
    // A new token means the script renewed its URL and closed its listeners.
    if let Some((object, endpoint)) = &peer
        && b.link
            .as_ref()
            .is_none_or(|l| l.object != *object || l.endpoint.token != endpoint.token)
    {
        let now = Instant::now();
        let (listens, past, epoch) = b.link.as_mut().map_or_else(
            || (HashMap::new(), HashMap::new(), now),
            |old| {
                (
                    carried(std::mem::take(&mut old.listens), now),
                    std::mem::take(&mut old.past),
                    old.epoch,
                )
            },
        );
        b.link = Some(Link {
            object: *object,
            endpoint: endpoint.clone(),
            live: true,
            runtime: app.net.runtime().clone(),
            listens,
            past,
            requests: HashMap::new(),
            epoch,
            saying: None,
        });
    }
    if let Some(link) = &mut b.link {
        link.live = peer.is_some();
        let now = Instant::now();
        link.requests.retain(|_, (until, _)| *until > now);
        for chan in ended(&link.listens, &app.world.rlva, now) {
            if let (Some(listen), _) = link.stop(chan)
                && listen.confirmed
            {
                retire(&mut link.past, chan, listen);
            }
        }
        let kept = Duration::from_secs(MAX_LISTEN_SECONDS.into());
        link.past
            .retain(|chan, l| now < l.expiry + kept && actions::listen_block(&app.world.rlva, *chan).is_none());
        let live = link.live;
        let due: Vec<_> = link
            .listens
            .iter_mut()
            .filter_map(|(chan, l)| l.renews(now, live).then_some(*chan))
            .collect();
        for channel in due {
            let rx = link.post(ChatRequest::Listen {
                channel,
                seconds: MAX_CHAT_SECONDS,
            });
            if let Some(listen) = link.listens.get_mut(&channel) {
                listen.renewal = Some((now, rx));
            }
        }
        // each frame, not when they are read: the speaker may have left
        if link.listens.values().chain(link.past.values()).any(|l| !l.buffer.is_empty()) {
            let around = residents_hidden(&app.world);
            for (chan, listen) in link.listens.iter_mut().chain(&mut link.past) {
                hide_restricted(*chan, listen, &app.world, &around);
                listen.trim();
            }
        }
    }
}
pub(super) fn poll(app: &mut App, name: &str, a: &Value, state: &mut Value) -> Option<Reply> {
    match step(app, name, a, state) {
        Ok(value) => value.map(Ok),
        Err(e) => Some(Err(e)),
    }
}
/// Waits until the viewer has shown the lines: the bridge's answer says only
/// that they were said, and a block, a filter or a setting may still take them.
fn owner_say(world: &crate::world::World, l: &mut Link, a: &Value, s: &mut Value) -> Result<Option<Value>, Error> {
    let now = Instant::now();
    if s.is_null() {
        let speaker = a["name"].as_str().unwrap_or("Iris").trim();
        if !query::valid_speaker(speaker) {
            return Err(invalid("The name takes 1–63 printable ASCII characters, without |"));
        }
        let lines = owner_lines(&world.rlva_filter_addresses(string(a, "text")?)).map_err(invalid)?;
        if world.own_object_muted(l.object, speaker) {
            return Err(denied(
                "Not said: the user's block list hides this name or the bridge, so they would not see it",
            ));
        }
        if l.saying.as_ref().is_some_and(|saying| saying.until > now) {
            return Err(busy("Another chat.ownerSay is still being said"));
        }
        let request = Uuid::new_v4();
        let until = now + Duration::from_secs(25);
        l.saying = Some(Saying {
            request,
            until,
            object: l.object,
            lines: lines.len(),
            from: world.chat_clock.first + world.chat.len() as u64,
            since: std::time::SystemTime::now(),
        });
        let rx = l.post_all(
            lines
                .into_iter()
                .map(|text| ChatRequest::OwnerSay {
                    name: speaker.to_owned(),
                    text,
                })
                .collect(),
        );
        l.requests.insert(request, (until, rx));
        *s = json!({"request":request});
        return Ok(None);
    }
    let request = id(s, "request")?;
    let expired = || missing("Bridge request expired: the user may not have seen the text, or only its start");
    let saying = l.saying.as_mut().filter(|saying| saying.request == request).ok_or_else(expired)?;
    if s["delivered"] != true {
        let (_, rx) = l.requests.get_mut(&request).ok_or_else(expired)?;
        let ok = match rx.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) => return Ok(None),
            result => result.unwrap_or(false),
        };
        l.requests.remove(&request);
        if !ok {
            l.saying = None;
            return Err(busy(
                "Bridge delivery failed: the user may not have seen the text, or only its start",
            ));
        }
        saying.until = now + Duration::from_secs(4);
        s["delivered"] = json!(true);
    }
    let (nearby, debug) = saying.seen(world);
    let lines = saying.lines;
    if nearby + debug < lines {
        if now < saying.until {
            return Ok(None);
        }
        l.saying = None;
        return Err(denied(format!(
            "The bridge said it, but the viewer showed {} of its {lines} lines: a chat filter or spam protection may have taken the rest",
            nearby + debug
        )));
    }
    l.saying = None;
    let place = if debug > 0 { "script_debug_window" } else { "nearby_chat" };
    let mut shown = json!({"shown":true,"where":place,"lines":lines});
    if world.rlva.has("shownames") || world.rlva.has("showloc") {
        shown["note"] = json!("@shownames or @showloc is active: names or places in the text may be hidden from the user");
    }
    Ok(Some(shown))
}
fn step(app: &mut App, name: &str, a: &Value, s: &mut Value) -> Result<Option<Value>, Error> {
    if !app.settings.mcp.bridge_chat {
        return Err(denied("Bridge chat disabled"));
    }
    let l = app
        .mcp
        .bridge
        .link
        .as_mut()
        .filter(|l| l.live || name == "chat.replies")
        .ok_or_else(|| missing("Aurora's bridge is not ready: keep it enabled and worn, and wait for its scripts"))?;
    let now = Instant::now();
    let t = l.epoch.elapsed().as_secs_f64();
    if name == "chat.ownerSay" {
        return owner_say(&app.world, l, a, s);
    }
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
        if let Some(mut listen) = l.past.remove(&chan).filter(|_| !l.listens.contains_key(&chan)) {
            hide_restricted(chan, &mut listen, &app.world, &residents_hidden(&app.world));
            listen.trim();
            return Ok(Some(listen.report(chan, now)));
        }
        let Some(listen) = l.listens.get_mut(&chan) else {
            if s.is_null() {
                return Err(missing(
                    "No listen on this channel: it was never opened, was stopped or already read to its end, or a relog, a restart or a restriction closed it, and then lines may have been lost. Call chat.listen",
                ));
            }
            return Ok(Some(json!({"channel":chan,"listening":false,"replies":[]})));
        };
        if s.is_null() {
            *s = json!({"until":t+a["wait_seconds"].as_u64().unwrap_or(0).min(30) as f64})
        }
        if !listen.buffer.is_empty() {
            hide_restricted(chan, listen, &app.world, &residents_hidden(&app.world));
            listen.trim();
        }
        if listen.buffer.is_empty() && !listen.missed && s["until"].as_f64().unwrap_or(0.) > t {
            return Ok(None);
        }
        return Ok(Some(listen.report(chan, now)));
    }
    if s.is_null() {
        if l.requests.len() >= 32 {
            return Err(busy("Bridge busy"));
        }
        let mut earlier = None;
        let request = match name {
            "chat.send" => {
                let msg = string(a, "message")?;
                if msg.is_empty() || msg.len() > MAX_CHAT_BYTES || msg.contains('\0') {
                    return Err(invalid("Expected 1–1023 UTF-8 bytes"));
                }
                let volume = match a["type"].as_str().unwrap_or("say") {
                    "say" => ChatVolume::Say,
                    "shout" => ChatVolume::Shout,
                    "whisper" => ChatVolume::Whisper,
                    _ => return Err(invalid("Invalid chat type")),
                };
                ChatRequest::Send {
                    channel: chan,
                    volume,
                    text: msg.to_owned(),
                }
            }
            "chat.listen" => {
                if chan == POSE_STOP_CHANNEL {
                    return Err(invalid("The bridge uses this channel itself"));
                }
                if !l.listens.contains_key(&chan) && l.listens.len() >= MAX_CHAT_LISTENS {
                    return Err(busy("Four active bridge listeners"));
                }
                let seconds = a["seconds"]
                    .as_u64()
                    .filter(|s| *s > 0)
                    .map_or(30, |s| s.min(MAX_LISTEN_SECONDS.into()) as u32);
                let expiry = now + Duration::from_secs(seconds.into());
                let unread = l.past.remove(&chan);
                let listen = l.listens.entry(chan).or_insert_with(|| {
                    let mut listen = Listen::new(expiry);
                    if let Some(old) = unread {
                        (listen.buffer, listen.missed, listen.dropped) = (old.buffer, old.missed, old.dropped);
                    }
                    listen
                });
                listen.ask(now, expiry);
                ChatRequest::Listen {
                    channel: chan,
                    seconds: seconds.min(MAX_CHAT_SECONDS),
                }
            }
            "chat.stopListen" if all => {
                l.past.clear();
                earlier = Some(l.stop_all());
                ChatRequest::StopAll
            }
            "chat.stopListen" => {
                l.past.remove(&chan);
                earlier = Some(l.stop(chan).1);
                ChatRequest::Stop(chan)
            }
            _ => return Err(invalid("Unknown bridge chat operation")),
        };
        let rx = earlier.unwrap_or_else(|| l.post(request));
        let request = Uuid::new_v4();
        l.requests.insert(request, (now + Duration::from_secs(15), rx));
        *s = json!({"request":request});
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
            if name == "chat.listen"
                && let Some(listen) = l.listens.get_mut(&chan)
            {
                // one already open keeps its lines, and is renewed
                match listen.confirmed {
                    true => listen.interrupt(now),
                    false => drop(l.listens.remove(&chan)),
                }
            }
            return Err(busy("Bridge delivery failed"));
        }
        s["delivered"] = json!(true);
    }
    match name {
        "chat.send" => Ok(Some(json!({"sent":true}))),
        "chat.stopListen" => Ok(Some(json!({"stopped":true}))),
        _ => {
            let listen = l
                .listens
                .get_mut(&chan)
                .ok_or_else(|| missing("Bridge listener closed or refused"))?;
            listen.confirmed = true;
            Ok(Some(
                json!({"channel":chan,"listening":true,"confirmed":true,"expires_in":listen.expiry.saturating_duration_since(now).as_secs_f64()}),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(from: Uuid, part: u8, parts: u8, text: &[u8]) -> String {
        format!(
            "<auroraBridgeChat>-4|{from}|{}|{part}|{parts}|{}</auroraBridgeChat>",
            STANDARD.encode("Relais é"),
            STANDARD.encode(text)
        )
    }
    fn heard(from: Uuid, part: u8, parts: u8, text: &[u8]) -> Heard {
        Heard::parse(&line(from, part, parts, text)).expect("line")
    }

    #[test]
    fn recvchat_and_recvemote_close_the_public_channel_only() {
        use aurora_net::{ChatMessage, ChatSourceType, ChatType};
        let mut rlva = crate::world::rlva::Rlva::default();
        rlva.configure(true);
        let say = |text: &str, rlva: &mut crate::world::rlva::Rlva| {
            assert!(rlva.receive(&ChatMessage {
                from_name: "Relay test".into(),
                source_id: Uuid::from_u128(1),
                owner_id: Uuid::from_u128(2),
                source_type: ChatSourceType::Object,
                chat_type: ChatType::OwnerSay,
                region: None,
                position: glam::Vec3::ZERO,
                message: text.into(),
            }));
        };
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let mut listens: HashMap<i32, Listen> = [0, 5, -4].map(|chan| (chan, Listen::new(later))).into();
        assert!(ended(&listens, &rlva, now).is_empty());
        for rule in ["recvchat", "recvemote"] {
            say(&format!("@{rule}=n"), &mut rlva);
            assert_eq!(actions::listen_block(&rlva, 0), Some(rule));
            assert_eq!(ended(&listens, &rlva, now), [0], "{rule}");
            say(&format!("@{rule}=y"), &mut rlva);
        }
        say("@recvchat=n,recvemote=n", &mut rlva);
        for chan in ended(&listens, &rlva, now) {
            listens.remove(&chan);
        }
        for _ in 0..3 {
            assert!(ended(&listens, &rlva, now).is_empty(), "the other channels stay open");
        }
        let line = heard(Uuid::from_u128(7), 1, 1, b"ok");
        listens.get_mut(&-4).expect("open").hear(line, Duration::from_secs(2));
        assert_eq!(listens[&-4].buffer[0].text, "ok");
        assert_eq!(ended(&listens, &rlva, later).len(), 2, "they still expire");
        say("@shownames=n", &mut rlva);
        assert!(ended(&listens, &rlva, now).is_empty(), "@shownames closes the public channel alone");
        assert_eq!(actions::listen_block(&rlva, 0), Some("shownames"));
    }

    #[test]
    fn shownearby_leaves_the_scripts_channels_open_but_hides_who_speaks_there() {
        let mut world = crate::world::World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        let region: aurora_net::RegionHandle = 1;
        world.main_region = Some(region);
        world.rlva.configure(true);
        let (me, other, object) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        world.agent_id = me;
        world.coarse.insert(region, vec![(me, glam::Vec3::ZERO), (other, glam::Vec3::ONE)]);
        let now = Instant::now();
        let listens: HashMap<i32, Listen> = [0, 5, -4].map(|chan| (chan, Listen::new(now + Duration::from_secs(60)))).into();
        let mut listen = Listen::new(now);
        for from in [me, other, object] {
            listen.hear(heard(from, 1, 1, b"ok"), Duration::from_secs(2));
        }
        hide_restricted(-4, &mut listen, &world, &residents_hidden(&world));
        assert_eq!(listen.buffer.len(), 3, "unrestricted");
        world.rlva_console_input("@shownearby=n");
        assert_eq!(actions::listen_block(&world.rlva, -7823782), None);
        assert_eq!(actions::listen_block(&world.rlva, 0), Some("shownearby"));
        assert_eq!(ended(&listens, &world.rlva, now), [0]);
        hide_restricted(-4, &mut listen, &world, &residents_hidden(&world));
        let from: Vec<_> = listen.buffer.iter().map(|l| l.from).collect();
        assert_eq!(from, [me, object]);
    }

    #[test]
    fn shownames_and_showloc_leave_what_our_attachments_say_masked() {
        let mut world = crate::world::World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        for event in crate::demo::events() {
            world.apply(event);
        }
        let region = world.main_region.expect("demo region");
        world.regions.get_mut(&region).expect("demo region").name = "Quiet Harbour".into();
        world.parcel_name = "Lantern Pier".into();
        let near = world
            .objects
            .avatars()
            .map(|(_, o)| o.full_id)
            .find(|id| *id != world.agent_id)
            .expect("a resident around");
        world.social.avatar_names.on_legacy(near, "Near", "Tester");
        let worn = world.objects.upsert(
            region,
            crate::demo::outfit_attachment(&aurora_net::AttachRequest {
                item_id: Uuid::from_u128(0xa1),
                point: 31,
                add: true,
                owner_id: Uuid::nil(),
                flags: 31,
                group_mask: 0,
                everyone_mask: 0,
                next_owner_mask: 0,
                name: String::new(),
                desc: String::new(),
            }),
        );
        let worn = world.objects.get(worn).expect("worn").full_id;
        assert!(world.rlva_own_attachment_root(worn).is_some());
        let stranger = Uuid::from_u128(0xb2);
        world.rlva.configure(true);

        let now = Instant::now();
        let said = format!("near tester|{near}|Quiet Harbour, Lantern Pier|https://maps.example.invalid/Quiet%20Harbour/1/2/3|ok");
        let hear = || {
            let mut listen = Listen::new(now);
            for from in [near, stranger, world.agent_id, worn] {
                listen.hear(heard(from, 1, 1, said.as_bytes()), Duration::ZERO);
            }
            listen
        };
        let mut heard_free = hear();
        let mut heard_loc = hear();
        let mut heard_both = hear();
        hide_restricted(-4, &mut heard_free, &world, &residents_hidden(&world));
        assert_eq!(heard_free.buffer.len(), 4);
        assert!(heard_free.buffer.iter().all(|l| l.text == said));

        world.rlva_console_input("@showloc=n");
        world.refresh_rlva_privacy();
        assert_eq!(actions::listen_block(&world.rlva, -7823782), None);
        assert_eq!(actions::listen_block(&world.rlva, 0), Some("showloc"));
        for listen in [&mut heard_loc, &mut heard_both] {
            hide_restricted(-4, listen, &world, &residents_hidden(&world));
            assert_eq!(listen.buffer.iter().map(|l| l.from).collect::<Vec<_>>(), [worn]);
            let text = &listen.buffer[0].text;
            assert!(!text.contains("Harbour") && !text.contains("Lantern"), "{text}");
            assert!(text.starts_with(&format!("near tester|{near}|")) && text.ends_with("|ok"), "{text}");
        }
        let masked = heard_loc.buffer[0].text.clone();
        hide_restricted(-4, &mut heard_loc, &world, &residents_hidden(&world));
        assert_eq!(heard_loc.buffer[0].text, masked);

        world.rlva_console_input("@shownames=n");
        world.refresh_rlva_privacy();
        assert_eq!(actions::listen_block(&world.rlva, -7823782), None);
        hide_restricted(-4, &mut heard_both, &world, &residents_hidden(&world));
        let text = &heard_both.buffer[0].text;
        assert!(!text.contains("tester") && text.contains(&near.to_string()), "{text}");
    }

    #[test]
    fn a_rezzed_object_of_the_users_is_heard_but_not_who_sits_on_it() {
        use crate::ui::context::flags::OBJECT_YOU_OWNER;
        let mut world = crate::world::World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        for event in crate::demo::events() {
            world.apply(event);
        }
        world.rlva.configure(true);
        let prims: Vec<_> = world
            .objects
            .iter()
            .filter(|(_, o)| o.pcode == 9 && o.parent_id == 0)
            .map(|(i, _)| i)
            .take(2)
            .collect();
        let [mine, theirs] = prims[..] else { panic!("two rezzed objects") };
        world.objects.get_mut(mine).unwrap().update_flags |= OBJECT_YOU_OWNER;
        world.objects.get_mut(theirs).unwrap().update_flags &= !OBJECT_YOU_OWNER;
        let root = world.objects.get(mine).unwrap();
        let (cell, region, local) = (root.full_id, root.key.region, root.key.local_id);
        let other = world.objects.get(theirs).unwrap().full_id;
        let me = world.agent_id;
        let (sitter, near) = world
            .objects
            .avatars()
            .map(|(i, o)| (i, o.full_id))
            .find(|(i, id)| *id != me && world.objects.get(*i).is_some_and(|o| o.key.region == region))
            .expect("a resident around");
        // sits on the cell
        world.objects.get_mut(sitter).unwrap().parent_id = local;
        assert!(world.objects.parent_of(world.objects.get(sitter).unwrap()).is_some());
        for rule in ["showloc", "shownames"] {
            world.rlva_console_input(&format!("@{rule}=n"));
            world.refresh_rlva_privacy();
            let mut listen = Listen::new(Instant::now());
            for from in [cell, other, near, me, Uuid::from_u128(0xb2)] {
                listen.hear(heard(from, 1, 1, b"ok"), Duration::ZERO);
            }
            hide_restricted(-7823783, &mut listen, &world, &residents_hidden(&world));
            assert_eq!(listen.buffer.iter().map(|l| l.from).collect::<Vec<_>>(), [cell], "{rule}");
            world.rlva_console_input(&format!("@{rule}=y"));
        }
    }

    #[test]
    fn a_restricted_positive_channel_carries_the_users_own_words_alone() {
        let mut world = crate::world::World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        for event in crate::demo::events() {
            world.apply(event);
        }
        world.rlva.configure(true);
        let me = world.agent_id;
        let near = world
            .objects
            .avatars()
            .map(|(_, o)| o.full_id)
            .find(|id| *id != me)
            .expect("a resident around");
        let object = Uuid::from_u128(0xb2);
        let said = format!("Yes, {}", world.region_name());
        let hear = |world: &crate::world::World| {
            let mut listen = Listen::new(Instant::now());
            for from in [near, me, object] {
                listen.hear(heard(from, 1, 1, said.as_bytes()), Duration::ZERO);
            }
            hide_restricted(4621, &mut listen, world, &residents_hidden(world));
            listen.buffer.into_iter().map(|l| (l.from, l.text)).collect::<Vec<_>>()
        };
        assert_eq!(hear(&world).len(), 3, "unrestricted");
        for rule in ["shownearby", "showloc", "shownames"] {
            world.rlva_console_input(&format!("@{rule}=n"));
            world.refresh_rlva_privacy();
            assert_eq!(actions::listen_block(&world.rlva, 4621), None, "{rule}");
            assert_eq!(actions::listen_block(&world.rlva, 0), Some(rule));
            assert_eq!(hear(&world), [(me, said.clone())], "{rule}");
            world.rlva_console_input(&format!("@{rule}=y"));
        }
    }

    #[test]
    fn a_long_listen_is_renewed_and_tells_when_it_was_interrupted() {
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut listen = Listen::new(at(3600));
        listen.ask(start, at(3600));
        assert!(!listen.renews(at(70), true), "not confirmed yet");
        listen.confirmed = true;
        assert!(!listen.renews(at(10), true));
        assert!(!listen.renews(at(70), false), "no bridge to ask");
        assert!(listen.renews(at(70), true));
        let (tx, rx) = oneshot::channel();
        listen.renewal = Some((at(70), rx));
        assert!(!listen.renews(at(71), true), "one at a time");
        tx.send(true).unwrap();
        assert!(!listen.renews(at(72), true));
        assert_eq!(listen.held, at(190));
        assert!(!listen.missed);

        let (tx, rx) = oneshot::channel();
        listen.renewal = Some((at(140), rx));
        tx.send(false).unwrap();
        assert!(!listen.renews(at(141), true));
        assert!(listen.renews(at(147), true), "tried again");
        assert!(!listen.missed);
        listen.renews(at(191), true);
        let report = listen.report(4621, at(191));
        assert_eq!((&report["interrupted"], &report["listening"]), (&json!(true), &json!(false)));
        listen.renews(at(192), true);
        assert_eq!(listen.report(4621, at(192))["interrupted"], true, "for as long as it lasts");
        let (tx, rx) = oneshot::channel();
        listen.renewal = Some((at(192), rx));
        tx.send(true).unwrap();
        listen.renews(at(193), true);
        listen.report(4621, at(193));
        let quiet = listen.report(4621, at(194));
        assert_eq!(quiet, json!({"channel":4621,"listening":true,"replies":[],"expires_in":3406.0}));

        let mut last = Listen::new(at(150));
        last.confirmed = true;
        last.held = at(200);
        assert!(!last.renews(at(145), true), "held past its end");
    }

    #[test]
    fn a_new_bridge_takes_over_the_confirmed_listens_with_their_lines() {
        let now = Instant::now();
        let mut open = Listen::new(now + Duration::from_secs(600));
        open.confirmed = true;
        open.hear(heard(Uuid::from_u128(1), 1, 1, b"Yes"), Duration::ZERO);
        let pending = Listen::new(now + Duration::from_secs(600));
        let mut listens = carried([(4621, open), (7, pending)].into(), now);
        assert_eq!(listens.keys().collect::<Vec<_>>(), [&4621]);
        let listen = listens.get_mut(&4621).unwrap();
        assert!(listen.renews(now, true), "opened again at once");
        let report = listen.report(4621, now);
        assert_eq!(
            (&report["replies"][0]["text"], &report["interrupted"]),
            (&json!("Yes"), &json!(true))
        );
    }

    #[test]
    fn a_listen_past_its_end_keeps_its_lines_and_a_full_one_counts_the_lost() {
        let now = Instant::now();
        let mut listen = Listen::new(now);
        for _ in 0..MAX_LINES + 3 {
            listen.hear(heard(Uuid::from_u128(1), 1, 1, b"a"), Duration::ZERO);
        }
        listen.trim();
        let mut past = HashMap::new();
        retire(&mut past, 4621, listen);
        let report = past.get_mut(&4621).unwrap().report(4621, now);
        assert_eq!(report["replies"].as_array().unwrap().len(), MAX_LINES);
        assert_eq!(
            (&report["dropped"], &report["expired"], &report["listening"]),
            (&json!(3), &json!(true), &json!(false))
        );
        for chan in 1..=MAX_PAST as i32 {
            retire(&mut past, chan, Listen::new(now + Duration::from_secs(1)));
        }
        assert_eq!(past.len(), MAX_PAST);
        assert!(!past.contains_key(&4621), "the oldest goes first");
    }

    #[test]
    fn an_owner_say_is_split_between_characters_and_never_swallowed() {
        assert_eq!(owner_lines("  Hi — you <3 \n").unwrap(), ["Hi — you <3"]);
        for bad in ["", " \n", "a\0", "@detach=n", " \n@detach=n", "<auroraMoveLock>1", "<bridgeURL>x"] {
            assert!(owner_lines(bad).is_err(), "{bad:?}");
        }
        assert!(owner_lines(&"x".repeat(MAX_OWNER_SAY_BYTES)).is_ok());
        assert!(owner_lines(&"x".repeat(MAX_OWNER_SAY_BYTES + 1)).is_err());

        let words = "né ".repeat(900);
        let lines = owner_lines(&words).unwrap();
        assert_eq!(lines.join(" "), words.trim());
        let solid = "é".repeat(1500);
        let lines = owner_lines(&solid).unwrap();
        assert_eq!(lines.concat(), solid);
        assert!(lines.iter().all(|l| l.len() <= MAX_CHAT_BYTES));

        // the only space, and the last boundary, both lead to a command
        let trap = format!("{} @detach=n,{}", "x".repeat(MAX_CHAT_BYTES - 1), "y".repeat(1500));
        let lines = owner_lines(&trap).unwrap();
        assert!(
            lines.len() > 2 && lines.iter().all(|l| !swallowed(l) && l.len() <= MAX_CHAT_BYTES),
            "{lines:?}"
        );
        assert_eq!(lines.concat().replace(' ', ""), trap.replace(' ', ""));
        assert!(owner_lines(&format!("x{}", "@".repeat(1500))).is_err());
    }

    #[test]
    fn an_owner_say_counts_only_the_lines_the_user_got() {
        use aurora_net::ChatMessage;
        let mut world = crate::world::World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        let (me, bridge) = (Uuid::from_u128(1), Uuid::from_u128(2));
        world.agent_id = me;
        world.rlva.configure(true);
        let say = |world: &mut crate::world::World, source_id: Uuid, name: &str, message: &str| {
            world.apply(NetEvent::Chat(ChatMessage {
                from_name: name.into(),
                source_id,
                owner_id: me,
                source_type: ChatSourceType::Object,
                chat_type: ChatType::OwnerSay,
                region: None,
                position: glam::Vec3::ZERO,
                message: message.into(),
            }));
        };
        say(&mut world, bridge, "Iris", "an earlier one");
        let saying = Saying {
            request: Uuid::nil(),
            until: Instant::now(),
            object: bridge,
            lines: 1,
            from: world.chat_clock.first + world.chat.len() as u64,
            since: std::time::SystemTime::now(),
        };
        say(&mut world, Uuid::from_u128(3), "Collar", "another object's");
        say(&mut world, bridge, "Iris", "@detach=n");
        assert_eq!(saying.seen(&world), (0, 0));
        say(&mut world, bridge, "Iris", "Hello");
        assert_eq!(saying.seen(&world), (1, 0));
        let line = world.chat.back().expect("line");
        assert_eq!((line.from.as_str(), line.text.as_str()), ("Iris", "Hello"));
        world.script_debug.owner_say = true;
        say(&mut world, bridge, "Iris", "Hello");
        assert_eq!(saying.seen(&world), (1, 1));

        assert!(!world.own_object_muted(bridge, "Iris"));
        world
            .block(bridge, "Bridge", crate::world::mutes::MuteType::Object)
            .expect("blocked");
        assert!(world.own_object_muted(bridge, "Iris"));
    }

    #[test]
    fn a_heard_line_keeps_utf8_and_protocol_characters() {
        let from = Uuid::from_u128(7);
        let mut listen = Listen::new(Instant::now());
        listen.hear(heard(from, 1, 1, "α|<x>".as_bytes()), Duration::from_secs(2));
        let reply = listen.buffer.pop_front().expect("reply").json();
        assert_eq!(reply, json!({"from_id":from,"from_name":"Relais é","text":"α|<x>","time":2.0}));
        for bad in [
            line(from, 1, 1, b"x").replace("</auroraBridgeChat>", "|extra</auroraBridgeChat>"),
            line(from, 3, 2, b"x"),
            line(from, 0, 1, b"x"),
            line(from, 1, 3, b"x"),
            line(from, 1, 1, b"x").replace("-4|", "4x|"),
            "<auroraBridgeChat>".into(),
        ] {
            assert_eq!(Heard::parse(&bad), None, "{bad}");
        }
    }
    #[test]
    fn halves_of_a_long_line_join_in_either_order_and_per_speaker() {
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let text = "é".as_bytes();
        let mut listen = Listen::new(Instant::now());
        listen.hear(heard(a, 1, 2, &text[..1]), Duration::ZERO);
        listen.hear(heard(b, 2, 2, &text[1..]), Duration::ZERO);
        assert!(listen.buffer.is_empty());
        listen.hear(heard(a, 2, 2, &text[1..]), Duration::ZERO);
        listen.hear(heard(b, 1, 2, &text[..1]), Duration::ZERO);
        let texts: Vec<_> = listen.buffer.iter().map(|r| (r.from, r.text.as_str())).collect();
        assert_eq!(texts, [(a, "é"), (b, "é")]);
        assert!(listen.halves.is_empty());
    }
}
