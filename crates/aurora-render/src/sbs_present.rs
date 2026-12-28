//! The side-by-side glasses' window: the left eye's picture in the left half,
//! the right eye's in the right half, each at its own size.
use crate::pipeline_cache::CachedPipelines;
use crate::sbs::{EyeLayout, SbsPointerDraw};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresentOutcome {
    Presented,
    Skipped,
    /// The window's swapchain is out of date or lost: configure it again.
    Reconfigure,
}

/// The two eyes' pictures, drawn by the eye renderers at the window's
/// output format.
pub(crate) fn eye_textures(device: &wgpu::Device, format: wgpu::TextureFormat, size: [u32; 2]) -> Result<[wgpu::Texture; 2], String> {
    let desc = wgpu::TextureDescriptor {
        label: Some("SBS eye"),
        size: wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    };
    let bytes = u64::from(size[0]) * u64::from(size[1]) * u64::from(format.block_copy_size(None).unwrap_or(4));
    let (left, _) = crate::gpu_alloc::try_texture(device, &desc, &Default::default(), bytes, false)?;
    let (right, _) = crate::gpu_alloc::try_texture(device, &desc, &Default::default(), bytes, false)?;
    Ok([left, right])
}

pub(crate) struct Compositor {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    bindings: Option<([wgpu::Texture; 2], [wgpu::BindGroup; 2])>,
    pointer: PointerLayer,
}

/// The pointer drawn over both eyes' pictures, its image uploaded once per
/// picture.
struct PointerLayer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Where it goes in each eye, in normalized device coordinates.
    rects: wgpu::Buffer,
    format: wgpu::TextureFormat,
    image: Option<(u64, wgpu::BindGroup)>,
}

/// The rectangle of an image `size` pixels at `corner` in an eye `eye`
/// pixels large: left, top, right, bottom in normalized device coordinates.
fn ndc_rect(corner: [f32; 2], size: [f32; 2], eye: [u32; 2]) -> [f32; 4] {
    let [w, h] = [eye[0].max(1) as f32, eye[1].max(1) as f32];
    let x = |px: f32| px / w * 2.0 - 1.0;
    let y = |px: f32| 1.0 - px / h * 2.0;
    [x(corner[0]), y(corner[1]), x(corner[0] + size[0]), y(corner[1] + size[1])]
}

impl PointerLayer {
    fn new(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("SBS pointer"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var filtered: sampler;
@group(0) @binding(2) var<uniform> rects: array<vec4<f32>, 2>;
struct Vertex { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) index: u32) -> Vertex {
    let corners = array<vec2<f32>,6>(vec2(0.,0.),vec2(1.,0.),vec2(0.,1.),vec2(0.,1.),vec2(1.,0.),vec2(1.,1.));
    let c = corners[index % 6u];
    let r = rects[index / 6u];
    var v: Vertex; v.position=vec4(mix(r.x,r.z,c.x),mix(r.y,r.w,c.y),0.,1.);
    v.uv=c; return v;
}
@fragment fn fs(v: Vertex) -> @location(0) vec4<f32> {
    return textureSample(image,filtered,v.uv);
}
"#
                .into(),
            ),
        });
        let pipeline = device.create_render_pipeline_cached(&wgpu::RenderPipelineDescriptor {
            label: Some("SBS pointer"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("SBS pointer linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let rects = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("SBS pointer rectangles"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // egui's colours are sRGB-encoded: decoded when sampled for an sRGB window
        let format = if config.format.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        Self {
            pipeline,
            layout,
            sampler,
            rects,
            format,
            image: None,
        }
    }

    /// The pointer's image and its place for this frame: false when it has
    /// no image to draw.
    fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, pointer: &SbsPointerDraw, eye: [u32; 2]) -> bool {
        let [w, h] = pointer.image.size;
        if w == 0 || h == 0 || pointer.image.pixels.len() != w * h {
            return false;
        }
        if self.image.as_ref().is_none_or(|(id, _)| *id != pointer.image_id) {
            let size = wgpu::Extent3d {
                width: w as u32,
                height: h as u32,
                depth_or_array_layers: 1,
            };
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("SBS pointer image"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let bytes: Vec<u8> = pointer.image.pixels.iter().flat_map(|c| c.to_array()).collect();
            queue.write_texture(
                texture.as_image_copy(),
                &bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w as u32 * 4),
                    rows_per_image: Some(h as u32),
                },
                size,
            );
            let view = texture.create_view(&Default::default());
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("SBS pointer"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.rects.as_entire_binding(),
                    },
                ],
            });
            self.image = Some((pointer.image_id, group));
        }
        let size = [w as f32, h as f32];
        let rects = [ndc_rect(pointer.left, size, eye), ndc_rect(pointer.right, size, eye)];
        queue.write_buffer(&self.rects, 0, bytemuck::cast_slice(&rects));
        true
    }
}

