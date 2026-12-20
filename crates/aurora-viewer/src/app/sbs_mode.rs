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
    mode: SbsMode,
) -> aurora_render::RenderSettings {
    let mut out = crate::snapshot::light::render_settings(settings, light, photo_open);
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

impl App {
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
