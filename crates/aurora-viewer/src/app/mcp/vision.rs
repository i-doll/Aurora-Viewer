// Original copyright notices of the code this file ports or follows, from the
// Firestorm sources (indra/):
//   [Firestorm, Five's custom fork] newview/idmcptools_vision.cpp
//     No copyright line in the custom MCP header, originally LGPL 2.1
// See NOTICE.md.

//! MCP views use the viewer's existing offscreen photo path. Agent poses are
//! global and never replace the camera which feeds input and AgentUpdate.
use super::*;
use crate::app::snapshot::PhotoFrame;
use aurora_render::{Renderer, SnapshotSpec};
use crossbeam_channel as mpsc;
use glam::{DVec3, Mat4, Vec3};

#[derive(Default)]
pub(in crate::app) struct State {
    pose: Option<Pose>,
    moved: bool,
    motion: Option<Motion>,
    shot: Option<Shot>,
}

struct Motion {
    id: Uuid,
    position: Vec3,
    started: Instant,
    still: u32,
}

#[derive(Clone, Copy)]
struct Pose {
    eye: DVec3,
    target: DVec3,
    fov: Option<f32>,
}

impl Pose {
    fn describe(self, current: f32) -> Value {
        let d = self.eye - self.target;
        let pitch = (d.z / d.length()).clamp(-1., 1.).asin();
        json!({"set":true,"eye":self.eye.to_array(),"target":self.target.to_array(),
        "distance":d.length(),"yaw_deg":d.y.atan2(d.x).to_degrees(),"pitch_deg":pitch.to_degrees(),
        "fov_deg":self.fov.unwrap_or(current).to_degrees()})
    }
    fn local(self, origin: DVec3) -> Result<(Vec3, Vec3), Error> {
        let eye = (self.eye - origin).as_vec3();
        let target = (self.target - origin).as_vec3();
        if !eye.is_finite() || !target.is_finite() || eye.abs().max(target.abs()).max_element() > 65536. {
            return Err(invalid("Camera is outside the renderable region"));
        }
        if eye.distance(target) < 0.05 {
            return Err(invalid("Camera and target coincide"));
        }
        Ok((eye, target))
    }
}

pub(super) fn gate(app: &App, n: &str, a: &Value) -> Result<(), Error> {
    let r = &app.world.rlva;
    check_view(r, n, a).map_err(|rule| blocked(app, &rule))?;
    if file_refused(r, n, a) {
        return Err(denied(
            "The user's own view is restricted, so your camera's pictures can't be saved to a file: leave out to_file",
        ));
    }
    Ok(())
}

/// Under a restriction of the user's view, the agent's pictures stay in its
/// own replies: a file would be one more way for the user to look.
fn file_refused(r: &crate::world::rlva::Rlva, n: &str, a: &Value) -> bool {
    n == "vision.snapshot" && a["camera"] == "agent" && a["to_file"] == true && r.second_camera_blocked()
}

// Like the viewer's photo tool, @showloc hides location data without
// restricting the view. Camera and scripted visibility rules still apply.
fn check_view(r: &crate::world::rlva::Rlva, n: &str, a: &Value) -> Result<(), String> {
    if n == "camera.clear" {
        return Ok(());
    }
    if r.has("shownames") {
        return Err("shownames".to_owned());
    }
    let snapshot = n == "vision.snapshot";
    // The agent's own camera, unless it moves the viewer's (agent: true).
    let separate = if snapshot { a["camera"] == "agent" } else { a["agent"] != true };
    if separate {
        return r.agent_camera_block().map_or(Ok(()), |rule| Err(rule.to_owned()));
    }
    if snapshot {
        // Captures with a hidden interface must not omit a scripted mask.
        for rule in ["setoverlay", "setsphere", "setcam_textures"] {
            if r.has(rule) {
                return Err(rule.to_owned());
            }
        }
        if a["hide_ui"] == false || a["show_hud"] == true {
            for rule in [
                "showinv",
                "shownametags",
                "recvchat",
                "recvim",
                "shownearby",
                "showworldmap",
                "showminimap",
            ] {
                if r.has(rule) {
                    return Err(rule.to_owned());
                }
            }
        }
    } else if r.second_camera_blocked() {
        let restrictions = r.restrictions();
        let rule = restrictions
            .iter()
            .filter_map(|(_, cmd)| cmd.split(':').next())
            .find(|key| {
                key.starts_with("setcam")
                    || key.starts_with("cam")
                    || matches!(*key, "setoverlay" | "setsphere" | "showself" | "showselfhead")
            })
            .unwrap_or("setcam");
        return Err(rule.trim_end_matches("_sec").to_owned());
    }
    Ok(())
}

