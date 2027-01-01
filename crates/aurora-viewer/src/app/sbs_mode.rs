//! The side-by-side glasses mode for this session: switched by its toolbar
//! button, the World menu and Preferences › VR (all saved), or by
//! `AURORA_SBS=1` for this run only. It and VR View exclude each other:
//! asking for VR View leaves the mode for the session, and asking for the
//! mode while VR View runs stops VR first. While it is on, the app lays out
//! and projects at the size of one eye. Not in the Legacy Viewer.

use super::*;
use aurora_render::VrState;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SbsMode {
    on: bool,
    pending_on: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SbsRequest {
    Apply,
    StopVrFirst,
    None,
}

impl SbsMode {
    pub(crate) fn from_startup(saved: bool, env: bool) -> Self {
        Self {
            on: saved || env,
            pending_on: false,
        }
    }

    pub(crate) fn request(&mut self, on: bool, vr: VrState) -> SbsRequest {
        if !on {
            self.pending_on = false;
            return if std::mem::take(&mut self.on) {
                SbsRequest::Apply
            } else {
                SbsRequest::None
            };
        }
        if self.on {
            return SbsRequest::None;
        }
        if vr.engaged() {
            self.pending_on = true;
            return SbsRequest::StopVrFirst;
        }
        self.on = true;
        self.pending_on = false;
        SbsRequest::Apply
    }

    pub(crate) fn tick(&mut self, vr: VrState) {
        if self.pending_on && !vr.engaged() {
            self.pending_on = false;
            self.on = true;
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.on
    }

    /// The renderer could not start the mode: it leaves for this session,
    /// the saved switch untouched. True when it was on.
    pub(crate) fn failed(&mut self) -> bool {
        self.pending_on = false;
        std::mem::take(&mut self.on)
    }

    /// On, or waiting for VR View to stop.
    pub(crate) fn wanted(&self) -> bool {
        self.on || self.pending_on
    }
}

/// The render settings of the live view (`snapshot::light::render_settings`),
/// side by side while the session's mode is on.
pub(crate) fn render_settings(
    settings: &crate::settings::Settings,
    light: &crate::snapshot::light::PhotoLight,
    photo_open: bool,
    order_open: bool,
    mode: SbsMode,
) -> aurora_render::RenderSettings {
    let mut out = crate::snapshot::light::render_settings(settings, light, photo_open, order_open);
    out.sbs = mode.active().then(|| settings.camera.sbs.params());
    out
}

/// `AURORA_SBS=1`, read once.
pub(crate) fn env_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("AURORA_SBS").is_ok_and(|v| v == "1"))
}

/// The size the app lays out and projects at: one eye's in the mode, the
/// whole window otherwise (and when the window has no room for two eyes).
pub(crate) fn eye_size(window: [u32; 2], sbs: bool) -> [u32; 2] {
    match sbs.then(|| aurora_render::sbs::eye_layout(window)).flatten() {
        Some(layout) => layout.eye,
        None => window,
    }
}

/// egui's screen and window rectangles narrowed to one eye.
pub(crate) fn narrow_input(raw: &mut egui::RawInput, window: [u32; 2]) {
    let eye = eye_size(window, true);
    if eye == window {
        return;
    }
    let scale = eye[0] as f32 / window[0] as f32;
    let narrow = |rect: &mut egui::Rect| rect.max.x = rect.min.x + rect.width() * scale;
    if let Some(rect) = &mut raw.screen_rect {
        narrow(rect);
    }
    let id = raw.viewport_id;
    if let Some(rect) = raw.viewports.get_mut(&id).and_then(|v| v.inner_rect.as_mut()) {
        narrow(rect);
    }
}

/// The view and projection the pointer works through, and the eye they
/// look from: the left eye's in the mode, whose picture the cursor is mapped
/// onto (`aurora_render::sbs::remap_cursor_x`), the camera's otherwise.
pub(crate) fn pointer_camera(eye: Vec3, view: Mat4, proj: Mat4, sbs: Option<aurora_render::sbs::SbsParams>) -> (Vec3, Mat4, Mat4) {
    match sbs {
        Some(params) => {
            let [left, _] = aurora_render::sbs::eye_views(view, proj, params);
            (left.position, left.view, left.projection)
        }
        None => (eye, view, proj),
    }
}

