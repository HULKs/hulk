import bevy_render::color_operations::linear_to_srgb;

// bevy_egui passes the screen transform, texture and premultiplied sRGBA vertices.
@group(0) @binding(0) var<uniform> transform: vec4<f32>;
@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var filtering: sampler;

struct Vertex {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs_main(@location(0) pos: vec2<f32>, @location(1) uv: vec2<f32>, @location(2) color: vec4<f32>) -> Vertex {
    return Vertex(vec4(pos * transform.xy + transform.zw, 0.0, 1.0), uv, color);
}

@fragment
fn fs_main(in: Vertex) -> @location(0) vec4<f32> {
    // Restore the texture's sRGB channels for egui compositing. Filtering
    // white glyphs in linear light can raise RGB above their alpha coverage.
    let texel = textureSample(atlas, filtering, in.uv);
    let rgb = min(linear_to_srgb(texel.rgb), vec3(texel.a));
    return in.color * vec4(rgb, texel.a);
}
