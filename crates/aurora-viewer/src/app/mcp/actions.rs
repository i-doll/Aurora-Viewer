// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm, Five's custom fork] newview/idmcptools_movement.cpp, newview/idmcptools_chat.cpp
//     No copyright line, originally LGPL 2.1
// See NOTICE.md.
use super::*;
use aurora_net::{ChatType, control};
use glam::{DVec3, Vec3};

#[derive(Default)]
pub(super) struct State {
    held: Option<(Instant, Value)>,
    release: Option<(Instant, NetCommand)>,
    started: Option<Instant>,
    entered_ml: bool,
    resend: Option<(Instant, aurora_net::GameControlPacket)>,
    /// The places asked about under @showloc, with the last time of each.
    places: Vec<(Place, Instant)>,
}

/// What `agent.isAtPlace` asks about, its region name in lower case.
#[derive(Clone, Debug, PartialEq)]
struct Place {
    region: String,
    position: [f64; 3],
    radius: f64,
}
const MAX_PLACE_RADIUS: f64 = 64.0;
/// Under @showloc: enough for a few errands, too few to search for the agent
/// with one guess after the other.
const HIDDEN_PLACES: usize = 6;
const HIDDEN_PLACES_FOR: Duration = Duration::from_secs(3600);

impl Place {
    fn parse(a: &Value) -> Result<Self, Error> {
        let number = |v: &Value| v.as_f64().filter(|n| n.is_finite());
        let region = string(a, "region")?.trim().to_lowercase();
        if region.is_empty() {
            return Err(invalid("Expected a region name"));
        }
        let position: Option<Vec<f64>> = a["position"].as_array().and_then(|p| p.iter().map(number).collect());
        let position = position
            .and_then(|p| p.try_into().ok())
            .ok_or_else(|| invalid("Expected a region position [x, y, z]"))?;
        let radius = number(&a["radius"])
            .filter(|r| *r > 0.0 && *r <= MAX_PLACE_RADIUS)
            .ok_or_else(|| invalid("Expected a radius above 0 and up to 64 metres"))?;
        Ok(Self { region, position, radius })
    }
    fn holds(&self, region: &str, position: glam::Vec3) -> bool {
        region.to_lowercase() == self.region
            && position.as_dvec3().distance_squared(glam::DVec3::from_array(self.position)) <= self.radius * self.radius
    }
}

/// Whether a new question about `place` is within the @showloc limit. The
/// refusal is the same whatever the answer would have been.
fn may_ask(places: &mut Vec<(Place, Instant)>, place: &Place, now: Instant) -> bool {
    places.retain(|(_, asked)| now.saturating_duration_since(*asked) < HIDDEN_PLACES_FOR);
    if let Some((_, asked)) = places.iter_mut().find(|(known, _)| known == place) {
        *asked = now;
        return true;
    }
    if places.len() >= HIDDEN_PLACES {
        return false;
    }
    places.push((place.clone(), now));
    true
}

