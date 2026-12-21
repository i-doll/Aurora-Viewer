// DLSS frame generation's world labels (dlss_fg.rs `Labels`), drawn apart
// with their alpha, premultiplied, laid over the window's image.

@group(0) @binding(0) var labels: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(labels, vec2<i32>(p.xy), 0);
}
