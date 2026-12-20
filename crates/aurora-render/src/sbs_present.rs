//! The side-by-side glasses' window: the left eye's picture in the left half,
//! the right eye's in the right half, each at its own size.
use crate::pipeline_cache::CachedPipelines;
use crate::sbs::EyeLayout;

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
        }
    }

    pub fn present(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface: &wgpu::Surface<'_>,
        eyes: [&wgpu::Texture; 2],
        layout: EyeLayout,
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
            pass.set_pipeline(&self.pipeline);
            for (group, x) in groups.iter().zip([layout.left_x, layout.right_x]) {
                pass.set_viewport(x as f32, 0.0, eye_width as f32, eye_height as f32, 0.0, 1.0);
                pass.set_bind_group(0, group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        queue.submit([encoder.finish()]);
        queue.present(target);
        PresentOutcome::Presented
    }
}