const MAX_OFFSET: f32 = 512.;

fn framing(app: &App, a: &Value) -> Result<(Vec3, f32), Error> {
    if let Some(offset) = a.get("offset") {
        if ["object_id", "avatar_id", "global_position"].iter().any(|key| a.get(key).is_some()) {
            return Err(invalid("Specify exactly one target"));
        }
        let offset = actions::vector(offset)?.as_vec3();
        if offset.length() > MAX_OFFSET {
            return Err(invalid("The offset goes up to 512 metres"));
        }
        return Ok((app.world.agent.position + offset, 1.));
    }
    let target = actions::target(app, a)?;
    if a.get("object_id").is_none() {
        return Ok((target, 1.));
    }
    let objects = &app.world.objects;
    let obj = objects
        .index_of_uuid(&id(a, "object_id")?)
        .and_then(|i| objects.get(i))
        .ok_or_else(|| missing("Camera subject"))?;
    if obj.is_avatar() {
        return Ok((target, 1.));
    }
    let extent = Vec3::splat(obj.scale.length() * 0.5);
    let (mut low, mut high) = (target - extent, target + extent);
    let now = Instant::now();
    for &i in objects.children_of(&obj.key) {
        if let Some(child) = objects.get(i)
            && app.world.rlva_object_visible(i)
            && let Some((position, _, false)) = crate::scene::Scene::object_transform(&app.world, i, now, 0)
        {
            let radius = Vec3::splat(child.scale.length() * 0.5);
            low = low.min(position - radius);
            high = high.max(position + radius);
        }
    }
    Ok(((low + high) * 0.5, (low.distance(high) * 0.5).max(0.25)))
}

fn choose(app: &App, a: &Value) -> Result<Pose, Error> {
    let origin = actions::origin(app)?;
    let (centre, radius) = framing(app, a)?;
    let target = origin + centre.as_dvec3();
    let limits = crate::camera::FOV_RANGE;
    let fov = a["fov_deg"]
        .as_f64()
        .map(|v| (v.to_radians() as f32).clamp(*limits.start(), *limits.end()));
    let eye = if let Some(eye) = a.get("eye") {
        actions::vector(eye)?
    } else {
        let side = app.world.agent.position - centre;
        let yaw = if side.length() <= 2. {
            app.world.agent.yaw
        } else {
            side.y.atan2(side.x)
        };
        let yaw = a["yaw_deg"].as_f64().map_or(yaw as f64, f64::to_radians);
        let pitch = a["pitch_deg"].as_f64().unwrap_or(15.).clamp(-89., 89.).to_radians();
        let distance = radius * 1.2 / (fov.unwrap_or(app.camera.fov_y) * 0.5).tan();
        let distance = a["distance"].as_f64().unwrap_or(distance as f64).clamp(0.1, 512.);
        target + distance * DVec3::new(yaw.cos() * pitch.cos(), yaw.sin() * pitch.cos(), pitch.sin())
    };
    Ok(Pose { eye, target, fov })
}

