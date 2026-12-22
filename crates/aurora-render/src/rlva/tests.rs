// Original copyright notices of the code this file ports or follows, from the
// Second Life viewer and Firestorm sources (indra/):
//   newview/rlveffects.cpp
//     Copyright (c) 2021, Kitty Barnett
//     originally LGPL 2.1
// Firestorm's changes to these sources: Copyright (C) The Phoenix Firestorm
// Project, Inc. Translated to Rust and modified by the Aurora Viewer
// contributors from October 2026 on (dates in the Git history). LGPL 2.1 code
// is distributed here under GPL-3.0-or-later.
// See NOTICE.md.

use super::*;

/// Exercise real Vulkan pipelines, including the blur modes and chained
/// targets. This catches feedback attachments and per-pass uniform reuse that
/// parsing a WGSL module cannot detect.
#[test]
#[ignore = "requires a Vulkan device"]
fn rlva_gpu_spheres_preserve_uniform_images_and_compose_black_masks_without_glow() {
    let _gpu = crate::test_gpu::lock();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: crate::BACKENDS,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).expect("Vulkan adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_limits: adapter.limits(),
        required_features: wgpu::Features::TEXTURE_BINDING_ARRAY
            | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING,
        ..Default::default()
    }))
    .expect("device");
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let size = (64, 64);
    let mut spheres = Spheres::new(&device, format);
    let (_, depth) = crate::renderer::make_view(
        &device,
        "RLVa test depth",
        size.0,
        size.1,
        wgpu::TextureFormat::Depth32Float,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let (output, out) = crate::renderer::make_view(
        &device,
        "RLVa test output",
        size.0,
        size.1,
        format,
        1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("RLVa test readback"),
        size: crate::readback::readback_size(64 * 64 * 4),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let base = SphereEffect {
        origin: glam::Vec3::ZERO,
        mode: 0,
        extend: 3,
        range: [0.5, 0.0, 0.5, 0.0],
        params: [0.0; 4],
    };
    let cases: Vec<(Vec<SphereEffect>, [u8; 4])> = vec![
        (vec![base], [102, 51, 26, 255]),
        (vec![base, base], [51, 26, 13, 255]),
        (
            vec![SphereEffect {
                mode: 1,
                range: [2.0, 0.0, 2.0, 0.0],
                ..base
            }],
            [204, 102, 51, 255],
        ),
        (
            vec![SphereEffect {
                mode: 2,
                range: [2.0, 0.0, 2.0, 0.0],
                params: [7.0, 0.0, 0.0, 0.0],
                ..base
            }],
            [204, 102, 51, 255],
        ),
        (
            vec![SphereEffect {
                mode: 3,
                params: [3.0, 0.0, -3.0, 0.0],
                ..base
            }],
            [204, 102, 51, 255],
        ),
        (
            vec![SphereEffect {
                mode: 4,
                params: [8.0, 8.0, 0.0, 0.0],
                ..base
            }],
            [204, 102, 51, 255],
        ),
    ];
    for (effects, expected) in cases {
        let source = spheres.prepare(&device, size, format);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("RLVa composed scene fixture"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: source,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.8,
                            g: 0.4,
                            b: 0.2,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        spheres.encode(&device, &queue, &mut encoder, &depth, Mat4::IDENTITY, size, &effects, &out, None);
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(64),
                },
            },
            wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |result| result.expect("RLVa readback"));
        device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU completion");
        let bytes = readback.get_mapped_range(..).expect("mapped pixels");
        for pixel in bytes.as_chunks::<4>().0 {
            assert!(
                pixel.iter().zip(expected).all(|(value, expected)| value.abs_diff(expected) <= 1),
                "mode {}: {pixel:?}, expected {expected:?}",
                effects[0].mode
            );
        }
        drop(bytes);
        readback.unmap();
    }

    // The overlay must be an independent scene pass: egui is deliberately
    // absent, as it is in a snapshot without the viewer interface.
    let page = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("RLVa alpha holes"),
        size: wgpu::Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        page.as_image_copy(),
        &[255, 255, 255, 0, 255, 255, 255, 255],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 2,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let view = page.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    let sampler = device.create_sampler(&Default::default());
    let locations = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 8,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    // The texture table's layout: the bound page count, then the slots'
    // locations (slot 0: page 0, layer 0).
    queue.write_buffer(&locations, 0, bytemuck::cast_slice(&[1u32, 0]));
    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: std::num::NonZeroU32::new(1),
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let textures = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureViewArray(&[&view]),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: locations.as_entire_binding(),
            },
        ],
    });
    let overlays = overlay::Overlays::new(&device, format, &layout);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &out,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.8,
                        g: 0.4,
                        b: 0.2,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
    }
    overlays.encode(
        &queue,
        &mut encoder,
        &out,
        &textures,
        &[crate::OverlayEffect {
            color: [1.0, 0.0, 0.0, 0.5],
            texture: [0; 4],
        }],
    );
    encoder.copy_texture_to_buffer(
        output.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(64),
            },
        },
        wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    readback.map_async(wgpu::MapMode::Read, .., |result| result.expect("overlay readback"));
    device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU completion");
    let bytes = readback.get_mapped_range(..).expect("mapped pixels");
    for (x, expected) in [(8, [204, 102, 51, 255]), (56, [230, 51, 26, 255])] {
        let offset = (32 * 64 + x) * 4;
        let pixel = &bytes[offset..offset + 4];
        assert!(
            pixel.iter().zip(expected).all(|(v, e)| v.abs_diff(e) <= 1),
            "overlay at x={x}: {pixel:?}"
        );
    }
    drop(bytes);
    readback.unmap();
    for smooth in [false, true] {
        // User scaling is at most 2x per axis (CAS's supported range).
        let scaled = resolution::Scaled::new(&device, format, (32, 32), smooth);
        let fixture: Vec<u8> = (0..32 * 32)
            .flat_map(|i| if i % 32 < 16 { [204, 102, 51, 255] } else { [0, 204, 255, 255] })
            .collect();
        queue.write_texture(
            scaled.texture.as_image_copy(),
            &fixture,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(128),
                rows_per_image: Some(32),
            },
            wgpu::Extent3d {
                width: 32,
                height: 32,
                depth_or_array_layers: 1,
            },
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        scaled.encode(&queue, &mut encoder, &out, 0.4);
        overlays.encode(
            &queue,
            &mut encoder,
            &out,
            &textures,
            &[crate::OverlayEffect {
                color: [1.0, 0.0, 0.0, 0.5],
                texture: [0; 4],
            }],
        );
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(64),
                },
            },
            wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |result| result.expect("resolution readback"));
        device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU completion");
        let bytes = readback.get_mapped_range(..).expect("mapped pixels");
        for (x, expected) in [(8, [204, 102, 51, 255]), (56, [128, 102, 128, 255])] {
            let offset = (32 * 64 + x) * 4;
            assert!(
                bytes[offset..offset + 4].iter().zip(expected).all(|(v, e)| v.abs_diff(e) <= 1),
                "upscale/overlay at x={x}"
            );
        }
        if smooth {
            let red = bytes[(32 * 64 + 31) * 4];
            assert!((129..204).contains(&red), "smooth transition between flat colors: {red}");
        }
        drop(bytes);
        readback.unmap();
    }
}