impl Compositor {
    pub fn new(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("SBS compositor"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var nearest: sampler;
struct Vertex { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> }
@vertex fn vs(@builtin(vertex_index) index: u32) -> Vertex {
    let p = array<vec2<f32>,3>(vec2(-1.,-1.),vec2(3.,-1.),vec2(-1.,3.));
    var v: Vertex; v.position=vec4(p[index],0.,1.);
    v.uv=vec2(p[index].x*0.5+0.5,0.5-p[index].y*0.5); return v;
}
@fragment fn fs(v: Vertex) -> @location(0) vec4<f32> {
    return vec4(textureSample(image,nearest,v.uv).rgb,1.);
}
"#
                .into(),
            ),
        });
        let pipeline = device.create_render_pipeline_cached(&wgpu::RenderPipelineDescriptor {
            label: Some("SBS compositor"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let layout = pipeline.get_bind_group_layout(0);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("SBS compositor nearest"),
            ..Default::default()
        });
        Self {
            pipeline,
            layout,
            sampler,
            bindings: None,
            pointer: PointerLayer::new(device, config),
        }
    }

    /// Both eyes' pictures (and the pointer) put in the window and shown;
    /// `grab` copies from the window's picture before it is shown (screen
    /// grabs, live films), and is not called on a frame that shows nothing.
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: &wgpu::Surface<'_>,
        eyes: [&wgpu::Texture; 2],
        layout: EyeLayout,
        pointer: Option<&SbsPointerDraw>,
        grab: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::Texture),
    ) -> PresentOutcome {
        if self
            .bindings
            .as_ref()
            .is_none_or(|(bound, _)| bound[0] != *eyes[0] || bound[1] != *eyes[1])
        {
            let groups = eyes.map(|eye| {
                let view = eye.create_view(&Default::default());
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("SBS compositor eye"),
                    layout: &self.layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                })
            });
            self.bindings = Some((eyes.map(wgpu::Texture::clone), groups));
        }
        let Some((_, groups)) = &self.bindings else {
            return PresentOutcome::Skipped;
        };
        let target = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => return PresentOutcome::Reconfigure,
            _ => return PresentOutcome::Skipped,
        };
        let [eye_width, eye_height] = layout.eye;
        if target.texture.width() < layout.right_x + eye_width || target.texture.height() < eye_height {
            return PresentOutcome::Reconfigure;
        }
        let pointer_ready = pointer.is_some_and(|p| self.pointer.prepare(device, queue, p, layout.eye));
        let view = target.texture.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("SBS compositor"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("SBS compositor"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let pointer = self.pointer.image.as_ref().filter(|_| pointer_ready).map(|(_, group)| group);
            for (eye, (group, x)) in groups.iter().zip([layout.left_x, layout.right_x]).enumerate() {
                pass.set_viewport(x as f32, 0.0, eye_width as f32, eye_height as f32, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, group, &[]);
                pass.draw(0..3, 0..1);
                if let Some(pointer) = pointer {
                    let first = eye as u32 * 6;
                    pass.set_pipeline(&self.pointer.pipeline);
                    pass.set_bind_group(0, pointer, &[]);
                    pass.draw(first..first + 6, 0..1);
                }
            }
        }
        grab(&mut encoder, &target.texture);
        queue.submit([encoder.finish()]);
        crate::present_apart::show(queue, target);
        PresentOutcome::Presented
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_rectangle_in_normalized_coordinates() {
        assert_eq!(ndc_rect([0.0, 0.0], [960.0, 540.0], [1920, 1080]), [-1.0, 1.0, 0.0, 0.0]);
        // partly outside the eye: left to the viewport's clipping
        let r = ndc_rect([1900.0, -10.0], [32.0, 32.0], [1920, 1080]);
        assert!(r[2] > 1.0 && r[1] > 1.0);
    }
}
