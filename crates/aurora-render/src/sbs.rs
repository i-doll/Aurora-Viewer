//! Side-by-side stereo for display glasses: two eye views of the desktop camera,
//! offset by half the separation each way and re-converged at a chosen distance
//! (off-axis, so there is no keystoning). Same right-handed, Y-up camera as
//! `stereo_view`.
use crate::stereo_view::EyeView;
use glam::{Mat4, Vec3};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SbsParams {
    pub separation_m: f32,
    pub convergence_m: f32,
}

/// Clip-space x shift of `dx` NDC units, whatever the depth: x' = x + dx * w.
fn shift_ndc(proj: Mat4, dx: f32) -> Mat4 {
    let mut m = proj;
    for column in [&mut m.x_axis, &mut m.y_axis, &mut m.z_axis, &mut m.w_axis] {
        column.x += dx * column.w;
    }
    m
}

/// Left and right eye views (eye 0 is the left) from the desktop `view` and the
/// `proj` built at the per-eye aspect.
pub fn eye_views(view: Mat4, proj: Mat4, p: SbsParams) -> [EyeView; 2] {
    let half = p.separation_m * 0.5;
    let dx_left = -proj.x_axis.x * half / p.convergence_m;
    let centre = view.inverse();
    let right = centre.x_axis.truncate();
    let position = centre.w_axis.truncate();
    let eye = |sign: f32| EyeView {
        view: Mat4::from_translation(Vec3::new(sign * half, 0.0, 0.0)) * view,
        projection: shift_ndc(proj, sign * dx_left),
        position: position - sign * half * right,
    };
    [eye(1.0), eye(-1.0)]
}

/// Horizontal shift in pixels of a point at `view_depth_m` in front of the camera,
/// relative to where the centre camera shows it; eye 0 is the left.
pub fn eye_shift_px(eye: usize, view_depth_m: f32, near: f32, p: SbsParams, focal_px: f32) -> f32 {
    if view_depth_m.is_nan() {
        return 0.0;
    }
    let z = view_depth_m.max(near);
    let left = focal_px * p.separation_m * 0.5 * (z.recip() - p.convergence_m.recip());
    if eye == 0 { left } else { -left }
}

/// Focal length in pixels of a projection drawn `eye_width_px` wide.
pub fn focal_px(proj: Mat4, eye_width_px: f32) -> f32 {
    proj.x_axis.x * eye_width_px / 2.0
}

/// Where each eye sits in a side-by-side window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyeLayout {
    pub eye: [u32; 2],
    pub left_x: u32,
    pub right_x: u32,
}

/// The halves of a `window`-sized surface, None when it has no room for two
/// eyes (minimised). An odd width leaves the last column black.
pub fn eye_layout(window: [u32; 2]) -> Option<EyeLayout> {
    let [width, height] = window;
    if width < 2 || height == 0 {
        return None;
    }
    let half = width / 2;
    Some(EyeLayout {
        eye: [half, height],
        left_x: 0,
        right_x: half,
    })
}

/// A window x in the eye picture it falls in: the right half maps onto the
/// left one, so that the pointer works through the left eye wherever it is.
/// Crossing the seam jumps from one edge of the eye to the other, which only
/// happens on leaving one eye's picture for the other's.
pub fn remap_cursor_x(x: f64, layout: EyeLayout) -> f64 {
    remap_cursor_x_through(x, layout, x >= f64::from(layout.right_x))
}

/// A window x mapped through one half, the `right` one or the left, wherever
/// it is: a drag goes on past the seam, beyond that eye's picture, instead of
/// jumping by an eye's width.
pub fn remap_cursor_x_through(x: f64, layout: EyeLayout, right: bool) -> f64 {
    if right { x - f64::from(layout.right_x) } else { x }
}

/// The pointer drawn into both eyes' pictures in place of the system
/// cursor, which the glasses would show in one eye only.
#[derive(Debug, Clone)]
pub struct SbsPointer {
    /// The cursor's tip, in the left eye's pixels.
    pub pos: [f32; 2],
    /// Over the interface: drawn at the screen's depth.
    pub over_ui: bool,
    pub image: Arc<egui::ColorImage>,
    /// The tip within the image, in pixels.
    pub hotspot: [f32; 2],
    /// Changes with the image.
    pub image_id: u64,
}