fn camera(app: &mut App, n: &str, a: &Value, state: &mut Value) -> Result<Option<Value>, Error> {
    if n == "camera.clear" {
        let view = &mut app.mcp.vision;
        view.pose = None;
        view.motion = None;
        if std::mem::take(&mut view.moved) && !app.world.rlva.camera_view_held() && !app.camera.first_person_view() {
            app.reset_camera_view()
        }
        return Ok(Some(json!({"set":false})));
    }
    if n == "camera.get" {
        return Ok(Some(
            app.mcp
                .vision
                .pose
                .map_or_else(|| json!({"set":false}), |cam| cam.describe(app.camera.fov_y)),
        ));
    }
    let origin = actions::origin(app)?;
    if state.is_null() {
        let cam = choose(app, a)?;
        let (eye, target) = cam.local(origin)?;
        let moving = a["agent"] == true;
        if moving
            && (app.camera.first_person_view() || app.camera.free().is_some() || app.camera.flycam.is_some() || app.vr_camera.is_some())
        {
            return Err(busy("Viewer camera is in use"));
        }
        app.mcp.vision.pose = Some(cam);
        app.mcp.vision.motion = None;
        if !moving {
            return Ok(Some(cam.describe(app.camera.fov_y)));
        }
        app.camera.set_view(eye, target, &mut app.world.agent, &app.settings.camera);
        let id = Uuid::new_v4();
        app.mcp.vision.moved = true;
        app.mcp.vision.motion = Some(Motion {
            id,
            position: app.camera.position,
            started: Instant::now(),
            still: 0,
        });
        *state = json!({"motion":id,"pose":cam.describe(app.camera.fov_y)});
        return Ok(None);
    }
    let motion = app
        .mcp
        .vision
        .motion
        .as_mut()
        .filter(|m| state["motion"] == json!(m.id))
        .ok_or_else(|| busy("Camera move superseded"))?;
    let at = app.camera.position;
    motion.still = if motion.position.distance(at) < 0.01 { motion.still + 1 } else { 0 };
    motion.position = at;
    if motion.still == 2 {
        app.force_agent_update = true;
    }
    let settled = motion.still >= 3;
    if !settled && motion.started.elapsed() < Duration::from_secs(4) {
        return Ok(None);
    }
    app.mcp.vision.motion = None;
    let mut result = state["pose"].take();
    result["camera_position"] = json!((origin + at.as_dvec3()).to_array());
    result["settled"] = json!(settled);
    result["animating"] = json!(!settled);
    Ok(Some(result))
}

struct Shot {
    key: Uuid,
    args: Value,
    camera: Option<Pose>,
    phase: Phase,
}
enum Phase {
    Waiting,
    Rendering,
    Encoding(mpsc::Receiver<Result<Encoded, Error>>),
    Failed(Error),
}

pub(in crate::app) struct View {
    pub eye: Vec3,
    pub forward: Vec3,
    pub fov: f32,
    pub view: Mat4,
    pub proj: Mat4,
}
fn dimensions(a: &Value, (w, h): (u32, u32)) -> (u32, u32) {
    let width = a["width"].as_i64().unwrap_or(1024).clamp(256, 2048) as u32;
    let height = a["height"]
        .as_i64()
        .filter(|&v| v > 0)
        .unwrap_or(i64::from(width) * i64::from(h) / i64::from(w.max(1)));
    (width, height.clamp(256, 2048) as u32)
}
fn active(app: &App, key: Uuid) -> bool {
    app.mcp.pending.iter().any(|p| {
        p.req.name == "vision.snapshot"
            && p.state["shot"] == json!(key)
            && !p.req.cancelled.load(Ordering::Acquire)
            && Instant::now() < p.req.deadline
    })
}
fn snapshot(app: &mut App, a: &Value, state: &mut Value) -> Result<Option<Value>, Error> {
    if state.is_null() {
        if app.mcp.vision.shot.is_some() {
            return Err(busy("A snapshot is already pending"));
        }
        let camera = if a["camera"] == "agent" {
            Some(app.mcp.vision.pose.ok_or_else(|| invalid("Call camera.set first"))?)
        } else {
            None
        };
        let key = Uuid::new_v4();
        app.mcp.vision.shot = Some(Shot {
            key,
            args: a.clone(),
            camera,
            phase: Phase::Waiting,
        });
        *state = json!({"shot":key});
        return Ok(None);
    }
    let shot = app
        .mcp
        .vision
        .shot
        .as_mut()
        .filter(|s| state["shot"] == json!(s.key))
        .ok_or_else(|| busy("Snapshot superseded"))?;
    let reply = match std::mem::replace(&mut shot.phase, Phase::Waiting) {
        Phase::Encoding(rx) => match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => {
                shot.phase = Phase::Encoding(rx);
                return Ok(None);
            }
            Err(mpsc::TryRecvError::Disconnected) => Err(busy("Encoder unavailable")),
        },
        Phase::Failed(e) => Err(e),
        pending => {
            shot.phase = pending;
            return Ok(None);
        }
    };
    app.mcp.vision.shot = None;
    let Encoded { mut result, bytes } = reply?;
    if a["to_file"] == true {
        use std::io::Write;
        let ext = if a["format"] == "png" { "png" } else { "jpg" };
        let path = std::env::temp_dir().join(format!("aurora-{}.{ext}", Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }

        let mut file = options.open(&path).map_err(|_| busy("Cannot create snapshot"))?;
        file.write_all(&bytes).map_err(|_| busy("Cannot save snapshot"))?;

        result["path"] = json!(path);
    }
    Ok(Some(result))
}