/// The build tools' camera, through the eye the pointer works in
/// (`pointer_camera`), and in the mode the centre camera their world guides
/// are projected with: marked as world lines, each eye moves them to its own
/// view, so the left eye shows them on its handles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_cams(
    eye: Vec3,
    target: Vec3,
    view: Mat4,
    proj: Mat4,
    fov_y: f32,
    viewport: [f32; 2],
    ppp: f32,
    sbs: Option<aurora_render::sbs::SbsParams>,
) -> (crate::build::geom::Cam, Option<crate::build::geom::Cam>) {
    let (pointer_eye, pointer_view, pointer_proj) = pointer_camera(eye, view, proj, sbs);
    let cam = crate::build::geom::Cam::for_world(pointer_eye, target, pointer_view, pointer_proj, fov_y, viewport, ppp);
    let guides = sbs.map(|_| crate::build::geom::Cam::for_world(eye, target, view, proj, fov_y, viewport, ppp));
    (cam, guides)
}

/// How far the left eye moves what the interface laid out for the centre
/// camera at a distance: the shift `aurora_render::label_depth` gives a
/// name tag in that eye's picture.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LeftEyeShift {
    centre_view_proj: Mat4,
    params: aurora_render::sbs::SbsParams,
    focal_px: f32,
    near: f32,
}

impl LeftEyeShift {
    /// For a frame of the centre camera `view` and `proj`, drawn `eye_width`
    /// pixels wide per eye.
    pub(crate) fn new(view: Mat4, proj: Mat4, near: f32, params: aurora_render::sbs::SbsParams, eye_width: u32) -> Self {
        Self {
            centre_view_proj: proj * view,
            params,
            focal_px: aurora_render::sbs::focal_px(proj, eye_width as f32),
            near,
        }
    }
}

/// Where the left eye draws an interface `rect` (in points) marked at the
/// world point `at`: moved by that eye's shift at its distance. Unchanged
/// outside the mode, and for a mark behind the camera.
pub(crate) fn left_eye_rect(rect: egui::Rect, at: Vec3, shift: Option<&LeftEyeShift>, pixels_per_point: f32) -> egui::Rect {
    let Some(s) = shift else {
        return rect;
    };
    let distance = (s.centre_view_proj * at.extend(1.0)).w;
    if distance <= 1e-6 {
        return rect;
    }
    let px = aurora_render::sbs::eye_shift_px(0, distance, s.near, s.params, s.focal_px);
    rect.translate(egui::vec2(px / pixels_per_point.max(0.1), 0.0))
}

/// The half of the window the cursor is mapped through: the one it is in,
/// and while a mouse button is held the one the press began in, so that a
/// drag goes on past the middle.
#[derive(Default)]
pub(crate) struct CursorSeam {
    /// The cursor's last x in the window.
    x: f64,
    held: Vec<winit::event::MouseButton>,
    /// The right half while a press began there.
    right: Option<bool>,
}

impl CursorSeam {
    /// The window x `x` in the left eye's picture.
    pub(crate) fn moved(&mut self, x: f64, layout: aurora_render::sbs::EyeLayout) -> f64 {
        self.x = x;
        match self.right {
            Some(right) => aurora_render::sbs::remap_cursor_x_through(x, layout, right),
            None => aurora_render::sbs::remap_cursor_x(x, layout),
        }
    }

    pub(crate) fn button(&mut self, button: winit::event::MouseButton, pressed: bool, layout: aurora_render::sbs::EyeLayout) {
        if pressed {
            if self.held.is_empty() {
                self.right = Some(self.x >= f64::from(layout.right_x));
            }
            if !self.held.contains(&button) {
                self.held.push(button);
            }
        } else {
            self.held.retain(|b| *b != button);
            if self.held.is_empty() {
                self.right = None;
            }
        }
    }

    /// The buttons let go without their release reaching the window (it lost
    /// the focus).
    pub(crate) fn let_go(&mut self) {
        self.held.clear();
        self.right = None;
    }
}

/// The cursor's picture as the eyes draw it, converted once per picture.
#[derive(Default)]
pub(crate) struct PointerPicture {
    /// The picture's pixels (held, so that their address names no other),
    /// its image and its number.
    last: Option<(std::sync::Arc<[u8]>, std::sync::Arc<egui::ColorImage>, u64)>,
}

