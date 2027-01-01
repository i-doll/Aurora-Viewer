// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm, Five's custom fork] newview/idmcpserver.cpp, newview/idmcprlvgate.cpp,
//   newview/idmcptoolregistry.h, newview/idsearchmodel.cpp, newview/idmcptools_*.cpp
//     No copyright line, originally LGPL 2.1
//     with changes by Five (Idyll viewer, the MCP tools)
// See NOTICE.md.

//! Session-local MCP. The catalogue is the input contract from Five's
//! Firestorm fork. All calls, including retries, pass through the same
//! viewer-thread gate. No session or simulator credentials cross the API.
use super::{App, Screen};
use aurora_net::{NetCommand, NetEvent};
use serde_json::{Value, json};
use std::{
    sync::{OnceLock, atomic::Ordering},
    time::{Duration, Instant},
};
use uuid::Uuid;
mod actions;
mod assets;
mod bridge;
mod http;
mod objects;
mod social;
pub(super) mod vision;
mod walk;

#[derive(Default)]
pub(super) struct Session {
    server: Option<http::Server>,
    port: Option<u16>,
    retry: Option<Instant>,
    pending: Vec<Pending>,
    social: social::Session,
    objects: objects::State,
    actions: actions::State,
    walk: walk::State,
    bridge: bridge::State,
    pub(super) vision: vision::State,
}
struct Pending {
    req: http::Request,
    state: Value,
    started: bool,
}
impl Session {
    pub(super) fn listening(&self) -> Option<u16> {
        self.server.as_ref().and(self.port)
    }
    pub(super) fn observe(&mut self, event: &NetEvent, sent: Instant) {
        if self.server.is_none() {
            return;
        }
        if let NetEvent::Alert { message } = event
            && let Some(job) = self.objects.rez.as_mut()
        {
            job.observe_alert(message, sent);
        }
        self.objects.observe(event);
        self.bridge.observe(event);
        for pending in &mut self.pending {
            if !pending.started {
                continue;
            }
            match family(&pending.req.name) {
                Family::Assets => assets::observe(event, &mut pending.state),
                Family::Social => social::observe(event, &mut pending.state),
                _ => {}
            }
        }
    }
}

