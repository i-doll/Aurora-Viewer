// DLSS frame generation's shown frame (dlss_fg.rs): the interface of the
// real frame over the frame NGX generated without it. A pixel the rest of
// the interface drew on differs between the frame as shown and the frame
// after the world's labels (the others are the same image, copied twice);
// it takes the real frame's pixel. Elsewhere the labels, drawn apart with
// their alpha (dlss_fg.rs `Labels`), lie over the generated pixel, as they
// lay over the real one.

@group(0) @binding(0) var shown: texture_2d<f32>;
@group(0) @binding(1) var labeled: texture_2d<f32>;
@group(0) @binding(2) var between: texture_2d<f32>;
@group(0) @binding(3) var labels: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(p.xy);
    let real = textureLoad(shown, at, 0);
    if any(real.rgb != textureLoad(labeled, at, 0).rgb) {
        return real;
    }
    let label = textureLoad(labels, at, 0);
    return vec4<f32>(label.rgb + (1.0 - label.a) * textureLoad(between, at, 0).rgb, real.a);
}
