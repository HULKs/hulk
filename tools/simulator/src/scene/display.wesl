import bevy_pbr::render::utils::interleaved_gradient_noise;
import bevy_render::color_operations::linear_to_srgb;
import bevy_sprite_render::mesh2d::vertex_output::VertexOutput;

@group(constants::MATERIAL_BIND_GROUP) @binding(0) var scene: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var filtering: sampler;

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    // Sampling the sRGB scene decodes it to linear light. The overlay camera
    // blends in sRGB, so encode after filtering and before dithering.
    let color = textureSample(scene, filtering, in.uv);
    // Dither in screen space as egui does to avoid banding in the stands and sky.
    let noise = interleaved_gradient_noise(in.position.xy, 0u) - 0.5;
    return vec4(linear_to_srgb(color.rgb) + noise * (0.95 / 255.0), color.a);
}