#[derive(Debug)]
struct Error {
    i: i32,
    message: String,
    data: Value,
}
type Reply = Result<Value, Error>;
fn error(i: i32, message: impl Into<String>) -> Error {
    Error {
        i,
        message: message.into(),
        data: Value::Null,
    }
}
fn invalid(s: impl Into<String>) -> Error {
    error(-32602, s)
}
fn missing(s: impl Into<String>) -> Error {
    error(-32002, s)
}
fn denied(s: impl Into<String>) -> Error {
    error(-32004, s)
}
fn busy(s: impl Into<String>) -> Error {
    error(-32006, s)
}
fn string<'a>(a: &'a Value, key: &str) -> Result<&'a str, Error> {
    a[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid(format!("Expected nonempty string: {key}")))
}
fn id(a: &Value, key: &str) -> Result<Uuid, Error> {
    string(a, key)?
        .parse::<Uuid>()
        .ok()
        .filter(|v| !v.is_nil())
        .ok_or_else(|| invalid(format!("Expected UUID: {key}")))
}
fn source(app: &App, id: Uuid) -> Value {
    let w = &app.world;
    let root = w.objects.index_of_uuid(&id).and_then(|i| w.objects.get(w.objects.linkset_root(i)));
    let name = if w.rlva.has("showinv") || w.rlva.has("shownames") || w.rlva.has("showloc") {
        None
    } else {
        w.rlva_attachment_item(id)
            .and_then(|i| w.inventory.items.get(&i))
            .map(|i| i.name.clone())
            .or_else(|| root.and_then(|o| o.display_name()))
    };
    json!({"object_id":id,"root_id":root.map_or(id,|o|o.full_id),"attach_pt":root.filter(|o|o.is_attachment()).map_or(0,|o|o.attachment_point()),"name":name.unwrap_or_else(||id.to_string())})
}
fn blocked(app: &App, rule: &str) -> Error {
    let mut seen = std::collections::HashSet::new();
    let sources: Vec<_> = app
        .world
        .rlva
        .restrictions()
        .into_iter()
        .filter(|(id, cmd)| cmd.split(':').next().unwrap_or_default().trim_end_matches("_sec") == rule && seen.insert(*id))
        .map(|(id, _)| source(app, id))
        .collect();
    Error {
        i: -32011,
        message: format!("blocked by RLV restriction @{rule}"),
        data: json!({"restriction":rule,"sources":sources,"checkedAt":"request"}),
    }
}
fn tools() -> &'static [Value] {
    static TOOLS: OnceLock<Vec<Value>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let mut tools: Vec<Value> = serde_json::from_str(include_str!("mcp/tools.json")).expect("checked MCP schemas");
        tools.retain(|t| !matches!(t["name"].as_str(), Some("viewer.quit" | "headless.getSession")));
        tools
    })
}
fn schema(name: &str) -> Result<&'static Value, Error> {
    tools()
        .iter()
        .find(|t| t["name"] == name)
        .map(|t| &t["inputSchema"])
        .ok_or_else(|| error(-32601, "Unknown tool"))
}
fn valid(s: &Value, v: &Value) -> bool {
    if let Some(options) = s["oneOf"].as_array() {
        return options.iter().filter(|option| valid(option, v)).count() == 1;
    }
    if s["enum"].as_array().is_some_and(|items| !items.contains(v)) {
        return false;
    }
    match s["type"].as_str() {
        Some("object") => v.as_object().is_some_and(|obj| {
            obj.len() as u64 >= s["minProperties"].as_u64().unwrap_or_default()
                && s["required"]
                    .as_array()
                    .is_none_or(|req| req.iter().all(|k| k.as_str().is_some_and(|k| obj.contains_key(k))))
                && obj
                    .iter()
                    .all(|(k, x)| s["properties"].get(k).map_or(s["additionalProperties"] != false, |p| valid(p, x)))
        }),
        Some("array") => v.as_array().is_some_and(|a| {
            let n = a.len() as u64;
            n >= s["minItems"].as_u64().unwrap_or(0)
                && n <= s["maxItems"].as_u64().unwrap_or(4096)
                && a.iter().all(|x| valid(&s["items"], x))
        }),
        Some("string") => v.is_string(),
        Some("boolean") => v.is_boolean(),
        Some("integer" | "number") => v.as_f64().is_some_and(|n| {
            n.is_finite()
                && (s["type"] != "integer" || v.is_i64())
                && n >= s["minimum"].as_f64().unwrap_or(f64::MIN)
                && n <= s["maximum"].as_f64().unwrap_or(f64::MAX)
        }),
        _ => true,
    }
}
enum Family {
    Assets,
    Objects,
    Social,
    Actions,
    Core,
}
fn family(n: &str) -> Family {
    if n == "object.touch" {
        return Family::Actions;
    }
    match n.split('.').next().unwrap_or_default() {
        "profile" | "people" | "avatars" | "search" | "im" | "notifications" | "group" => Family::Social,
        "object" | "objects" | "upload" | "experience" | "money" | "sounds" => Family::Objects,
        "inventory" | "gesture" | "wearable" | "appearance" | "script" | "notecard" => Family::Assets,
        "rlv" | "viewer" | "ping" => Family::Core,
        _ => Family::Actions,
    }
}
fn gate(app: &App, name: &str, a: &Value) -> Result<(), Error> {
    match family(name) {
        Family::Assets => assets::gate(app, name, a),
        Family::Objects => objects::gate(app, name, a),
        Family::Social => social::gate(app, name, a),
        Family::Actions => actions::gate(app, name, a),
        Family::Core => Ok(()),
    }
}
fn core(app: &mut App, n: &str, a: &Value) -> Reply {
    let r = &app.world.rlva;
    match n {
        "ping" => Ok(json!({"pong":true})),
        "viewer.getGrid" => {
            use crate::settings::GridChoice::*;
            let (grid, label) = if app.demo {
                ("other", "Offline demo")
            } else {
                match app.settings.grid {
                    SecondLife => ("agni", "Second Life"),
                    SecondLifeBeta => ("aditi", "Second Life Beta"),
                    Custom => ("other", "Custom"),
                }
            };
            Ok(json!({"grid":grid,"label":label}))
        }
        "viewer.notify" => {
            use crate::world::notifications::{Data, Kind};
            let text = string(a, "text")?;
            let title = a["title"].as_str().unwrap_or_default();
            if text.len() > 8192 || title.len() > 256 {
                return Err(invalid("Notification too long"));
            }
            app.world.notifications.push(
                if a["tip"] == true { Kind::Info } else { Kind::Alert },
                format!("MCP · {}", app.world.rlva_filter_addresses(title)),
                app.world.rlva_filter_addresses(text),
                Data::None,
            );
            Ok(json!({"shown":true}))
        }
        "rlv.getStatus" => Ok(json!({"enabled":r.enabled()})),
        "rlv.getRestrictions" => {
            let filter = a["filter"].as_str().unwrap_or_default();
            let restrictions: Vec<_> = r
                .restrictions()
                .into_iter()
                .filter_map(|(who, cmd)| {
                    let (key, opt) = cmd.split_once(':').unwrap_or((&cmd, ""));
                    let name = key.trim_end_matches("_sec");
                    if !name.contains(filter) {
                        return None;
                    }
                    let opt = if !opt.is_empty() && (r.has("shownames") || r.has("showloc") || r.has("showinv")) {
                        "hidden"
                    } else {
                        opt
                    };
                    let command = if opt.is_empty() { key.to_owned() } else { format!("{key}:{opt}") };
                    Some(json!({"behaviour":name,"strict":key!=name,"param":"n","option":opt,"command":command,"source":source(app,who)}))
                })
                .collect();
            Ok(json!({"enabled":r.enabled(),"restrictions":restrictions}))
        }
        "rlv.canDo" => {
            let tool = string(a, "tool")?;
            schema(tool)?;
            let empty = json!({});
            let args = a.get("arguments").unwrap_or(&empty);
            match gate(app, tool, args) {
                Ok(()) => Ok(json!({"allowed":true,"tool":tool})),
                Err(e) if e.i == -32011 => {
                    Ok(json!({"allowed":false,"tool":tool,"restriction":e.data["restriction"],"sources":e.data["sources"]}))
                }
                Err(e) => Err(e),
            }
        }
        _ => Err(error(-32601, "Unknown tool")),
    }
}
const LOCATION_NOTE: &str = "Your user's location is hidden from them by RLV @showloc. Don't tell them the region, parcel, position or a map link, in your replies or in-world.";

