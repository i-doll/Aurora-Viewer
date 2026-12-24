// Original copyright notices of the code this file ports or follows, from the
// Second Life viewer and Firestorm sources (indra/):
//   newview/app_settings/shaders/class1/deferred/rlvF.glsl
//     Copyright (c) 2018-2020, Kitty Barnett
//     originally LGPL 2.1
//   newview/rlveffects.cpp
//     Copyright (c) 2021, Kitty Barnett
//     originally LGPL 2.1
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

//! RLVa sphere post effects (rlveffects.cpp and deferred/rlvF.glsl,
//! originally LGPL 2.1). Targets and passes exist only while an effect is active.
//!
//! Under temporal anti-aliasing (TAA, FSR, DLSS, MetalFX) the depth is
//! jittered, and the spheres run on the image those made steady: each frame's
//! own depth made the sphere's edge shimmer around hair and leaves. There
//! each effect's strength is drawn first, in a target of its own, and
//! accumulated over the frames ([`Steady`], `fs_strength` in rlva.wgsl).
use crate::SphereEffect;
use crate::gpu_alloc::Backoff;
use crate::pipeline_cache::CachedPipelines;
use bytemuck::{Pod, Zeroable};
use glam::Mat4;
pub(crate) mod overlay;
pub(crate) mod resolution;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Params {
    inv_vp: [[f32; 4]; 4],
    origin: [f32; 4],
    range: [f32; 4],
    effect: [f32; 4],
    mode: [u32; 4],
    screen: [f32; 4],
    reproj: [[f32; 4]; 4],
    steady: [f32; 4],
}

/// The most effects drawn at once.
const MAX_EFFECTS: usize = 6;

const STRENGTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;

/// What a jittered frame needs to accumulate the strengths.
pub(crate) struct Steady<'a> {
    pub last: crate::label_depth::Steady,
    /// This frame's clip space, without the jitter, to the last frame's
    /// (`camera_reproj` of the renderer).
    pub reproj: Mat4,
    /// The prepass's motion, None when the camera alone moves the history.
    pub motion: Option<&'a wgpu::TextureView>,
    /// Where the jitter moved the image, in pixels of the depth, y down.
    pub jitter: glam::Vec2,
}

/// The strengths of the last frames: for each effect two targets of the
/// scene's size, one read while the other is written.
struct History {
    size: (u32, u32),
    views: Vec<[wgpu::TextureView; 2]>,
    /// The one of each pair this frame writes.
    write: usize,
    /// The frame that wrote the other one, and the effects it drew.
    written: Option<(u64, Vec<(u32, u32)>)>,
}

/// What tells an effect from another one in its place. Its origin and its
/// range are left out: they follow an avatar or fade, and the history is
/// held in the range of the frame's own strengths.
fn kinds(effects: &[SphereEffect]) -> Vec<(u32, u32)> {
    effects.iter().map(|e| (e.mode, e.extend)).collect()
}

/// Whether the history holds the same effects, from the frame just before.
fn history_usable(written: Option<&(u64, Vec<(u32, u32)>)>, last: &crate::label_depth::Steady, effects: &[SphereEffect]) -> bool {
    crate::label_depth::history_holds_last_frame(written.map(|(frame, _)| *frame), last.frame, last.reset)
        && written.is_some_and(|(_, were)| *were == kinds(effects))
}

struct Targets {
    size: (u32, u32),
    views: [wgpu::TextureView; 2],
}

pub(crate) struct Spheres {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    uniforms: Vec<wgpu::Buffer>,
    targets: Option<Targets>,
    strength_layout: wgpu::BindGroupLayout,
    strength_pipeline: wgpu::RenderPipeline,
    /// Bound where there is no steadied strength or no motion: one texel, 0.
    none: wgpu::TextureView,
    history: Option<History>,
    history_backoff: Backoff,
    /// False with AURORA_RLVA_STEADY=0.
    steady_enabled: bool,
}