/// The pointer's image placed in each eye's picture: its top left corner,
/// in eye pixels.
#[derive(Debug, Clone)]
pub(crate) struct SbsPointerDraw {
    pub left: [f32; 2],
    pub right: [f32; 2],
    pub image: Arc<egui::ColorImage>,
    pub image_id: u64,
}

/// The pointer in both eyes: in the right eye where the point under it is,
/// at the depth of the world under the cursor (`hover_depth_m`, from the
/// camera); over the interface or the sky, at the screen's depth.
pub(crate) fn pointer_draw(p: &SbsPointer, hover_depth_m: Option<f32>, params: SbsParams, focal_px: f32, near: f32) -> SbsPointerDraw {
    let left = [p.pos[0] - p.hotspot[0], p.pos[1] - p.hotspot[1]];
    let disparity = match hover_depth_m {
        Some(depth) if !p.over_ui => eye_shift_px(1, depth, near, params, focal_px) - eye_shift_px(0, depth, near, params, focal_px),
        _ => 0.0,
    };
    SbsPointerDraw {
        left,
        right: [left[0] + disparity, left[1]],
        image: p.image.clone(),
        image_id: p.image_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 1920.0;
    const NEAR: f32 = 0.1;

    fn proj() -> Mat4 {
        let f = 1.0 / (60.0f32.to_radians() / 2.0).tan();
        let aspect = WIDTH / 1080.0;
        Mat4::from_cols_array(&[
            f / aspect,
            0.0,
            0.0,
            0.0,
            0.0,
            f,
            0.0,
            0.0,
            0.0,
            0.0,
            0.0,
            -1.0,
            0.0,
            0.0,
            NEAR,
            0.0,
        ])
    }

    fn params() -> SbsParams {
        SbsParams {
            separation_m: 0.064,
            convergence_m: 3.0,
        }
    }

    fn ndc_x(eye: &EyeView, point: Vec3) -> f32 {
        let clip = eye.projection * eye.view * point.extend(1.0);
        clip.x / clip.w
    }

    #[test]
    fn centre_axis_point_at_convergence_has_zero_disparity() {
        let eyes = eye_views(Mat4::IDENTITY, proj(), params());
        for eye in &eyes {
            assert!(ndc_x(eye, Vec3::new(0.0, 0.0, -3.0)).abs() < 1e-5);
        }
    }

    #[test]
    fn far_point_is_uncrossed_near_point_is_crossed() {
        let eyes = eye_views(Mat4::IDENTITY, proj(), params());
        let far = Vec3::new(0.0, 0.0, -1000.0);
        assert!(ndc_x(&eyes[0], far) < ndc_x(&eyes[1], far));
        let near = Vec3::new(0.0, 0.0, -1.0);
        assert!(ndc_x(&eyes[0], near) > ndc_x(&eyes[1], near));
    }

    #[test]
    fn eye_shift_matches_projection() {
        let p = params();
        let focal = focal_px(proj(), WIDTH);
        let eyes = eye_views(Mat4::IDENTITY, proj(), p);
        for z in [1.0, 3.0, 50.0] {
            let point = Vec3::new(0.0, 0.0, -z);
            let centre_px = (proj() * point.extend(1.0)).x / z * WIDTH / 2.0;
            let left_px = ndc_x(&eyes[0], point) * WIDTH / 2.0;
            let shift = eye_shift_px(0, z, NEAR, p, focal);
            assert!(
                (shift - (left_px - centre_px)).abs() < 1e-3,
                "z {z}: {shift} vs {}",
                left_px - centre_px
            );
            assert_eq!(eye_shift_px(1, z, NEAR, p, focal), -shift);
        }
    }

    #[test]
    fn eye_shift_is_finite_for_degenerate_depths() {
        let p = params();
        let focal = focal_px(proj(), WIDTH);
        for z in [0.0, -1.0] {
            assert!(eye_shift_px(0, z, NEAR, p, focal).is_finite());
        }
        assert_eq!(eye_shift_px(0, f32::NAN, NEAR, p, focal), 0.0);
        let limit = -focal * p.separation_m / (2.0 * p.convergence_m);
        assert!((eye_shift_px(0, f32::INFINITY, NEAR, p, focal) - limit).abs() < 1e-4);
    }

    #[test]
    fn eyes_are_separated_by_the_setting() {
        let view = Mat4::from_rotation_translation(glam::Quat::from_rotation_y(0.7), Vec3::new(1.0, 2.0, 3.0)).inverse();
        let eyes = eye_views(view, proj(), params());
        assert!((eyes[0].position.distance(eyes[1].position) - 0.064).abs() < 1e-5);
        let right = view.inverse().x_axis.truncate();
        assert!((eyes[1].position - eyes[0].position).dot(right) > 0.0);
    }

    #[test]
    fn eye_layout_partitions_odd_and_tiny_windows() {
        assert_eq!(
            eye_layout([3840, 1080]),
            Some(EyeLayout {
                eye: [1920, 1080],
                left_x: 0,
                right_x: 1920,
            })
        );
        let odd = eye_layout([3841, 1080]).expect("an odd window has two eyes");
        assert_eq!(odd.eye, [1920, 1080]);
        assert_eq!(odd.right_x, 1920);
        assert_eq!(eye_layout([1, 1]), None);
        assert_eq!(eye_layout([3840, 0]), None);
    }

    #[test]
    fn right_half_pointer_maps_like_left_half() {
        let layout = eye_layout([3840, 1080]).expect("two eyes");
        assert_eq!(remap_cursor_x(2020.0, layout), 100.0);
        assert_eq!(remap_cursor_x(100.0, layout), 100.0);
        let odd = eye_layout([3841, 1080]).expect("an odd window has two eyes");
        assert_eq!(remap_cursor_x(2020.0, odd), 100.0);
        assert_eq!(remap_cursor_x(1919.0, odd), 1919.0);
    }

    /// Without a drag, the seam is a jump from the left eye's right edge to
    /// its left edge: the pointer only crosses it by leaving one eye's
    /// picture for the other's, and stays continuous on either side of it.
    #[test]
    fn a_free_pointer_jumps_at_the_seam() {
        let layout = eye_layout([3840, 1080]).expect("two eyes");
        assert_eq!(remap_cursor_x(1919.5, layout), 1919.5);
        assert_eq!(remap_cursor_x(1920.5, layout), 0.5);
        let steps: Vec<f64> = (0..8).map(|i| remap_cursor_x(1920.5 + f64::from(i) * 10.0, layout)).collect();
        assert!(steps.windows(2).all(|w| (w[1] - w[0] - 10.0).abs() < 1e-9));
    }

    /// Through the half a drag began in, the pointer moves on past the seam
    /// by the mouse's own steps, either way.
    #[test]
    fn drag_across_the_seam_stays_continuous() {
        let layout = eye_layout([3840, 1080]).expect("two eyes");
        for right in [false, true] {
            let steps: Vec<f64> = (0..8)
                .map(|i| remap_cursor_x_through(1890.5 + f64::from(i) * 10.0, layout, right))
                .collect();
            assert!(steps.windows(2).all(|w| (w[1] - w[0] - 10.0).abs() < 1e-9), "{steps:?}");
        }
        assert_eq!(remap_cursor_x_through(1930.0, layout, false), 1930.0, "past the left eye's edge");
        assert_eq!(remap_cursor_x_through(1910.0, layout, true), -10.0, "past the right eye's edge");
    }

    #[test]
    fn pointer_right_eye_offset_follows_hover_depth() {
        let p = params();
        let focal = focal_px(proj(), WIDTH);
        let pointer = SbsPointer {
            pos: [500.0, 300.0],
            over_ui: false,
            image: Arc::new(egui::ColorImage::filled([4, 4], egui::Color32::WHITE)),
            hotspot: [1.0, 2.0],
            image_id: 7,
        };
        let offset = |depth: Option<f32>, over_ui: bool| {
            let pointer = SbsPointer {
                over_ui,
                ..pointer.clone()
            };
            let d = pointer_draw(&pointer, depth, p, focal, NEAR);
            assert_eq!(d.left, [499.0, 298.0]);
            assert_eq!(d.right[1], d.left[1]);
            assert_eq!(d.image_id, 7);
            d.right[0] - d.left[0]
        };
        assert!(offset(Some(p.convergence_m), false).abs() < 1e-3);
        // nearer than the convergence: crossed, the right eye's to the left
        assert!(offset(Some(1.0), false) < -1.0);
        assert!(offset(Some(50.0), false) > 1.0);
        let z = 1.0;
        let expected = eye_shift_px(1, z, NEAR, p, focal) - eye_shift_px(0, z, NEAR, p, focal);
        assert!((offset(Some(z), false) - expected).abs() < 1e-4);
        // over the interface or the sky: at the screen
        assert_eq!(offset(Some(1.0), true), 0.0);
        assert_eq!(offset(None, false), 0.0);
    }
}