impl PointerPicture {
    pub(crate) fn image(&mut self, cursor: &egui::CustomCursorImage) -> (std::sync::Arc<egui::ColorImage>, u64) {
        if let Some((rgba, image, id)) = &self.last
            && std::sync::Arc::ptr_eq(rgba, &cursor.rgba)
        {
            return (image.clone(), *id);
        }
        let size = [usize::from(cursor.size[0]), usize::from(cursor.size[1])];
        let image = if cursor.rgba.len() == size[0] * size[1] * 4 {
            egui::ColorImage::from_rgba_unmultiplied(size, &cursor.rgba)
        } else {
            egui::ColorImage::default()
        };
        let image = std::sync::Arc::new(image);
        let id = self.last.as_ref().map_or(1, |(_, _, id)| id + 1);
        self.last = Some((cursor.rgba.clone(), image.clone(), id));
        (image, id)
    }
}

impl App {
    /// The side-by-side parameters while the mode is on.
    pub(super) fn sbs_params(&self) -> Option<aurora_render::sbs::SbsParams> {
        self.sbs.active().then(|| self.settings.camera.sbs.params())
    }

    /// The part of the window the app lays out, projects and points in, in
    /// physical pixels: the left eye's picture in the mode, the whole window
    /// otherwise.
    pub(super) fn view_area(&self) -> Option<[u32; 2]> {
        let size = self.gfx.as_ref()?.window.inner_size();
        Some(eye_size([size.width, size.height], self.sbs.active()))
    }

    /// The build tools' cameras for this view (`build_cams`).
    pub(super) fn set_build_cams(&mut self, eye: Vec3, target: Vec3, view: Mat4, proj: Mat4, fov_y: f32, viewport: [f32; 2]) {
        let ppp = self.egui_ctx.pixels_per_point();
        let (cam, guides) = build_cams(eye, target, view, proj, fov_y, viewport, ppp, self.sbs_params());
        self.build.cam = cam;
        self.build.guide_cam = guides;
    }

    /// A cursor move in the right eye's half of the window, mapped onto the
    /// left eye's picture: the pointer works the same in either half, and a
    /// drag stays in the half it began in (`CursorSeam`).
    pub(super) fn sbs_cursor_event(&mut self, event: WindowEvent, from_outside: bool) -> WindowEvent {
        let layout = match &self.gfx {
            Some(g) if self.sbs.active() => {
                let size = g.window.inner_size();
                aurora_render::sbs::eye_layout([size.width, size.height])
            }
            _ => None,
        };
        let Some(layout) = layout else {
            self.sbs_seam.let_go();
            return event;
        };
        if from_outside {
            return event;
        }
        match event {
            WindowEvent::CursorMoved { device_id, mut position } => {
                position.x = self.sbs_seam.moved(position.x, layout);
                WindowEvent::CursorMoved { device_id, position }
            }
            WindowEvent::MouseInput { button, state, .. } => {
                self.sbs_seam.button(button, state.is_pressed(), layout);
                event
            }
            WindowEvent::Focused(false) => {
                self.sbs_seam.let_go();
                event
            }
            event => event,
        }
    }

    /// The pointer the eyes draw this frame, in place of the system cursor
    /// they cannot show in both: the frame's cursor picture, or the arrow for
    /// a system cursor. None while it is hidden (typing, the camera's hold,
    /// the Director, the flycam), away from the window, or the window is not
    /// in front.
    pub(super) fn sbs_pointer(&mut self, ctx: &egui::Context, output: &egui::PlatformOutput) -> Option<aurora_render::sbs::SbsPointer> {
        let hidden = output.cursor_icon == egui::CursorIcon::None || self.director_pointer_hidden() || self.game_control_cursor_hidden();
        if hidden || !self.focused || !ctx.input(|i| i.pointer.has_pointer()) {
            return None;
        }
        let cursor = output.cursor_image.clone().or_else(|| self.cursors.drawn_pointer())?;
        let (image, image_id) = self.sbs_picture.image(&cursor);
        Some(aurora_render::sbs::SbsPointer {
            pos: [self.cursor_pos.0, self.cursor_pos.1],
            over_ui: self.interface_under_cursor(),
            image,
            hotspot: [f32::from(cursor.hotspot[0]), f32::from(cursor.hotspot[1])],
            image_id,
        })
    }