/// The tools whose results tell where the user is.
fn tells_location(name: &str) -> bool {
    matches!(
        name,
        "agent.getLocation"
            | "agent.isAtPlace"
            | "camera.get"
            | "camera.set"
            | "movement.teleport"
            | "movement.walkTo"
            | "object.get"
            | "objects.getNearby"
            | "vision.snapshot"
    )
}
fn note_location(name: &str, hidden: bool, result: &mut Value) {
    if hidden
        && tells_location(name)
        && let Some(fields) = result.as_object_mut()
    {
        fields.insert("note".into(), json!(LOCATION_NOTE));
    }
}
const PLACEMENT_FAILED: i32 = -32005;

// A simulator rejection is a tool execution failure. MCP clients can hide
// JSON-RPC protocol errors from the model, so include readable tool content.
fn placement_failure(e: Error) -> Value {
    let details = json!({"code":e.i, "message":e.message, "data":e.data});
    json!({"isError":true, "content":[{"type":"text","text":details.to_string()}],"structuredContent":details})
}

fn poll(app: &mut App, p: &mut Pending) -> Option<Reply> {
    let name = p.req.name.as_str();
    let a = &p.req.args;
    if !p.started {
        let s = match schema(name) {
            Ok(s) => s,
            Err(e) => return Some(Err(e)),
        };
        if !valid(s, a) {
            return Some(Err(invalid(format!("Invalid arguments for {name}"))));
        }
    }
    if let Err(mut e) = gate(app, name, a) {
        if p.started && e.i == -32011 {
            e.data["checkedAt"] = json!("commit")
        }
        return Some(Err(e));
    }
    p.started = true;
    match family(name) {
        Family::Core => Some(core(app, name, a)),
        Family::Assets => assets::poll(app, name, a, &mut p.state),
        Family::Objects => objects::poll(app, name, a, &mut p.state),
        Family::Social => social::poll(app, name, a, &mut p.state),
        Family::Actions => actions::poll(app, name, a, &mut p.state),
    }
}
impl App {
    pub(super) fn update_mcp(&mut self) {
        let cfg = &self.settings.mcp;
        if !cfg.enabled || self.exit_prompt.leaving() || cfg.port < 1024 || !matches!(self.screen, Screen::World) {
            if self.mcp.port.is_some() {
                actions::release(self);
                walk::release(self);
                self.mcp = Session::default()
            }
            return;
        }
        let port = cfg.port;
        if self.mcp.port != Some(port) {
            actions::release(self);
            walk::release(self);
            self.mcp = Session {
                port: Some(port),
                ..Default::default()
            }
        }
        if self.mcp.server.is_none() {
            if self.mcp.retry.is_some_and(|t| Instant::now() < t) {
                return;
            }
            match http::Server::start(port) {
                Ok(s) => {
                    self.mcp.server = Some(s);
                    self.mcp.retry = None;
                }
                Err(e) => {
                    if self.mcp.retry.is_none() {
                        log::warn!("MCP loopback listener unavailable: {e}");
                        self.world.system_message(aurora_i18n::tr!("mcp-bind-error"));
                    }
                    self.mcp.retry = Some(Instant::now() + Duration::from_secs(5));
                    return;
                }
            }
        }
        social::tick(self);
        bridge::tick(self);
        actions::tick(self);
        walk::tick(self);
        let mut work = std::mem::take(&mut self.mcp.pending);
        if let Some(server) = &self.mcp.server {
            work.extend(
                server
                    .incoming
                    .try_iter()
                    .take(16usize.saturating_sub(work.len()))
                    .map(|req| Pending {
                        req,
                        state: Value::Null,
                        started: false,
                    }),
            );
        }
        for mut p in work {
            if p.req.cancelled.load(Ordering::Acquire) || Instant::now() >= p.req.deadline {
                continue;
            }
            let Some(result) = poll(self, &mut p) else {
                self.mcp.pending.push(p);
                continue;
            };
            let mut msg = json!({"jsonrpc":"2.0","id":p.req.id});
            match result {
                Ok(mut v) => {
                    note_location(&p.req.name, self.world.rlva.has("showloc"), &mut v);
                    let mut content = Vec::new();
                    if p.req.name == "vision.snapshot"
                        && let Some(data) = v.as_object_mut().and_then(|o| o.remove("_image"))
                    {
                        content.push(json!({"type":"image","mimeType":v["mimeType"],"data":data}));
                    }
                    content.push(json!({"type":"text","text":v.to_string()}));
                    let failed = p.req.name == "upload.mesh" && v["failed"].as_u64().is_some_and(|n| n > 0);
                    msg["result"] = json!({"structuredContent":v,"content":content,"isError":failed});
                }
                Err(e) if matches!(p.req.name.as_str(), "object.create" | "object.rez") && matches!(e.i, PLACEMENT_FAILED | -32001) => {
                    msg["result"] = placement_failure(e);
                }
                Err(e) => msg["error"] = json!({"code":e.i,"message":e.message,"data":e.data}),
            }
            let _ = p.req.reply.try_send(msg);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_result_that_tells_the_location_says_it_is_hidden_from_the_user() {
        for tool in tools() {
            let name = tool["name"].as_str().unwrap();
            let described = tool["description"].as_str().unwrap().contains("don't tell them where they are");
            assert_eq!(tells_location(name), described, "{name}");
            for hidden in [false, true] {
                let mut result = json!({"a":1});
                note_location(name, hidden, &mut result);
                assert_eq!(result.get("note").is_some(), hidden && described, "{name}");
            }
        }
    }

    #[test]
    fn catalogue_and_arguments() {
        let names: std::collections::HashSet<_> = tools().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names.len(), 125);
        assert_eq!(names.len(), tools().len());
        let faces = &schema("object.setFaces").unwrap()["properties"]["faces"];
        assert!(valid(faces, &json!("all")));
        assert!(valid(faces, &json!([0, 1])));
        assert!(!valid(faces, &json!([])));
        assert!(!valid(faces, &json!("anything")));
        assert!(!valid(&json!({"type":"object","minProperties":1}), &json!({})));
        assert!(valid(schema("ping").unwrap(), &json!({})));
        assert!(!valid(schema("chat.send").unwrap(), &json!({"message":"a"})));
        assert!(valid(schema("chat.ownerSay").unwrap(), &json!({"text":"a"})));
        assert!(!valid(schema("chat.ownerSay").unwrap(), &json!({"text":"a","channel":0})));
        assert!(!valid(schema("agent.control").unwrap(), &json!({"hold_ms":-1,"controls":["fwd"]})));
        assert!(!valid(schema("money.pay").unwrap(), &json!({"amount":1})));
        assert!(!names.contains("viewer.quit"));
    }
}