// Check at delivery: a viewer camera move can span several frames.
// Even relative angles and distance can locate a subject given a known eye.
fn camera_reply(mut result: Value, hide_location: bool) -> Value {
    if hide_location && let Some(fields) = result.as_object_mut() {
        fields.retain(|key, _| matches!(key.as_str(), "set" | "fov_deg" | "settled" | "animating"));
    }
    result
}

pub(super) fn poll(app: &mut App, n: &str, a: &Value, state: &mut Value) -> Option<Reply> {
    if n == "vision.snapshot" {
        snapshot(app, a, state)
    } else {
        camera(app, n, a, state).map(|reply| reply.map(|v| camera_reply(v, app.world.rlva.has("showloc"))))
    }
    .transpose()
}

struct Encoded {
    result: Value,
    bytes: Vec<u8>,
}

fn encode(size: (u32, u32), rgba: Vec<u8>, a: &Value) -> Result<Encoded, Error> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ExtendedColorType, ImageEncoder};
    let (width, height) = size;
    let image = image::RgbaImage::from_raw(width, height, rgba).ok_or_else(|| busy("Invalid snapshot readback"))?;
    let png = a["format"] == "png";
    let mut bytes = Vec::new();
    let (format, mime) = if png {
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&image, width, height, ExtendedColorType::Rgba8)
            .map_err(|_| busy("PNG encoding failed"))?;
        ("png", "image/png")
    } else {
        let quality = a["quality"].as_i64().unwrap_or(80).clamp(1, 100) as u8;
        let rgb = image::DynamicImage::ImageRgba8(image).into_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
            .encode(&rgb, width, height, ExtendedColorType::Rgb8)
            .map_err(|_| busy("JPEG encoding failed"))?;
        ("jpeg", "image/jpeg")
    };
    let mut result = json!({"format":format,"width":width,"height":height,"mimeType":mime});
    if a["to_file"] != true {
        result["_image"] = json!(STANDARD.encode(&bytes));
        bytes = Vec::new();
    }
    Ok(Encoded { result, bytes })
}

impl App {
    /// Called after ordinary photo jobs have first refusal. Only this frame
    /// may consume the readback. Never queue a late photo behind another one.
    pub(in crate::app) fn mcp_photo_frame(&mut self, renderer: &mut Renderer, photo: &mut Option<PhotoFrame>) -> Option<View> {
        let shot = self.mcp.vision.shot.as_ref()?;
        if !active(self, shot.key) {
            self.mcp.vision.shot = None;
            return None;
        }
        if !matches!(shot.phase, Phase::Waiting)
            || photo.is_some()
            || self.photo_work_pending(renderer)
            || renderer.capture_request
            || renderer.capture_scene
            || renderer.film_request.is_some()
            || renderer.vr_engaged()
            || self.scene_paused()
            || self.capture_360.busy()
            || self.director_rendering()
            || self.studio_view(1.).is_some()
            || !matches!(self.screen, Screen::World)
            || !self.settings.mcp.enabled
        {
            return None;
        }
        let size = dimensions(&shot.args, renderer.size());
        let (width, height) = size;
        let aspect = width as f32 / height as f32;
        let view = if let Some(camera) = shot.camera {
            let (eye, target) = match actions::origin(self).and_then(|origin| camera.local(origin)) {
                Ok(p) => p,
                Err(e) => {
                    self.mcp.vision.shot.as_mut()?.phase = Phase::Failed(e);
                    return None;
                }
            };
            let forward = (target - eye).normalize();
            let up = if forward.z.abs() > 0.999 { Vec3::X } else { Vec3::Z };
            let fov = camera.fov.unwrap_or(self.camera.fov_y);
            Some(View {
                eye,
                forward,
                fov,
                view: glam::camera::rh::view::look_to_mat4(eye, forward, up),
                proj: glam::camera::rh::proj::directx::perspective_infinite_reverse(fov, aspect, self.camera.near),
            })
        } else {
            None
        };
        let spec = SnapshotSpec {
            width,
            height,
            photo: size,
            cube: None,
            id: 0,
            interface: view.is_none() && shot.args["hide_ui"] == false,
            huds: view.is_none() && shot.args["show_hud"] == true,
        };
        self.mcp.vision.shot.as_mut()?.phase = Phase::Rendering;
        renderer.snapshot_request = Some(spec);
        self.snapshots.capturing = Some(spec);
        *photo = Some(PhotoFrame {
            aspect,
            tile: Mat4::IDENTITY,
            height,
            reduced: 1,
            look: None,
            cube_face: false,
            context: aurora_render::PhotoContext::None,
            scale: crate::snapshot::viewfinder_scale(size, renderer.size(), self.settings.render_scale_percent),
        });
        view
    }