/// A deliberate, narrow exception to @showloc, which still refuses
/// `agent.getLocation`: the answer is yes or no about a place the caller
/// names, and never why.
fn at_place(world: &crate::world::World, places: &mut Vec<(Place, Instant)>, a: &Value, now: Instant) -> Reply {
    let place = Place::parse(a)?;
    if world.rlva.has("showloc") && !may_ask(places, &place, now) {
        return Err(denied(
            "Too many different places in an hour while @showloc is active: ask again about one of the earlier ones, or later",
        ));
    }
    let region = world.region_name();
    if world.teleporting || !world.arrived_once || region.is_empty() {
        return Err(busy("The viewer does not know its position yet: try again in a few seconds"));
    }
    Ok(json!({"at_place":place.holds(&region, world.agent.position)}))
}
impl Session {
    pub(in crate::app) fn apply_movement(&self, i: &mut crate::agent::MoveInput) {
        if let Some((end, a)) = &self.actions.held
            && Instant::now() < *end
            && let Some(controls) = a["controls"].as_array()
        {
            let pressed = |key: &str| controls.iter().any(|c| c == key);
            i.forward |= pressed("fwd");
            i.back |= pressed("back");
            i.strafe_left |= pressed("left");
            i.strafe_right |= pressed("right");
            i.turn_left |= pressed("rot_left");
            i.turn_right |= pressed("rot_right");
            i.up |= pressed("up");
            i.down |= pressed("down");
        }
    }
}
pub(super) fn release(app: &mut App) {
    if let Some((_, cmd)) = app.mcp.actions.release.take() {
        app.send(cmd)
    }
    if let Some((_, a)) = app.mcp.actions.held.take() {
        release_controls(app, &a)
    }
}
fn release_controls(app: &mut App, a: &Value) {
    if let Some(keys) = a["controls"].as_array() {
        if keys.iter().any(|v| v == "ml_lbutton") {
            app.send(NetCommand::OneShotControl(control::ML_LBUTTON_UP))
        } else if keys.iter().any(|v| v == "lbutton") {
            app.send(NetCommand::OneShotControl(control::LBUTTON_UP))
        }
    } else if let Some((_, packet)) = app.mcp.actions.resend.take() {
        send_game(
            app,
            aurora_net::GameControlPacket {
                action_mode: packet.action_mode,
                ..Default::default()
            },
        );
    }
    if std::mem::take(&mut app.mcp.actions.entered_ml)
        && app.camera.mouselook()
        && !app.camera.rlva_mouselook_locked()
        && app.vr_mode.is_none()
    {
        app.toggle_mouselook();
    }
}
pub(super) fn tick(app: &mut App) {
    let now = Instant::now();
    app.mcp.actions.started.get_or_insert(now);
    // Stop a cancelled or newly denied hold even before its nominal deadline.
    let pending = |name: &str| {
        app.mcp
            .pending
            .iter()
            .any(|p| p.req.name == name && !p.req.cancelled.load(Ordering::Acquire) && now < p.req.deadline)
    };
    let release_touch = !pending("object.touch");
    let release_keys = !pending("agent.control") && !pending("agent.gameControl");
    if app.mcp.actions.release.as_ref().is_some_and(|(t, _)| release_touch || now >= *t)
        && let Some((_, cmd)) = app.mcp.actions.release.take()
    {
        app.send(cmd)
    }
    if app.mcp.actions.held.as_ref().is_some_and(|(t, _)| release_keys || now >= *t)
        && let Some((_, a)) = app.mcp.actions.held.take()
    {
        release_controls(app, &a)
    } else if let Some((last, packet)) = &mut app.mcp.actions.resend
        && now.duration_since(*last) >= Duration::from_secs_f64(1. / 30.)
        && app.world.game_control_enabled()
    {
        *last = now;
        let packet = packet.clone();
        send_game(app, packet)
    }
}
fn channel(a: &Value) -> Result<i32, Error> {
    a["channel"]
        .as_i64()
        .and_then(|c| i32::try_from(c).ok())
        .ok_or_else(|| invalid("Invalid channel"))
}
/// The restriction that keeps a listener on `channel` closed. What is said on
/// other channels is not the public chat of @recvchat and @recvemote.
/// @shownearby hides who is around (RlvActions::canShowNearbyAgents,
/// rlvactions.cpp), never what an object says: it closes the channels
/// residents speak on, not the scripts' negative ones, whose lines spoken by
/// an avatar are left out. @shownames and @showloc leave the negative ones
/// open too, for what the user's own attachments say alone, masked like the
/// nearby chat (`bridge::hide_restricted`).
pub(super) fn listen_block(r: &crate::world::rlva::Rlva, channel: i32) -> Option<&'static str> {
    let public: &[&str] = if channel == 0 { &["recvchat", "recvemote"] } else { &[] };
    let spoken: &[&str] = if channel >= 0 {
        &["shownames", "showloc", "shownearby"]
    } else {
        &[]
    };
    spoken.iter().chain(public).copied().find(|rule| r.has(rule))
}
pub(super) fn gate(app: &App, n: &str, a: &Value) -> Result<(), Error> {
    let r = &app.world.rlva;
    let rules: &[&str] = match n {
        "agent.getLocation" => &["showloc"],
        "movement.stand" => &["unsit"],
        "movement.sit" if app.world.agent.is_sitting() => &["sit", "unsit", "standtp"],
        "movement.sit" => &["sit"],
        "movement.walkTo" if a["probe"] == true => &["showloc"],
        "movement.walkTo" if a["fly"] == true && a["pathfind"] != true => &["fly"],
        "movement.teleport" if a.get("landmark_item_id").is_some() => &["tplm"],
        "movement.teleport" => &["tploc"],
        "chat.history" => &["shownames", "shownearby", "showloc", "recvchat", "recvemote"],
        "chat.send" => {
            if let Ok(c) = channel(a) {
                if c == 0 && r.has("sendchat") {
                    return Err(blocked(app, "sendchat"));
                }
                if a["as_avatar"] != true
                    && let Some(msg) = a["message"].as_str()
                {
                    let ty = match a["type"].as_str() {
                        Some("shout") => ChatType::Shout,
                        Some("whisper") => ChatType::Whisper,
                        _ => ChatType::Normal,
                    };
                    if !matches!(r.outgoing_chat(msg,c,ty).as_slice(),[NetCommand::Chat{message,channel,chat_type}] if message==msg&&*channel==c&&*chat_type==ty)
                    {
                        return Err(blocked(app, if c == 0 { "sendchat" } else { "sendchannel" }));
                    }
                }
                if c != 0 && !r.allows_channel(c) {
                    return Err(blocked(app, "sendchannel"));
                }
            }
            &[]
        }
        "chat.listen" | "chat.replies" => {
            return listen_block(r, channel(a).unwrap_or(0)).map_or(Ok(()), |rule| Err(blocked(app, rule)));
        }
        "camera.set" | "camera.get" | "vision.snapshot" => return vision::gate(app, n, a),
        "ao.getStatus" | "ao.selectSet" => &["showinv"],
        "agent.control"
            if r.has("jump")
                && !app.world.agent.flying
                && a["controls"].as_array().is_some_and(|keys| keys.iter().any(|key| key == "up")) =>
        {
            return Err(blocked(app, "jump"));
        }
        "agent.control" if a["mouselook"] == true && !r.can_mouselook() => return Err(blocked(app, "setcam_mouselook")),
        "object.touch" if a["id"].is_string() => {
            let idx = object_index(app, id(a, "id")?, a)?;
            let o = app.world.objects.get(idx).ok_or_else(|| missing("Object"))?;
            if !app.world.rlva_can_touch(o.key.region, o.key.local_id) {
                return Err(touch_error(app));
            }
            &[]
        }
        _ => &[],
    };
    for rule in rules {
        if r.has(rule) {
            return Err(blocked(app, rule));
        }
    }
    Ok(())
}
fn touch_error(app: &App) -> Error {
    blocked(
        app,
        [
            "touchall",
            "touchworld",
            "touchattach",
            "touchattachself",
            "touchattachother",
            "touchhud",
            "fartouch",
            "touchthis",
        ]
        .into_iter()
        .find(|r| app.world.rlva.has(r))
        .unwrap_or("touch"),
    )
}
fn object_index(app: &App, id: Uuid, a: &Value) -> Result<usize, Error> {
    let store = &app.world.objects;
    let idx = store.index_of_uuid(&id).ok_or_else(|| missing("Object not in scene"))?;
    let Some(link) = a["link"].as_u64() else { return Ok(idx) };
    if link == 0 {
        return Err(invalid("Invalid link"));
    }
    let root = store.linkset_root(idx);
    if link == 1 {
        return Ok(root);
    }
    let obj = store.get(root).ok_or_else(|| missing("Root"))?;
    store
        .children_of(&obj.key)
        .get((link - 2) as usize)
        .copied()
        .ok_or_else(|| missing("Link number"))
}
pub(super) fn vector(v: &Value) -> Result<DVec3, Error> {
    let a: [f64; 3] = serde_json::from_value(v.clone()).map_err(|_| invalid("Expected three coordinates"))?;
    let p = DVec3::from_array(a);
    if !p.is_finite() || p.abs().max_element() > 4294967295.0 {
        return Err(invalid("Invalid coordinates"));
    }
    Ok(p)
}
pub(super) fn origin(app: &App) -> Result<DVec3, Error> {
    let (x, y) = app.world.main_origin().ok_or_else(|| missing("Region"))?;
    Ok(DVec3::new(x as f64, y as f64, 0.0))
}
pub(super) fn target(app: &App, a: &Value) -> Result<Vec3, Error> {
    let keys: Vec<_> = ["global_position", "object_id", "avatar_id"]
        .into_iter()
        .filter(|k| a.get(k).is_some())
        .collect();
    if keys.len() != 1 {
        return Err(invalid("Specify exactly one target"));
    }
    let key = keys[0];
    if key == "global_position" {
        return Ok((vector(&a[key])? - origin(app)?).as_vec3());
    }
    let who = id(a, key)?;
    if who == app.world.agent_id {
        return Ok(app.world.agent.position);
    }
    let idx = object_index(app, who, a)?;
    if !app.world.rlva_object_visible(idx) {
        return Err(blocked(app, "camdistmax"));
    }
    if key == "avatar_id" && !app.world.rlva_can_name(who) {
        return Err(blocked(app, "shownames"));
    }
    crate::scene::Scene::object_transform(&app.world, idx, Instant::now(), 0)
        .filter(|(_, _, hud)| !*hud)
        .map(|(p, _, _)| p)
        .ok_or_else(|| missing("Target position"))
}
fn chat(app: &mut App, a: &Value) -> Reply {
    let channel = channel(a)?;
    let text = string(a, "message")?;
    if text.len() > if channel < 0 { 254 } else { 1023 } || text.contains('\0') {
        return Err(invalid("Invalid chat length or NUL"));
    }
    let chat_type = match a["type"].as_str() {
        Some("whisper") => ChatType::Whisper,
        Some("shout") => ChatType::Shout,
        _ => ChatType::Normal,
    };
    if app.world.rlva.outgoing_chat(text, channel, chat_type).is_empty() {
        return Err(blocked(app, "sendchat"));
    }
    app.send(NetCommand::Chat {
        message: text.into(),
        channel,
        chat_type,
    });
    Ok(json!({"sent":true,"as_avatar":true,"volume_applies":channel>=0}))
}
fn history(app: &App, a: &Value) -> Value {
    use crate::world::{ChatKind, Origin};
    let w = &app.world;
    let min = a["since_seq"].as_u64().unwrap_or_default();
    let limit = a["limit"].as_u64().unwrap_or(100).clamp(1, 500) as usize;
    let mut lines = Vec::new();
    for (idx, line) in w.chat.iter().enumerate().rev() {
        let seq = w.chat_clock.first + idx as u64;
        if seq <= min {
            break;
        }
        if line.blocked || !matches!(line.origin, Origin::Live) {
            continue;
        }
        let ty = match line.kind {
            ChatKind::System => "system",
            ChatKind::Local(t) | ChatKind::Object(t) | ChatKind::Own(t) => match t {
                ChatType::Whisper => "whisper",
                ChatType::Shout => "shout",
                ChatType::Region => "region",
                ChatType::OwnerSay => "owner",
                ChatType::Debug => "debug",
                ChatType::Other(9) => "region_say_to",
                ChatType::Normal => "say",
                _ => continue,
            },
            _ => continue,
        };
        if a["types"].as_array().is_some_and(|k| !k.is_empty() && !k.iter().any(|v| v == ty)) {
            continue;
        }
        let source = if line.anonymous() { Uuid::nil() } else { line.source };
        lines.push(json!({"seq":seq,"type":ty,"time":line.time.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs(),"source_name":line.from,"source_id":source,"owner_id":w.chat_object(line).filter(|o|!o.owner_hidden&&!line.anonymous()).map_or(Uuid::nil(),|o|o.owner),"channel_hint":if ty=="debug"{i32::MAX}else{0},"text":w.rlva_filter_text(&line.text)}));
        if lines.len() == limit {
            break;
        }
    }
    lines.reverse();
    json!({"last_seq":lines.last().and_then(|v|v["seq"].as_u64()).unwrap_or(min),"lines":lines})
}
fn location(app: &App) -> Reply {
    let w = &app.world;
    use aurora_net::parcel_flags as pf;
    let parcel=w.parcel.as_ref().map(|p|json!({"name":p.name,"owner_id":if w.rlva.has("shownames"){Uuid::nil()}else{p.owner_id},"area":p.area,"raw_flags":p.flags,"flags":{"damage":p.flags&pf::ALLOW_DAMAGE!=0,"fly":p.flags&pf::ALLOW_FLY!=0,"scripts":p.flags&pf::ALLOW_OTHER_SCRIPTS!=0,"build":p.flags&pf::CREATE_OBJECTS!=0,"terraform":p.flags&pf::ALLOW_TERRAFORM!=0,"push_restricted":p.flags&pf::RESTRICT_PUSHOBJECT!=0,"for_sale":p.flags&pf::FOR_SALE!=0}}));
    Ok(
        json!({"region":{"name":w.region_name()},"position":{"global":w.agent_global().map(|p|p.to_array()),"region":w.agent.position.to_array()},"parcel":parcel}),
    )
}
fn ao(app: &mut App, n: &str, a: &Value) -> Reply {
    let saved = app.settings.ao.accounts.entry(app.world.agent_id).or_default();
    let sets = &app.ao_catalog.sets;
    let current = app.ao_catalog.selected(saved.selected);
    match n {
        "ao.getStatus" => Ok(
            json!({"enabled":saved.enabled,"stands_enabled":saved.enabled&&!app.ao_runtime.paused,"sets":sets.iter().map(|s|&s.name).collect::<Vec<_>>(),"current_set":current.map(|s|&s.name)}),
        ),
        "ao.setEnabled" => {
            saved.enabled = a["enabled"] == true;
            Ok(json!({"enabled":saved.enabled}))
        }
        "ao.selectSet" => {
            let name = string(a, "name")?;
            saved.selected = sets.iter().find(|s| s.name == name).ok_or_else(|| missing("AO set"))?.id;
            Ok(json!({"current_set":name}))
        }
        "ao.cycle" => {
            let forward = a["direction"] != "prev";
            let cycled = current.is_some_and(|s| app.ao_runtime.step(s, crate::ao::State::Standing, forward));
            Ok(json!({"cycled":cycled,"direction":if forward{"next"}else{"prev"}}))
        }
        _ => Err(invalid("Unknown AO operation")),
    }
}
fn send_game(app: &mut App, mut packet: aurora_net::GameControlPacket) {
    packet.packet = app.game_control.engine.next_packet_number();
    app.send(NetCommand::GameControlData(packet));
}
fn game_packet(a: &Value, default: crate::game_control::Mode) -> Result<aurora_net::GameControlPacket, Error> {
    use crate::game_control::Mode;
    fn axes(a: &Value, n: usize) -> Vec<i16> {
        let mut out = vec![0; n];
        for axis in a.as_array().into_iter().flatten() {
            if let Some(v) = out.get_mut(axis["index"].as_u64().unwrap_or_default() as usize) {
                *v = (axis["value"].as_f64().unwrap_or_default() * 32767.0).round() as i16
            }
        }
        out
    }
    fn buttons(a: &Value) -> u32 {
        a.as_array()
            .into_iter()
            .flatten()
            .fold(0, |mask, b| mask | (1 << b.as_u64().unwrap_or_default()))
    }
    let mode = match a["mode"].as_str() {
        Some("mouselook") => Mode::Mouselook,
        Some("flycam") => Mode::Flycam,
        Some("captive") => Mode::Captive,
        Some("cursor") => Mode::Cursor,
        Some("avatar") => Mode::Avatar,
        _ => default,
    };
    if a["mode_axes"].as_array().is_some_and(|v| {
        v.iter()
            .any(|axis| axis["index"].as_u64().is_none_or(|n| n >= mode.semantic_axes() as u64))
    }) {
        return Err(invalid("Invalid axis for this mode"));
    }
    Ok(aurora_net::GameControlPacket {
        action_mode: mode as u8,
        axes: axes(&a["axes"], 6),
        buttons: Some(buttons(&a["buttons"])),
        mode_axes: axes(&a["mode_axes"], mode.semantic_axes()),
        mode_buttons: Some(buttons(&a["mode_buttons"])),
        ..Default::default()
    })
}
fn touch(app: &mut App, a: &Value, hud: bool) -> Reply {
    let mut surface = aurora_net::TouchSurface::default();
    let idx = if hud {
        let x = a["x"].as_f64().unwrap_or(-1.0);
        let y = a["y"].as_f64().unwrap_or(-1.0);
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return Err(invalid("Coordinates must be normalized"));
        }
        if !app.huds_shown() {
            return Ok(json!({"hit":false}));
        }
        let size = app.gfx.as_ref().ok_or_else(|| busy("No window"))?.window.inner_size();
        let Some((idx, p, _)) = app
            .scene
            .hud_click_pick(&app.world, (x as f32 * size.width as f32, y as f32 * size.height as f32))
        else {
            return Ok(json!({"hit":false}));
        };
        if !app.own_attachment(idx) {
            return Err(denied("Not your HUD"));
        }
        surface.position = p;
        idx
    } else {
        let idx = object_index(app, id(a, "id")?, a)?;
        if let Some(face) = a["face"].as_i64() {
            surface.face = i32::try_from(face).map_err(|_| invalid("Face index"))?
        }
        if let Some(st) = a["st"].as_array() {
            let uv = Vec3::new(
                st[0].as_f64().unwrap_or_default() as f32,
                st[1].as_f64().unwrap_or_default() as f32,
                0.0,
            );
            if !uv.is_finite() {
                return Err(invalid("Invalid touch coordinates"));
            }
            surface.st = uv;
            surface.uv = uv;
        }
        if !a["position"].is_null() {
            surface.position = vector(&a["position"])?.as_vec3()
        }
        idx
    };
    let o = app.world.objects.get(idx).ok_or_else(|| missing("Object"))?;
    let handle = o.key.region;
    let local_id = o.key.local_id;
    let object = o.full_id;
    if !app.world.rlva_can_touch(handle, local_id) || !app.world.rlva_can_interact_at(idx, None) {
        return Err(touch_error(app));
    }
    if a["probe"] == true {
        return Ok(json!({"hit":true,"object_id":object,"touched":false}));
    }
    if app.mcp.actions.release.is_some() {
        return Err(busy("A touch is held"));
    }
    let grab = NetCommand::ObjectGrab {
        handle,
        local_id,
        offset: Vec3::ZERO,
        surface,
    };
    if !app.world.rlva_allows_command(&grab, Uuid::nil()) {
        return Err(touch_error(app));
    }
    app.send(grab);
    let up = NetCommand::ObjectRelease { handle, local_id, surface };
    let ms = a["hold_ms"].as_u64().unwrap_or_default();
    if ms == 0 {
        app.send(up)
    } else {
        app.mcp.actions.release = Some((Instant::now() + Duration::from_millis(ms), up))
    }
    Ok(json!({"hit":true,"touched":true,"object_id":object}))
}
fn teleport(app: &mut App, a: &Value) -> Reply {
    if app.world.teleporting {
        return Err(busy("Teleport already in progress"));
    }
    let before = app.world.teleports_finished;
    if ["slurl", "landmark_item_id", "global_position", "avatar_id"]
        .iter()
        .filter(|k| a.get(**k).is_some())
        .count()
        != 1
    {
        return Err(invalid("Specify one destination"));
    }
    let ok = if let Some(url) = a["slurl"].as_str() {
        let l = crate::slurl::parse(url).ok_or_else(|| invalid("Invalid SLURL"))?;
        app.teleport_to_location(l.target(), l.pos)
    } else if a.get("landmark_item_id").is_some() {
        let item = app
            .world
            .inventory
            .items
            .get(&id(a, "landmark_item_id")?)
            .filter(|i| i.asset_type == 3)
            .ok_or_else(|| missing("Landmark"))?;
        app.request_user_teleport(NetCommand::TeleportLandmark(item.asset_id), item.name.clone(), true)
    } else {
        let dest = if a.get("global_position").is_some() {
            vector(&a["global_position"])?
        } else {
            origin(app)? + target(app, a)?.as_dvec3()
        };
        if dest.x < 0.0 || dest.y < 0.0 {
            return Err(invalid("Invalid position"));
        }
        if !app.world.rlva_can_teleport_global(dest) {
            return Err(blocked(app, "tploc"));
        }
        let x = (dest.x as u32) & !255;
        let y = (dest.y as u32) & !255;
        let handle = aurora_net::origin_to_handle(x, y);
        let position = (dest - DVec3::new(x as f64, y as f64, 0.0)).as_vec3();
        app.request_user_teleport(
            NetCommand::TeleportTo {
                handle,
                position,
                look_at: app.camera.forward(),
            },
            aurora_i18n::tr!("common-teleport").into(),
            true,
        )
    };
    Ok(json!({"accepted":ok,"before":before}))
}
fn command(app: &mut App, n: &str, a: &Value) -> Reply {
    match n {
        "agent.getLocation" => location(app),
        "agent.isAtPlace" => at_place(&app.world, &mut app.mcp.actions.places, a, Instant::now()),
        "chat.history" => Ok(history(app, a)),
        "chat.send" => chat(app, a),
        "movement.teleport" => teleport(app, a),
        "movement.sit" | "movement.stand" => {
            if n == "movement.sit" {
                if a["ground"] == true && ["object_id", "offset", "link"].iter().any(|k| a.get(*k).is_some())
                    || a.get("offset").is_some() && a.get("position").is_some()
                {
                    return Err(invalid("Choose a single seat and position"));
                }
                if a["ground"] == true
                    && let Some(pos) = a.get("position")
                {
                    let point = vector(pos)? + origin(app)?;
                    return walk::begin(app, &json!({"global_position":point.to_array(),"stop_distance":0.45}));
                }
            }
            let mut target = Uuid::nil();
            let cmd = if n == "movement.stand" {
                NetCommand::OneShotControl(control::STAND_UP)
            } else if a["ground"] == true {
                NetCommand::OneShotControl(control::SIT_ON_GROUND)
            } else {
                let idx = object_index(app, id(a, "object_id")?, a)?;
                let obj = app.world.objects.get(idx).ok_or_else(|| missing("Seat"))?;
                if obj.is_avatar() || obj.is_attachment() || app.world.objects.worn_on_hud(idx) {
                    return Err(invalid("Expected an in-world seat"));
                }
                target = app
                    .world
                    .objects
                    .get(app.world.objects.linkset_root(idx))
                    .ok_or_else(|| missing("Seat root"))?
                    .full_id;
                let offset = if !a["offset"].is_null() {
                    vector(&a["offset"])?.as_vec3()
                } else if !a["position"].is_null() {
                    let (pos, rot, _) = crate::scene::Scene::object_transform(&app.world, idx, Instant::now(), 0)
                        .ok_or_else(|| missing("Seat position"))?;
                    rot.inverse() * (vector(&a["position"])?.as_vec3() - pos)
                } else {
                    Vec3::ZERO
                };
                NetCommand::RequestSit {
                    handle: obj.key.region,
                    target: obj.full_id,
                    offset,
                }
            };
            if !app.world.rlva_allows_command(&cmd, Uuid::nil()) {
                return Err(blocked(app, if n == "movement.sit" { "sit" } else { "unsit" }));
            }
            let before = app.world.rlva_sit_id();
            app.send(cmd);
            Ok(json!({"target":target,"same":!before.is_nil()&&before==target,"position":app.world.agent.position.to_array()}))
        }
        "movement.turn" => {
            let turn = if let Some(d) = a["degrees"].as_f64() {
                if a.as_object().is_none_or(|o| o.len() != 1) || !d.is_finite() {
                    return Err(invalid("Specify one direction"));
                }
                (d % 360.0).to_radians() as f32
            } else {
                let delta = target(app, a)? - app.world.agent.position;
                delta.y.atan2(delta.x) - app.world.agent.yaw
            };
            app.world.agent.yaw_by(turn);
            Ok(json!({"heading":app.world.agent.yaw.to_degrees(),"turned":true}))
        }
        "movement.walkTo" => walk::begin(app, a),
        "agent.control" | "agent.gameControl" => {
            if app.mcp.actions.held.is_some() {
                return Err(busy("Another control is held"));
            }
            if n == "agent.gameControl" {
                if !app.world.game_control_enabled() {
                    return Err(denied("Region does not support game controls"));
                }
                let packet = game_packet(
                    a,
                    crate::game_control::Mode::of(false, false, app.camera.mouselook(), app.world.agent.is_sitting()),
                )?;
                send_game(app, packet.clone());
                app.mcp.actions.resend = Some((Instant::now(), packet));
            } else {
                if a["mouselook"] == true && !app.camera.mouselook() {
                    if app.vr_mode.is_some() {
                        return Err(denied("Not available in VR"));
                    }
                    app.toggle_mouselook();
                    if !app.camera.mouselook() {
                        return Err(denied("Mouselook is disabled"));
                    }
                    app.mcp.actions.entered_ml = true;
                }
                if let Some(c) = a["controls"].as_array() {
                    if c.iter().any(|v| v == "ml_lbutton") {
                        app.send(NetCommand::OneShotControl(control::ML_LBUTTON_DOWN))
                    } else if c.iter().any(|v| v == "lbutton") {
                        app.send(NetCommand::OneShotControl(control::LBUTTON_DOWN))
                    }
                }
            }
            let ms = a["hold_ms"].as_u64().unwrap_or_default().max(1);
            app.mcp.actions.held = Some((Instant::now() + Duration::from_millis(ms), a.clone()));
            Ok(json!({"held_ms":ms,"controls":a["controls"],"mouselook":app.camera.mouselook()}))
        }
        "object.touch" | "hud.click" => touch(app, a, n == "hud.click"),
        _ => ao(app, n, a),
    }
}
pub(super) fn poll(app: &mut App, n: &str, a: &Value, state: &mut Value) -> Option<Reply> {
    if n.starts_with("camera.") || n == "vision.snapshot" {
        return vision::poll(app, n, a, state);
    }
    if n.starts_with("chat.") && n != "chat.history" && !(n == "chat.send" && a["as_avatar"] == true) {
        if !app.settings.mcp.bridge_chat {
            return Some(Err(denied("Bridge chat is disabled")));
        }
        return bridge::poll(app, n, a, state);
    }
    let elapsed = app.mcp.actions.started?.elapsed().as_millis() as u64;
    if state.is_null() {
        let result = command(app, n, a);
        if result.is_err()
            || a["probe"] == true
            || !matches!(
                n,
                "movement.teleport"
                    | "agent.control"
                    | "agent.gameControl"
                    | "movement.sit"
                    | "movement.stand"
                    | "movement.walkTo"
                    | "object.touch"
            )
        {
            return Some(result);
        }
        *state = json!({"start":elapsed,"result":result.unwrap_or_default()});
    }
    let ms = elapsed.saturating_sub(state["start"].as_u64().unwrap_or_default());
    match n {
        "movement.teleport" => {
            let w = &app.world;
            let arrived = state["result"]["before"].as_u64() != Some(w.teleports_finished);
            let status = if arrived {
                "arrived"
            } else if state["result"]["accepted"] != true || !w.teleporting {
                "failed"
            } else if ms >= 60000 {
                "timeout"
            } else {
                return None;
            };
            let mut out = json!({"status":status});
            if !w.rlva.has("showloc") {
                out["region"] = json!(w.region_name());
                out["global_position"] = json!(w.agent_global().map(|p| p.to_array()));
            }
            Some(Ok(out))
        }
        "movement.sit" | "movement.stand" => {
            if state["result"].get("walk").is_some() {
                if ms >= 30000 {
                    walk::release(app);
                    return Some(Err(busy("Ground sit walk timed out")));
                }
                match walk::poll(app, state)? {
                    Ok(v) if v["arrived"] == true => {
                        if let Err(e) = command(app, n, &json!({"ground":true})) {
                            return Some(Err(e));
                        }
                        *state = json!({"start":elapsed,"result":{"walked":true}});
                        return None;
                    }
                    Ok(_) => return Some(Err(busy("Walk stopped before ground sit"))),
                    Err(e) => return Some(Err(e)),
                }
            }
            let sitting = app.world.agent.is_sitting();
            if n == "movement.stand" {
                if sitting && ms < 5000 {
                    return None;
                }
                return Some(Ok(json!({"sitting":sitting})));
            }
            let ground = a["ground"] == true;
            let seat = app.world.rlva_sit_id();
            let matched = if ground {
                app.world.agent.ground_sit
            } else {
                !seat.is_nil() && state["result"]["target"] == json!(seat)
            };
            let moved = state["result"]["same"] == true
                && vector(&state["result"]["position"]).is_ok_and(|v| v.distance(app.world.agent.position.as_dvec3()) > 0.05);
            if ms < 5000 && (!matched || state["result"]["same"] == true && !moved) {
                return None;
            }
            let report = json!({"sitting":sitting,"on_target":matched,"object_id":a["object_id"],"seat_id":seat,"ground":ground,"walked":state["result"]["walked"]==true,"moved":moved});
            if !matched {
                let mut e = busy("Sit did not land on target");
                e.data = report;
                return Some(Err(e));
            }
            Some(Ok(report))
        }
        "movement.walkTo" => walk::poll(app, state),
        "object.touch" if app.mcp.actions.release.is_some() => None,
        "agent.control" | "agent.gameControl" if app.mcp.actions.held.is_some() => None,
        _ => Some(Ok(state["result"].take())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_control::Mode;

    #[test]
    fn a_place_holds_its_edge_and_any_case_of_its_region() {
        let place = |radius: f64| Place::parse(&json!({"region":" Test Région ","position":[10,20,30],"radius":radius})).unwrap();
        let at = |x, y, z| glam::Vec3::new(x, y, z);
        assert!(place(5.0).holds("TEST RÉGION", at(13.0, 24.0, 30.0)));
        assert!(!place(4.9).holds("Test Région", at(13.0, 24.0, 30.0)));
        assert!(!place(5.0).holds("Test Région", at(10.0, 20.0, 36.0)), "height counts");
        assert!(!place(5.0).holds("Test Région 2", at(10.0, 20.0, 30.0)));
        assert!(place(64.0).holds("Test Région", at(10.0, 20.0, 94.0)));
        for bad in [
            json!({"region":" ","position":[1,2,3],"radius":5}),
            json!({"region":"a","position":[1,2],"radius":5}),
            json!({"region":"a","position":[1,2,"3"],"radius":5}),
            json!({"region":"a","position":[1,2,3],"radius":0}),
            json!({"region":"a","position":[1,2,3],"radius":64.1}),
            json!({"region":"a","position":[1,2,3]}),
        ] {
            assert!(Place::parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn showloc_leaves_only_a_yes_or_no_about_a_few_places() {
        let mut world = crate::world::World::new(std::sync::Arc::new(crate::scene::avatar::AvatarLibrary::load()));
        world.agent_id = Uuid::from_u128(1);
        let mut places = Vec::new();
        let now = Instant::now();
        let ask = |region: &str, x: f32| json!({"region":region,"position":[x,20,30],"radius":5});
        let unknown = at_place(&world, &mut places, &ask("Here", 10.0), now).unwrap_err();
        assert_eq!(unknown.i, -32006, "no region yet");

        let mut info = crate::demo::events()
            .into_iter()
            .find_map(|e| match e {
                aurora_net::NetEvent::RegionHandshake(info) => Some((*info).clone()),
                _ => None,
            })
            .expect("demo handshake");
        info.name = "Here".into();
        let handle = info.handle;
        world.main_region = Some(handle);
        world.apply(aurora_net::NetEvent::RegionHandshake(std::sync::Arc::new(info)));
        assert_eq!(world.region_name(), "Here");
        assert_eq!(
            at_place(&world, &mut places, &ask("Here", 10.0), now).unwrap_err().i,
            -32006,
            "not placed there yet"
        );
        world.apply(aurora_net::NetEvent::AgentMovementComplete {
            handle,
            position: glam::Vec3::new(10.0, 20.0, 30.0),
            look_at: glam::Vec3::X,
        });
        world.rlva.configure(true);
        world.rlva_console_input("@showloc=n");
        assert!(world.rlva.has("showloc"));
        let yes = Some(json!({"at_place":true}));
        let no = Some(json!({"at_place":false}));
        assert_eq!(at_place(&world, &mut places, &ask("here", 10.0), now).ok(), yes);
        let spot = at_place(&world, &mut places, &ask("Here", 90.0), now).ok();
        let region = at_place(&world, &mut places, &ask("Elsewhere", 10.0), now).ok();
        assert_eq!((&spot, &region), (&no, &no), "nothing says which part was wrong");

        world.teleporting = true;
        assert_eq!(at_place(&world, &mut places, &ask("Here", 10.0), now).unwrap_err().i, -32006);
        world.teleporting = false;

        for x in 0..3 {
            assert!(at_place(&world, &mut places, &ask("Here", x as f32), now).is_ok());
        }
        let refusal = |places: &mut Vec<_>, a: &Value| {
            let e = at_place(&world, places, a, now).unwrap_err();
            (e.i, e.message)
        };
        assert_eq!(
            refusal(&mut places, &ask("Here", 11.0)),
            refusal(&mut places, &ask("Elsewhere", 11.0)),
            "a refusal says nothing either"
        );
        let half = now + HIDDEN_PLACES_FOR / 2;
        assert_eq!(
            at_place(&world, &mut places, &ask("Here", 10.0), half).ok(),
            yes,
            "a known place stays open"
        );
        let later = now + HIDDEN_PLACES_FOR;
        assert_eq!(at_place(&world, &mut places, &ask("Here", 11.0), later).ok(), yes);
        assert_eq!(places.len(), 2);

        world.rlva_console_input("@showloc=y");
        for x in 100..120 {
            assert!(
                at_place(&world, &mut places, &ask("Here", x as f32), later).is_ok(),
                "no limit without @showloc"
            );
        }
    }

    #[test]
    fn game_control_respects_mode_axis_limits_and_high_button() {
        let a = json!({"mode_axes":[{"index":6,"value":-1.0}],"buttons":[31]});
        assert!(game_packet(&a, Mode::Avatar).is_err());
        let p = game_packet(&a, Mode::Flycam).unwrap();
        assert_eq!(p.mode_axes[6], -32767);
        assert_eq!(p.buttons, Some(1 << 31));
    }
}