#[test]
fn world_upscale_controls_sharpness_preserves_alpha_and_matches_color_encodings() {
    let _gpu = crate::test_gpu::lock();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: crate::BACKENDS,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let Ok(adapter) = pollster::block_on(instance.request_adapter(&Default::default())) else {
        return;
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).expect("GPU device");
    let input: Vec<u8> = (0..16)
        .flat_map(|i| {
            [
                if i % 4 < 2 { 70 } else { 150 },
                if (i + i / 4) % 2 == 0 { 90 } else { 170 },
                if i / 4 < 2 { 110 } else { 190 },
                (i * 17) as u8,
            ]
        })
        .collect();
    let mut results = Vec::new();
    for format in [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Rgba8UnormSrgb] {
        let scaled = resolution::Scaled::new(&device, format, (4, 4), true);
        queue.write_texture(
            scaled.texture.as_image_copy(),
            &input,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16),
                rows_per_image: Some(4),
            },
            wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
        );
        let (image, view) = crate::renderer::make_view(
            &device,
            "CAS fixture",
            8,
            8,
            format,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: crate::readback::readback_size(256 * 8),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut frames = Vec::new();
        for sharpness in [0.0, 0.4, 1.0] {
            let mut encoder = device.create_command_encoder(&Default::default());
            scaled.encode(&queue, &mut encoder, &view, sharpness);
            encoder.copy_texture_to_buffer(
                image.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: Some(8),
                    },
                },
                wgpu::Extent3d {
                    width: 8,
                    height: 8,
                    depth_or_array_layers: 1,
                },
            );
            queue.submit([encoder.finish()]);
            readback.map_async(wgpu::MapMode::Read, .., |r| r.expect("pixels"));
            device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU completion");
            let mapped = readback.get_mapped_range(..).expect("pixels");
            let pixels: Vec<u8> = mapped.chunks(256).flat_map(|row| row[..32].iter().copied()).collect();
            drop(mapped);
            readback.unmap();
            for y in 0..8 {
                for x in 0..8 {
                    let pos = [x as f64 * 0.5 - 0.25, y as f64 * 0.5 - 0.25];
                    let p = pos.map(f64::floor);
                    let phase = [pos[0] - p[0], pos[1] - p[1]];
                    // the texel's linear value, clamped at the edges like the shader
                    let texel = |dx: i32, dy: i32, c: usize| {
                        let ix = (p[0] as i32 + dx).clamp(0, 3) as usize;
                        let iy = (p[1] as i32 + dy).clamp(0, 3) as usize;
                        let value = f64::from(input[(iy * 4 + ix) * 4 + c]) / 255.0;
                        if c == 3 {
                            value
                        } else if value <= 0.04045 {
                            value / 12.92
                        } else {
                            ((value + 0.055) / 1.055).powf(2.4)
                        }
                    };
                    let cubic = |t: f64| {
                        [
                            t * (-0.5 + t * (1.0 - 0.5 * t)),
                            1.0 + t * t * (-2.5 + 1.5 * t),
                            t * (0.5 + t * (2.0 - 1.5 * t)),
                            t * t * (-0.5 + 0.5 * t),
                        ]
                    };
                    let (wx, wy) = (cubic(phase[0]), cubic(phase[1]));
                    for c in 0..4 {
                        let near = [texel(0, 0, c), texel(1, 0, c), texel(0, 1, c), texel(1, 1, c)];
                        let linear = if c == 3 {
                            // alpha: bilinear at every sharpness
                            let top = near[0] * (1.0 - phase[0]) + near[1] * phase[0];
                            let bottom = near[2] * (1.0 - phase[0]) + near[3] * phase[0];
                            top * (1.0 - phase[1]) + bottom * phase[1]
                        } else {
                            // Sharpness 0: Catmull-Rom, clamped to the four nearest texels
                            let mut sum = 0.0;
                            for (ty, wy) in wy.iter().enumerate() {
                                for (tx, wx) in wx.iter().enumerate() {
                                    sum += texel(tx as i32 - 1, ty as i32 - 1, c) * wx * wy;
                                }
                            }
                            sum.clamp(
                                near.iter().copied().fold(f64::MAX, f64::min),
                                near.iter().copied().fold(f64::MIN, f64::max),
                            )
                        };
                        let value = if c == 3 {
                            linear
                        } else if linear <= 0.0031308 {
                            linear * 12.92
                        } else {
                            1.055 * linear.powf(1.0 / 2.4) - 0.055
                        };
                        let expected = (value * 255.0).round() as u8;
                        if c == 3 || sharpness == 0.0 {
                            assert!(
                                pixels[(y * 8 + x) * 4 + c].abs_diff(expected) <= 1,
                                "Catmull-Rom/alpha {format:?} sharpness={sharpness} ({x},{y}) channel {c}"
                            );
                        }
                    }
                }
            }
            frames.push(pixels);
        }
        assert!(
            frames[0].iter().zip(&frames[2]).filter(|(a, b)| a.abs_diff(**b) > 2).count() > 20,
            "sharpness must affect details"
        );
        assert_ne!(frames[1], frames[2], "sharpness is live, not a fixed pipeline value");
        results.push(frames);
    }
    for (linear, srgb) in results[0].iter().zip(&results[1]) {
        assert!(
            linear.iter().zip(srgb).all(|(a, b)| a.abs_diff(*b) <= 2),
            "sRGB and manually encoded targets agree"
        );
    }
}