    pub(in crate::app) fn mcp_photo_drawn(&mut self, renderer: &mut Renderer) {
        let Some(shot) = self.mcp.vision.shot.as_ref().filter(|s| matches!(s.phase, Phase::Rendering)) else {
            return;
        };
        let pixels = renderer.snapshot.take().flatten();
        if renderer.snapshot_request.is_some() {
            renderer.drop_snapshot()
        }
        let allowed = gate(self, "vision.snapshot", &shot.args);
        let ready = matches!(self.screen, Screen::World) && self.settings.mcp.enabled && active(self, shot.key) && !renderer.device_lost();
        let args = shot.args.clone();
        let Some(shot) = self.mcp.vision.shot.as_mut() else { return };
        shot.phase = match (allowed, pixels) {
            (Err(e), _) => Phase::Failed(e),
            (Ok(()), Some((w, h, rgba))) if ready && (w, h) == dimensions(&args, renderer.size()) => {
                let (tx, rx) = mpsc::bounded(1);
                rayon::spawn(move || {
                    let _ = tx.send(encode((w, h), rgba, &args));
                });
                Phase::Encoding(rx)
            }
            _ => Phase::Failed(busy("Snapshot unavailable")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn showloc_allows_views_but_hides_camera_positions() {
        use aurora_net::{ChatMessage, ChatSourceType, ChatType};
        let mut r = crate::world::rlva::Rlva::default();
        r.configure(true);
        let mut chat = ChatMessage {
            from_name: "Camera test".into(),
            source_id: Uuid::from_u128(1),
            owner_id: Uuid::from_u128(2),
            source_type: ChatSourceType::Object,
            chat_type: ChatType::OwnerSay,
            region: None,
            position: Vec3::ZERO,
            message: "@showloc=n".into(),
        };
        let mut pose = Pose {
            eye: DVec3::X,
            target: DVec3::ZERO,
            fov: None,
        }
        .describe(1.);
        pose["camera_position"] = json!([1., 2., 3.]);
        pose["settled"] = json!(true);
        assert_eq!(camera_reply(pose.clone(), r.has("showloc")), pose);
        assert!(r.receive(&chat));
        for tool in ["camera.get", "camera.set", "camera.clear", "vision.snapshot"] {
            assert!(check_view(&r, tool, &json!({})).is_ok());
        }
        let agent = json!({"camera":"agent"});
        assert!(check_view(&r, "vision.snapshot", &agent).is_ok());
        assert_eq!(
            camera_reply(pose, r.has("showloc")),
            json!({"set":true,"fov_deg":1_f32.to_degrees(),"settled":true})
        );

        chat.message = "@camdistmax:0=n".into();
        assert!(r.receive(&chat));
        let moving = json!({"agent":true});
        assert_eq!(check_view(&r, "camera.set", &moving), Err("camdistmax".to_owned()));
        assert!(check_view(&r, "camera.set", &json!({})).is_ok());
        assert!(check_view(&r, "vision.snapshot", &json!({})).is_ok());
        chat.message = "@setoverlay=n".into();
        assert!(r.receive(&chat));
        assert_eq!(check_view(&r, "vision.snapshot", &json!({})), Err("setoverlay".to_owned()));
        assert!(check_view(&r, "vision.snapshot", &agent).is_ok());
    }

    #[test]
    fn the_agents_own_camera_ignores_only_how_far_and_how_dim_the_users_view_is() {
        use aurora_net::{ChatMessage, ChatSourceType, ChatType};
        let rules = |text: &str| {
            let mut r = crate::world::rlva::Rlva::default();
            r.configure(true);
            assert!(r.receive(&ChatMessage {
                from_name: "Camera test".into(),
                source_id: Uuid::from_u128(1),
                owner_id: Uuid::from_u128(2),
                source_type: ChatSourceType::Object,
                chat_type: ChatType::OwnerSay,
                region: None,
                position: Vec3::ZERO,
                message: text.into(),
            }));
            r
        };
        let agent = json!({"camera":"agent"});
        let file = json!({"camera":"agent","to_file":true});
        for rule in [
            "@camdistmax:1=n,setcam_fovmin:0.5=n,setcam_fovmax:1.0=n",
            "@camdistmin:1=n",
            "@setcam_origindistmax:2=n",
            "@camzoommax:1=n",
            "@setsphere=n",
            "@setoverlay=n",
        ] {
            let r = rules(rule);
            assert!(r.second_camera_blocked(), "{rule}");
            for (tool, args) in [("camera.set", &json!({})), ("camera.get", &json!({})), ("vision.snapshot", &agent)] {
                assert!(check_view(&r, tool, args).is_ok(), "{rule} {tool}");
            }
            assert!(check_view(&r, "camera.set", &json!({"agent":true})).is_err(), "{rule}");
            assert!(file_refused(&r, "vision.snapshot", &file), "{rule}");
            assert!(!file_refused(&r, "vision.snapshot", &agent), "{rule}");
        }
        for rule in [
            "@setcam=n",
            "@setcam_unlock=n",
            "@camunlock=n",
            "@camtextures=n",
            "@camavdist:5=n",
            "@showself=n",
            "@showselfhead=n",
            "@shownames=n",
        ] {
            let r = rules(rule);
            for (tool, args) in [("camera.set", &json!({})), ("vision.snapshot", &agent)] {
                assert!(check_view(&r, tool, args).is_err(), "{rule} {tool}");
            }
        }
        let free = rules("@tplm=n");
        assert!(!file_refused(&free, "vision.snapshot", &file));
        assert!(!file_refused(
            &rules("@camdistmax:1=n"),
            "vision.snapshot",
            &json!({"to_file":true})
        ));
    }

    #[test]
    fn limits_and_window_aspect() {
        assert_eq!(dimensions(&json!({}), (1920, 1080)), (1024, 576));
        assert_eq!(dimensions(&json!({"width":2049,"height":1}), (10, 10)), (2048, 256));
        assert_eq!(dimensions(&json!({"width":-1,"height":0}), (0, 0)), (256, 256));
    }

    #[test]
    fn snapshots_are_decodable_without_exposing_file_data() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        for format in ["png", "jpeg"] {
            for to_file in [true, false] {
                let picture = encode((2, 2), vec![255; 16], &json!({"format":format,"to_file":to_file})).unwrap();
                let data = if to_file {
                    assert!(picture.result.get("_image").is_none());
                    picture.bytes
                } else {
                    STANDARD.decode(picture.result["_image"].as_str().unwrap()).unwrap()
                };
                assert_eq!(image::load_from_memory(&data).unwrap().width(), 2);
            }
        }
    }

    #[test]
    fn pose_survives_a_region_change() {
        let origin = DVec3::new(512., 256., 0.);
        let pose = Pose {
            eye: origin + DVec3::Y,
            target: origin,
            fov: None,
        };
        assert_eq!(pose.local(origin + DVec3::X).unwrap().0, Vec3::Y - Vec3::X);
        assert_eq!(pose.describe(1.)["yaw_deg"], 90.);
        assert!(Pose { target: pose.eye, ..pose }.local(origin).is_err());
    }
}
