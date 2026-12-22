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

// Port of deferred/rlvF.glsl (LGPL 2.1): sphere blend, separable Gaussian
// blur, variable Gaussian blur, chromatic aberration and pixelation.
struct Params {
    inv_vp: mat4x4<f32>,
    origin: vec4<f32>,
    range: vec4<f32>, // minimum value/distance, maximum value/distance
    effect: vec4<f32>,
    mode: vec4<u32>, // effect, extension bits, blur axis, 1: read `steadied`
    screen: vec4<f32>,
    // this frame's clip space, without the jitter, to the last frame's
    reproj: mat4x4<f32>,
    // where the jitter moved the image, in pixels of the depth, y down;
    // 1: no history; 1: the motion vectors move the history
    steady: vec4<f32>,
};
@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var depth: texture_depth_2d;
@group(0) @binding(2) var linear_sampler: sampler;
@group(0) @binding(3) var<uniform> p: Params;
// `fs_strength`'s output, at the size of the scene
@group(0) @binding(4) var steadied: texture_2d<f32>;
// zw: each depth texel's screen motion since the last frame in uv, without
// the jitter; 0 where nothing wrote one (taa.wgsl `motion_tex`)
@group(0) @binding(5) var motion_tex: texture_2d<f32>;
// the last frame's `steadied`
@group(0) @binding(6) var history: texture_2d<f32>;

struct Vertex { @builtin(position) position: vec4<f32>, @location(0) uv: vec2<f32> };
@vertex fn vs_main(@builtin(vertex_index) i: u32) -> Vertex {
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Vertex;
    out.position = vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
    out.uv = vec2<f32>(xy.x, 1.0 - xy.y);
    return out;
}
fn color(uv: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(scene, linear_sampler, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0).rgb;
}
fn strength_at(uv: vec2<f32>, z: f32) -> f32 {
    let h = p.inv_vp * vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), z, 1.0);
    let world = h.xyz / select(0.000001, h.w, abs(h.w) > 0.000001);
    let distance = length(world - p.origin.xyz);
    let min_d = p.range.y;
    let max_d = max(p.range.w, min_d);
    let t = select(1.0, (distance - min_d) / max(0.000001, max_d - min_d), max_d > min_d);
    var strength = mix(p.range.x, p.range.z, t);
    if distance < min_d { strength = select(0.0, p.range.x, (p.mode.y & 2u) != 0u); }
    if distance > max_d { strength = select(0.0, p.range.z, (p.mode.y & 1u) != 0u); }
    return strength;
}

// How fast a sample's weight falls with the square of its distance to the
// pixel, in pixels of the scene (taa.wgsl `SAMPLE_FALLOFF`).
const SAMPLE_FALLOFF: f32 = 2.29;
// The weights of samples one pixel apart add up to this (pi / the falloff).
const FULL_WEIGHT: f32 = 1.37;
const CURRENT_SHARE: f32 = 0.1;
// taa.wgsl `STILL_SIGMA`: the reach past the neighbours' own range that
// keeps a hair thinner than a depth texel on the frames that miss it.
const STILL_SIGMA: f32 = 3.0;