/// RlvSphereEffect::run and LLShaderEffectParams::step: the two blur passes
/// read the same source and write the same target, so the vertical one is
/// what shows; one pass per sphere draws it.
#[test]
fn rlva_sphere_blurs_are_vertical_only_like_the_legacy_viewer() {
    assert_eq!(sphere_pass_axis(1), 1);
    assert_eq!(sphere_pass_axis(2), 1);
    for mode in [0, 3, 4] {
        assert_eq!(sphere_pass_axis(mode), 0);
    }
}

#[test]
fn sphere_history_counts_only_for_the_same_effects_in_the_frame_just_before() {
    let blend = SphereEffect {
        origin: glam::Vec3::ZERO,
        mode: 0,
        extend: 1,
        range: [0.0, 5.0, 1.0, 10.0],
        params: [0.0; 4],
    };
    let pixel = SphereEffect { mode: 4, ..blend };
    let last = |frame, reset| crate::label_depth::Steady {
        reproj: Mat4::IDENTITY,
        frame,
        reset,
    };
    let written = Some((7, kinds(&[blend, pixel])));
    let usable = |last, effects: &[SphereEffect]| history_usable(written.as_ref(), &last, effects);
    assert!(usable(last(8, false), &[blend, pixel]));
    // a sphere that follows an avatar or fades in keeps its history
    let moved = SphereEffect {
        origin: glam::Vec3::X,
        range: [0.0, 4.0, 0.5, 9.0],
        ..blend
    };
    assert!(usable(last(8, false), &[moved, pixel]));
    assert!(!usable(last(8, false), &[pixel, blend]), "another effect in its place");
    assert!(!usable(last(8, false), &[blend]), "one effect gone");
    assert!(!usable(last(9, false), &[blend, pixel]), "a frame without the spheres between");
    assert!(!usable(last(8, true), &[blend, pixel]), "a camera cut");
    assert!(!history_usable(None, &last(8, false), &[blend, pixel]));
}