impl Spheres {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let texture = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let depth = texture(1, wgpu::TextureSampleType::Depth);
        let sampler = wgpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let params = wgpu::BindGroupLayoutEntry {
            binding: 3,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let filtered = wgpu::TextureSampleType::Float { filterable: true };
        let read = wgpu::TextureSampleType::Float { filterable: false };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("RLVa spheres"),
            entries: &[texture(0, filtered), depth, sampler, params, texture(4, read)],
        });
        let strength_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("RLVa sphere strength"),
            entries: &[depth, sampler, params, texture(5, read), texture(6, filtered)],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("RLVa spheres"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/rlva.wgsl").into()),
        });
        let make_pipeline = |label, layout: &wgpu::BindGroupLayout, entry, format| {
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_render_pipeline_cached(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = make_pipeline("RLVa spheres", &layout, "fs_main", format);
        let strength_pipeline = make_pipeline("RLVa sphere strength", &strength_layout, "fs_strength", STRENGTH_FORMAT);
        let uniforms = (0..MAX_EFFECTS)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("RLVa sphere parameters"),
                    size: std::mem::size_of::<Params>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
            .collect();
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let none = crate::renderer::make_view(
            device,
            "RLVa sphere without history",
            1,
            1,
            STRENGTH_FORMAT,
            1,
            wgpu::TextureUsages::TEXTURE_BINDING,
        )
        .1;
        Self {
            layout,
            pipeline,
            sampler,
            uniforms,
            targets: None,
            strength_layout,
            strength_pipeline,
            none,
            history: None,
            history_backoff: Backoff::default(),
            steady_enabled: !std::env::var("AURORA_RLVA_STEADY").is_ok_and(|v| v.trim() == "0"),
        }
    }

    /// The strengths' targets for `effects` effects; false while the card
    /// refuses them, when each frame's own strength is drawn.
    fn make_history(&mut self, device: &wgpu::Device, size: (u32, u32), effects: usize) -> bool {
        if self.history.as_ref().is_some_and(|h| h.size == size && h.views.len() == effects) {
            return true;
        }
        self.history = None;
        let now = std::time::Instant::now();
        if !self.history_backoff.ready(now) {
            return false;
        }
        let (width, height) = (size.0.max(1), size.1.max(1));
        let desc = wgpu::TextureDescriptor {
            label: Some("RLVa sphere strength"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: STRENGTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let bytes = u64::from(width) * u64::from(height) * 2;
        let make = || crate::gpu_alloc::try_texture(device, &desc, &Default::default(), bytes, false).map(|(_, view)| view);
        let views: Result<Vec<_>, String> = (0..effects).map(|_| Ok([make()?, make()?])).collect();
        match views {
            Ok(views) => {
                self.history_backoff.succeeded();
                self.history = Some(History {
                    size,
                    views,
                    write: 0,
                    written: None,
                });
                true
            }
            Err(e) => {
                log::warn!("RLVa sphere strength ({width} x {height}): refused by the card, each frame's own is drawn for now: {e}");
                self.history_backoff.failed_try(now);
                false
            }
        }
    }

    /// Whether `prepare` would make new targets.
    pub fn needs_targets(&self, size: (u32, u32)) -> bool {
        self.targets.as_ref().is_none_or(|t| t.size != size)
    }

    pub fn prepare(&mut self, device: &wgpu::Device, size: (u32, u32), format: wgpu::TextureFormat) -> &wgpu::TextureView {
        if self.targets.as_ref().is_none_or(|t| t.size != size) {
            let views = std::array::from_fn(|_| {
                crate::renderer::make_view(
                    device,
                    "RLVa sphere target",
                    size.0,
                    size.1,
                    format,
                    1,
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                )
                .1
            });
            self.targets = Some(Targets { size, views });
        }
        &self.targets.as_ref().expect("targets made above").views[0]
    }

    /// Runs on the composed scene, after exposure/glow/tonemapping. Scene alpha
    /// carries glow before that stage, so it must never contain a vision mask.
    /// `depth` is the scene's at the size it is rendered at, `size` the
    /// composed scene's; `steady` is given while that depth is jittered.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        inv_vp: Mat4,
        size: (u32, u32),
        effects: &[SphereEffect],
        output: &wgpu::TextureView,
        steady: Option<&Steady>,
    ) -> usize {
        let effects = &effects[..effects.len().min(MAX_EFFECTS)];
        let total = effects.len();
        let steady = steady.filter(|_| self.steady_enabled && self.make_history(device, size, total));
        if steady.is_none() {
            self.history = None;
        }
        let usable = steady.is_some_and(|s| {
            let written = self.history.as_ref().and_then(|h| h.written.as_ref());
            history_usable(written, &s.last, effects)
        });
        let targets = self.targets.as_ref().expect("prepare called before scene composition");
        let mut source = &targets.views[0];
        for (count, effect) in effects.iter().enumerate() {
            let strength = steady.zip(self.history.as_ref()).map(|(s, h)| (s, &h.views[count], h.write));
            // RlvSphereEffect::run renders the two blur passes (1,0) then
            // (0,1) from the same source into the same target
            // (LLShaderEffectParams::step only swaps once per effect): the
            // second overwrites the first, and what shows is the vertical
            // blur alone. One vertical pass draws that same image.
            let axis = sphere_pass_axis(effect.mode);
            let params = Params {
                inv_vp: inv_vp.to_cols_array_2d(),
                origin: effect.origin.extend(1.0).to_array(),
                range: effect.range,
                effect: effect.params,
                mode: [effect.mode, effect.extend, axis, u32::from(strength.is_some())],
                screen: [size.0 as f32, size.1 as f32, 0.0, 0.0],
                reproj: steady.map_or(Mat4::IDENTITY, |s| s.reproj).to_cols_array_2d(),
                steady: steady.map_or([0.0; 4], |s| {
                    let flag = |on| if on { 1.0 } else { 0.0 };
                    [s.jitter.x, s.jitter.y, flag(!usable), flag(s.motion.is_some())]
                }),
            };
            queue.write_buffer(&self.uniforms[count], 0, bytemuck::bytes_of(&params));
            if let Some((s, views, write)) = strength {
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("RLVa sphere strength"),
                    layout: &self.strength_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(depth),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: self.uniforms[count].as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::TextureView(s.motion.unwrap_or(&self.none)),
                        },
                        wgpu::BindGroupEntry {
                            binding: 6,
                            resource: wgpu::BindingResource::TextureView(&views[1 - write]),
                        },
                    ],
                });
                draw(encoder, "RLVa sphere strength", &self.strength_pipeline, &group, &views[write]);
            }
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("RLVa sphere input"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(source),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(depth),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: self.uniforms[count].as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(strength.map_or(&self.none, |(_, views, write)| &views[write])),
                    },
                ],
            });
            let target = if count + 1 == total {
                output
            } else {
                &targets.views[(count + 1) % 2]
            };
            draw(encoder, "RLVa sphere", &self.pipeline, &group, target);
            source = target;
        }
        if let (Some(s), Some(history)) = (steady, &mut self.history) {
            history.write = 1 - history.write;
            history.written = Some((s.last.frame, kinds(effects)));
            return total * 2;
        }
        total
    }
}

fn draw(
    encoder: &mut wgpu::CommandEncoder,
    label: &str,
    pipeline: &wgpu::RenderPipeline,
    group: &wgpu::BindGroup,
    target: &wgpu::TextureView,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[]);
    pass.draw(0..3, 0..1);
}

/// The blur direction of a sphere's one pass: vertical for the two blurs
/// (BLUR_DIRECTION (0, 1), the pass that shows in the Legacy Viewer), none
/// of the other modes reads it.
pub(crate) fn sphere_pass_axis(mode: u32) -> u32 {
    u32::from(matches!(mode, 1 | 2))
}

#[cfg(test)]
#[path = "rlva/tests.rs"]
mod tests;