// The strength at each pixel of the scene, accumulated over the frames as
// the scene's own edges are. The depth is jittered and, under an upscaler,
// smaller than the scene: one texel of it per pixel made the sphere's edge
// jump around hair and leaves that the upscaler shows still. The history is
// held in the range of the depth around the pixel in this frame, so what
// comes out from behind an avatar is covered at once.
@fragment fn fs_strength(in: Vertex) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(depth));
    let texels = vec2<f32>(size);
    let at = in.uv * texels;
    // the texel whose sample is the nearest to the pixel
    let middle = vec2<i32>(floor(at + p.steady.xy));
    let scale = p.screen.xy / texels;
    var low = 1e30;
    var high = -1e30;
    var sum = 0.0;
    var squares = 0.0;
    var near = 0.0;
    var weight = 0.0;
    var front = -1.0;
    var front_texel = middle;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let texel = clamp(middle + vec2<i32>(dx, dy), vec2<i32>(0), size - 1);
            let z = textureLoad(depth, texel, 0);
            let sampled = vec2<f32>(texel) + 0.5 - p.steady.xy;
            var s = strength_at(sampled / texels, z);
            // (the pixelation is on or off)
            if p.mode.x == 4u { s = select(0.0, 1.0, s > 0.0); }
            low = min(low, s);
            high = max(high, s);
            sum += s;
            squares += s * s;
            let d = (sampled - at) * scale;
            let w = exp(-SAMPLE_FALLOFF * dot(d, d));
            near += s * w;
            weight += w;
            // reverse-Z: the larger is the nearer
            if z > front {
                front = z;
                front_texel = texel;
            }
        }
    }
    let now = near / weight;
    if p.steady.z > 0.5 { return vec4<f32>(now); }
    // an edge moves with what stands in front (FSR's dilated motion)
    var was = in.uv - textureLoad(motion_tex, front_texel, 0).zw;
    if p.steady.w < 0.5 || all(was == in.uv) {
        let uv = (vec2<f32>(front_texel) + 0.5 - p.steady.xy) / texels;
        let clip = p.reproj * vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), max(front, 1e-7), 1.0);
        if clip.w <= 0.0 { return vec4<f32>(now); }
        was = in.uv + clip.xy / clip.w * vec2<f32>(0.5, -0.5) + 0.5 - uv;
    }
    if any(was < vec2<f32>(0.0)) || any(was > vec2<f32>(1.0)) { return vec4<f32>(now); }
    let mean = sum / 9.0;
    let spread = sqrt(max(squares / 9.0 - mean * mean, 0.0));
    let moved = length((was - in.uv) * texels);
    let reach = spread * STILL_SIGMA * (1.0 - clamp(moved * 2.0, 0.0, 1.0));
    let kept = clamp(
        textureSampleLevel(history, linear_sampler, was, 0.0).r,
        min(low, mean - reach),
        max(high, mean + reach),
    );
    // a frame whose samples all fell far from this pixel says little of it
    return vec4<f32>(mix(kept, now, CURRENT_SHARE * min(weight / FULL_WEIGHT, 1.0)));
}

@fragment fn fs_main(in: Vertex) -> @location(0) vec4<f32> {
    var strength: f32;
    if p.mode.w == 1u {
        strength = textureLoad(steadied, vec2<i32>(in.position.xy), 0).r;
    } else {
        let size = vec2<i32>(textureDimensions(depth));
        let pixel = clamp(vec2<i32>(in.position.xy * vec2<f32>(size) / p.screen.xy), vec2<i32>(0), size - 1);
        strength = strength_at(in.uv, textureLoad(depth, pixel, 0));
    }
    let original = color(in.uv);
    var result = original;
    let direction = select(vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0), p.mode.z == 1u) / p.screen.xy;
    switch p.mode.x {
        case 0u: { result = mix(original, p.effect.rgb, strength); }
        case 1u: {
            let delta = direction * strength;
            result = original * 0.1964825501511404;
            result += (color(in.uv + delta * 1.411764705882353) + color(in.uv - delta * 1.411764705882353)) * 0.2969069646728344;
            result += (color(in.uv + delta * 3.2941176470588234) + color(in.uv - delta * 3.2941176470588234)) * 0.09447039785044732;
            result += (color(in.uv + delta * 5.176470588235294) + color(in.uv - delta * 5.176470588235294)) * 0.010381362401148057;
        }
        case 2u: {
            if strength > 0.0 {
                let sigma = max(strength, 0.0001);
                let step = exp(-0.5 / (sigma * sigma));
                var coefficient = 1.0;
                var next = step;
                var total = 1.0;
                result = original;
                // Bound hostile script workloads; a 256-pixel radius exceeds a
                // useful screen-space Gaussian kernel on supported displays.
                let radius = u32(clamp(floor(p.effect.x * 0.5), 0.0, 256.0));
                for (var i = 1u; i <= radius; i++) {
                    coefficient *= next;
                    next *= step * step;
                    let delta = f32(i) * direction;
                    result += (color(in.uv - delta) + color(in.uv + delta)) * coefficient;
                    total += 2.0 * coefficient;
                }
                result /= total;
            }
        }
        case 3u: {
            let drift = vec3<f32>(color(in.uv + p.effect.xy / p.screen.xy).r, original.g, color(in.uv + p.effect.zw / p.screen.xy).b);
            result = mix(original, drift, strength);
        }
        case 4u: {
            // the grid starts at the bottom-left corner, as GL's texture
            // coordinates there
            let block = max(vec2<f32>(1.0), round(p.effect.xy * sign(strength))) / p.screen.xy;
            let gl = vec2<f32>(in.uv.x, 1.0 - in.uv.y);
            let snapped = block * floor(gl / block);
            result = color(vec2<f32>(snapped.x, 1.0 - snapped.y));
            if p.mode.w == 1u { result = mix(original, result, strength); }
        }
        default: {}
    }
    return vec4<f32>(result, 1.0);
}