    /// The session's mode follows the saved setting when it changes
    /// (Preferences, the toolbar, the menu) and VR View's state.
    pub(super) fn sbs_frame(&mut self, renderer: &mut Renderer) {
        let saved = self.settings.camera.sbs.enabled;
        let changed = saved != std::mem::replace(&mut self.sbs_saved, saved);
        let request = self.sbs_toggle.take().or(changed.then_some(saved));
        let vr = renderer.vr_state();
        let was = self.sbs.active();
        if let Some(on) = request
            && self.sbs.request(on, vr) == SbsRequest::StopVrFirst
        {
            renderer.set_vr_enabled(false);
        }
        self.sbs.tick(vr);
        // (taken every frame: a failure reported after the mode left is no news)
        if renderer.take_sbs_failed() && self.sbs.failed() {
            log::warn!("side by side: the eye renderers could not be made, the mode leaves for this session");
            self.world.notifications.push(
                crate::world::notifications::Kind::Alert,
                aurora_i18n::tr!("sbs-failed"),
                String::new(),
                crate::world::notifications::Data::None,
            );
        }
        if self.sbs.active() != was {
            renderer.apply_settings(self.photo_render_settings());
        }
    }

    /// The toolbar button and the World menu row: saved, as Preferences'
    /// switch.
    pub(super) fn toggle_sbs(&mut self) {
        let on = !self.sbs.wanted();
        self.settings.camera.sbs.enabled = on;
        self.settings.save();
        self.sbs_toggle = Some(on);
    }