/// Draws a still scene under a moving jitter, at half the size of the image
/// as an upscaler has it: a slanted edge and hairs thinner than a texel, near
/// the sphere's centre, before a background the sphere hides. Without the
/// history the edge jumps between bare and hidden; with it, it holds still.
/// Then the near part moves away at once: what it uncovers is hidden in that
/// very frame.
#[test]
#[ignore = "requires a Vulkan device"]
fn rlva_gpu_sphere_edges_hold_still_under_jitter_and_reveal_nothing() {
    const DEPTH: &str = "
        struct U { jitter: vec2<f32>, shift: f32, pad: f32 };
        @group(0) @binding(0) var<uniform> u: U;
        @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
            return vec4<f32>(f32((i << 1u) & 2u) * 2.0 - 1.0, f32(i & 2u) * 2.0 - 1.0, 0.0, 1.0);
        }
        @fragment fn fs(@builtin(position) at: vec4<f32>) -> @builtin(frag_depth) f32 {
            let p = at.xy - u.jitter - vec2<f32>(u.shift, 0.0);
            var near = p.x + 0.3 * p.y < 14.2;
            for (var k = 0; k < 4; k++) {
                near = near || abs(p.x - 16.0 - f32(k) * 2.7 - 0.2 * p.y) < 0.18;
            }
            return select(0.0, 1.0, near);
        }";
    const RENDER: u32 = 32;
    const SIZE: u32 = 64;
    let _gpu = crate::test_gpu::lock();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: crate::BACKENDS,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).expect("Vulkan adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).expect("device");
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let attachment = wgpu::TextureUsages::RENDER_ATTACHMENT;
    let (_, depth) = crate::renderer::make_view(
        &device,
        "RLVa jittered depth",
        RENDER,
        RENDER,
        wgpu::TextureFormat::Depth32Float,
        1,
        attachment | wgpu::TextureUsages::TEXTURE_BINDING,
    );
    let (output, out) = crate::renderer::make_view(
        &device,
        "RLVa steady output",
        SIZE,
        SIZE,
        format,
        1,
        attachment | wgpu::TextureUsages::COPY_SRC,
    );
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("RLVa jittered depth"),
        source: wgpu::ShaderSource::Wgsl(DEPTH.into()),
    });
    let depth_pipeline = device.create_render_pipeline_cached(&wgpu::RenderPipelineDescriptor {
        label: Some("RLVa jittered depth"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[],
        }),
        primitive: Default::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });
    let uniform = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("RLVa jitter"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let uniform_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("RLVa jitter"),
        layout: &depth_pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: uniform.as_entire_binding(),
        }],
    });
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("RLVa steady readback"),
        size: crate::readback::readback_size(u64::from(SIZE * SIZE * 4)),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    // a white scene hidden in black: the near part (z 1) lies within half a
    // metre of the origin, the rest (z 0) a metre away
    let effect = SphereEffect {
        origin: glam::Vec3::Z,
        mode: 0,
        extend: 1,
        range: [0.0, 0.5, 1.0, 0.9],
        params: [0.0; 4],
    };
    let inv_vp = Mat4::from_scale(glam::Vec3::new(0.1, 0.1, 1.0));
    let halton = |mut i: u32, base: u32| {
        let (mut f, mut r) = (1.0, 0.0);
        while i > 0 {
            f /= base as f32;
            r += f * (i % base) as f32;
            i /= base;
        }
        r - 0.5
    };
    let mut spheres = Spheres::new(&device, format);
    spheres.steady_enabled = true;
    // the red of each pixel: 255 bare, 0 hidden
    let mut frame = |index: u32, shift: f32, steadied: bool| -> Vec<u8> {
        let jitter = glam::Vec2::new(halton(index % 32 + 1, 2), -halton(index % 32 + 1, 3));
        queue.write_buffer(&uniform, 0, bytemuck::cast_slice(&[jitter.x, jitter.y, shift, 0.0]));
        let source = spheres.prepare(&device, (SIZE, SIZE), format);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&depth_pipeline);
            pass.set_bind_group(0, &uniform_group, &[]);
            pass.draw(0..3, 0..1);
        }
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: source,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
        let steady = steadied.then(|| Steady {
            last: crate::label_depth::Steady {
                reproj: Mat4::IDENTITY,
                frame: u64::from(index),
                reset: false,
            },
            motion: None,
            jitter,
        });
        spheres.encode(
            &device,
            &queue,
            &mut encoder,
            &depth,
            inv_vp,
            (SIZE, SIZE),
            &[effect],
            &out,
            steady.as_ref(),
        );
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(SIZE * 4),
                    rows_per_image: Some(SIZE),
                },
            },
            output.size(),
        );
        queue.submit([encoder.finish()]);
        readback.map_async(wgpu::MapMode::Read, .., |result| result.expect("RLVa readback"));
        device.poll(wgpu::PollType::wait_indefinitely()).expect("GPU completion");
        let bytes = readback.get_mapped_range(..).expect("mapped pixels");
        let red = bytes[..(SIZE * SIZE * 4) as usize]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[0])
            .collect();
        drop(bytes);
        readback.unmap();
        red
    };
    let mut change = |steadied: bool| -> f32 {
        let (mut last, mut sum) = (Vec::new(), 0u64);
        for index in 0..160 {
            let now = frame(index, 0.0, steadied);
            if index >= 128 {
                sum += now
                    .iter()
                    .zip(&last)
                    .map(|(a, b): (&u8, &u8)| u64::from(a.abs_diff(*b)))
                    .sum::<u64>();
            }
            last = now;
        }
        sum as f32 / (32 * SIZE * SIZE) as f32
    };
    let (own, steadied) = (change(false), change(true));
    assert!(own > 2.0, "the scene shimmers without the history: {own}");
    assert!(steadied < own / 10.0, "{steadied} against {own} without the history");

    let before = frame(160, 0.0, true);
    let after = frame(161, -40.0, true);
    let bare = before.iter().filter(|red| **red > 200).count();
    assert!(bare > 500, "the near part was bare: {bare} pixels");
    let seen = after.iter().max().copied().unwrap_or(0);
    assert!(seen <= 1, "what the near part uncovers is hidden at once: {seen}");
}