    /// VR View is about to start: the mode leaves for this session.
    pub(super) fn sbs_leave_for_vr(&mut self, renderer: &mut Renderer) {
        if self.sbs.request(false, renderer.vr_state()) == SbsRequest::Apply {
            renderer.apply_settings(self.photo_render_settings());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eye_size_halves_only_in_sbs() {
        assert_eq!(eye_size([3840, 1080], false), [3840, 1080]);
        assert_eq!(eye_size([3840, 1080], true), [1920, 1080]);
        assert_eq!(eye_size([3841, 1080], true), [1920, 1080]);
        // minimised: no room for two eyes
        assert_eq!(eye_size([0, 0], true), [0, 0]);
    }

    #[test]
    fn sbs_and_vr_are_exclusive() {
        // VR View asked while the mode is on: the mode leaves
        let mut mode = SbsMode::from_startup(true, false);
        assert_eq!(mode.request(false, VrState::Off), SbsRequest::Apply);
        assert!(!mode.active());
        assert_eq!(mode.request(false, VrState::Off), SbsRequest::None);
        // the mode asked while VR View runs: VR stops first
        assert_eq!(mode.request(true, VrState::Active), SbsRequest::StopVrFirst);
        assert!(!mode.active() && mode.wanted());
        // switched off again before VR has stopped: it stays off
        assert_eq!(mode.request(false, VrState::Stopping), SbsRequest::None);
        mode.tick(VrState::Off);
        assert!(!mode.active() && !mode.wanted());
        // without VR, at once
        assert_eq!(mode.request(true, VrState::Off), SbsRequest::Apply);
        assert!(mode.active());
        assert_eq!(mode.request(true, VrState::Off), SbsRequest::None);
    }

    #[test]
    fn sbs_waits_for_vr_to_stop() {
        let window = [3840, 1080];
        for vr in [VrState::Active, VrState::Stopping] {
            let mut mode = SbsMode::default();
            assert_eq!(mode.request(true, vr), SbsRequest::StopVrFirst);
            assert_eq!(eye_size(window, mode.active()), window);
            mode.tick(VrState::Stopping);
            assert_eq!(eye_size(window, mode.active()), window);
            mode.tick(VrState::Off);
            assert!(mode.active());
            assert_eq!(eye_size(window, mode.active()), [1920, 1080]);
        }
    }

    #[test]
    fn a_name_tag_is_found_where_the_left_eye_draws_it() {
        let proj = glam::camera::rh::proj::directx::perspective_infinite_reverse(1.0, 1920.0 / 1080.0, 0.1);
        let view = glam::camera::rh::view::look_at_mat4(Vec3::ZERO, Vec3::X, Vec3::Z);
        let params = aurora_render::sbs::SbsParams {
            separation_m: 0.064,
            convergence_m: 3.0,
        };
        let shift = LeftEyeShift::new(view, proj, 0.1, params, 1920);
        let ppp = 1.5;
        let near_tag = egui::Rect::from_center_size(egui::pos2(640.0, 360.0), egui::vec2(10.0, 8.0));
        let at = Vec3::new(1.0, 0.0, 0.0);
        let drawn = left_eye_rect(near_tag, at, Some(&shift), ppp);
        let moved = drawn.center().x - near_tag.center().x;
        let expected = aurora_render::sbs::eye_shift_px(0, 1.0, 0.1, params, aurora_render::sbs::focal_px(proj, 1920.0)) / ppp;
        assert!((moved - expected).abs() < 1e-3);
        // nearer than the screen distance: the left eye draws it to the right,
        // by more than half its width
        assert!(moved > near_tag.width() / 2.0);
        assert!(drawn.contains(drawn.center()));
        assert!(!drawn.contains(near_tag.center()));
        // at the screen distance it stays; outside the mode it never moves
        let at_screen = left_eye_rect(near_tag, Vec3::new(3.0, 0.0, 0.0), Some(&shift), ppp);
        assert!((at_screen.center().x - near_tag.center().x).abs() < 1e-3);
        assert_eq!(left_eye_rect(near_tag, at, None, ppp), near_tag);
        // behind the camera: left alone
        assert_eq!(left_eye_rect(near_tag, Vec3::new(-1.0, 0.0, 0.0), Some(&shift), ppp), near_tag);
    }

    #[test]
    fn a_failed_start_leaves_for_the_session_only() {
        let mut mode = SbsMode::from_startup(true, false);
        assert!(mode.failed());
        assert!(!mode.active() && !mode.wanted());
        assert_eq!(eye_size([3840, 1080], mode.active()), [3840, 1080]);
        // nothing to leave a second time
        assert!(!mode.failed());
        // the switches show it off, so pressing one asks for it again
        // (`toggle_sbs`), the saved switch still on: it tries again
        assert!(!mode.wanted());
        assert_eq!(mode.request(true, VrState::Off), SbsRequest::Apply);
        assert!(mode.active());
        // waiting for VR View to stop: given up as well
        let mut waiting = SbsMode::default();
        assert_eq!(waiting.request(true, VrState::Active), SbsRequest::StopVrFirst);
        assert!(!waiting.failed());
        assert!(!waiting.wanted());
    }

    #[test]
    fn startup_env_does_not_persist() {
        let settings = crate::settings::Settings::default();
        let mode = SbsMode::from_startup(settings.camera.sbs.enabled, true);
        assert!(mode.active());
        assert!(!settings.camera.sbs.enabled);
        // the next start without the variable follows the saved setting
        assert!(!SbsMode::from_startup(settings.camera.sbs.enabled, false).active());
        assert!(SbsMode::from_startup(true, false).active());
    }

    #[test]
    fn pointer_camera_is_the_left_eye_only_in_the_mode() {
        let proj = glam::camera::rh::proj::directx::perspective_infinite_reverse(1.0, 16.0 / 9.0, 0.1);
        let view = glam::camera::rh::view::look_at_mat4(Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 2.0, 3.0), Vec3::Z);
        let eye = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(pointer_camera(eye, view, proj, None), (eye, view, proj));
        let params = aurora_render::sbs::SbsParams {
            separation_m: 0.064,
            convergence_m: 3.0,
        };
        let (left, left_view, _) = pointer_camera(eye, view, proj, Some(params));
        assert!((left.distance(eye) - 0.032).abs() < 1e-4);
        assert!(left_view.inverse().w_axis.truncate().distance(left) < 1e-4);
    }

    /// A build guide is projected once and moved by each eye's shift, as a
    /// world label: in the left eye it lands where the handles, drawn
    /// through the left eye's camera, are.
    #[test]
    fn build_guides_line_up_with_their_handles_in_the_left_eye() {
        let (size, ppp) = ([1920.0, 1080.0], 1.25);
        let proj = glam::camera::rh::proj::directx::perspective_infinite_reverse(1.0, size[0] / size[1], 0.1);
        let eye = Vec3::new(10.0, 20.0, 30.0);
        let target = Vec3::new(13.0, 20.0, 30.0);
        let view = glam::camera::rh::view::look_at_mat4(eye, target, Vec3::Z);
        let (cam, guides) = build_cams(eye, target, view, proj, 1.0, size, ppp, None);
        assert!(guides.is_none(), "one camera outside the mode");
        assert_eq!(
            cam.view_proj,
            crate::build::geom::Cam::for_world(eye, target, view, proj, 1.0, size, ppp).view_proj
        );
        let params = aurora_render::sbs::SbsParams {
            separation_m: 0.064,
            convergence_m: 3.0,
        };
        let (handles, guides) = build_cams(eye, target, view, proj, 1.0, size, ppp, Some(params));
        let guides = guides.expect("the centre camera in the mode");
        let focal = aurora_render::sbs::focal_px(proj, size[0]);
        for point in [Vec3::new(11.0, 20.3, 30.1), Vec3::new(40.0, 18.0, 29.0)] {
            let distance = (view.transform_point3(point)).z.abs();
            let shift = aurora_render::sbs::eye_shift_px(0, distance, 0.1, params, focal) / ppp;
            let guide = guides.project(point).expect("in front");
            let handle = handles.project(point).expect("in front");
            assert!(
                (guide.x + shift - handle.x).abs() < 0.05,
                "{point}: {} vs {}",
                guide.x + shift,
                handle.x
            );
            assert!((guide.y - handle.y).abs() < 0.05);
            // projected with the left eye's camera, it would count twice
            assert!(shift.abs() > 1.0, "{point}: a shift of {shift}");
        }
    }

    #[test]
    fn a_drag_stays_in_the_half_it_began_in() {
        use winit::event::MouseButton;
        let layout = aurora_render::sbs::eye_layout([3840, 1080]).expect("two eyes");
        let mut seam = CursorSeam::default();
        // free: the right half maps onto the left
        assert_eq!(seam.moved(1900.0, layout), 1900.0);
        assert_eq!(seam.moved(1940.0, layout), 20.0);
        // pressed in the left half, dragged past the middle: no jump
        seam.moved(1900.0, layout);
        seam.button(MouseButton::Left, true, layout);
        assert_eq!(seam.moved(1940.0, layout), 1940.0);
        // a second button pressed and let go meanwhile changes nothing
        seam.button(MouseButton::Right, true, layout);
        seam.button(MouseButton::Right, false, layout);
        assert_eq!(seam.moved(1960.0, layout), 1960.0);
        // let go: back to the half it is in
        seam.button(MouseButton::Left, false, layout);
        assert_eq!(seam.moved(1960.0, layout), 40.0);
        // pressed in the right half, dragged into the left one
        seam.button(MouseButton::Left, true, layout);
        assert_eq!(seam.moved(1900.0, layout), -20.0);
        // the window lost the focus with the button down
        seam.let_go();
        assert_eq!(seam.moved(1900.0, layout), 1900.0);
    }

    #[test]
    fn pointer_picture_converts_once_per_picture() {
        let cursor = |rgba: Vec<u8>| egui::CustomCursorImage {
            rgba: rgba.into(),
            size: [1, 1],
            hotspot: [0, 0],
        };
        let mut picture = PointerPicture::default();
        let arrow = cursor(vec![255, 0, 0, 255]);
        let (image, first) = picture.image(&arrow);
        assert_eq!(image.size, [1, 1]);
        assert_eq!(picture.image(&arrow).1, first);
        let hand = cursor(vec![0, 255, 0, 255]);
        assert_ne!(picture.image(&hand).1, first);
        // a picture whose pixels do not fill its size draws nothing
        let broken = egui::CustomCursorImage {
            size: [2, 2],
            ..cursor(vec![0; 4])
        };
        assert_eq!(picture.image(&broken).0.pixels.len(), 0);
    }

    #[test]
    fn narrow_input_halves_the_screen_in_points() {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 540.0))),
            ..Default::default()
        };
        let id = raw.viewport_id;
        raw.viewports.entry(id).or_default().inner_rect =
            Some(egui::Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(1920.0, 540.0)));
        narrow_input(&mut raw, [3840, 1080]);
        assert_eq!(raw.screen_rect.map(|r| r.width()), Some(960.0));
        let inner = raw.viewports[&id].inner_rect.expect("inner rect");
        assert_eq!((inner.min.x, inner.width()), (100.0, 960.0));
    }
}
