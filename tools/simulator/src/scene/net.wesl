// Knotted goal net: coverage of the square mesh is computed per pixel, so it neither
// flickers up close nor vanishes far away.
@if(!PREPASS_PIPELINE)
import bevy_pbr::render::{
    forward_io::{FragmentOutput, VertexOutput},
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
};

/// Thickness of the twine relative to one mesh.
const TWINE: f32 = 0.065;

fn twine_coverage(p: vec2<f32>) -> f32 {
    let footprint = max(fwidth(p), vec2(1e-4));
    let to_line = abs(fract(p - 0.5) - 0.5);
    // Box-filter each family of twines over the pixel.
    let covered = clamp(
        (0.5 * TWINE - to_line) / footprint + 0.5,
        vec2(0.0),
        min(vec2(1.0), TWINE / footprint),
    );
    return mix(
        1.0 - (1.0 - covered.x) * (1.0 - covered.y),
        TWINE * (2.0 - TWINE),
        smoothstep(0.35, 0.9, max(footprint.x, footprint.y)),
    );
}

// Dither sub-texel strands in the fixed shadow map so the holes stay open.
@if(PREPASS_PIPELINE)
@fragment
fn fragment(in: bevy_pbr::prepass::io::VertexOutput) {
    let threshold = bevy_pbr::render::utils::interleaved_gradient_noise(in.position.xy, 0u);
    if twine_coverage(in.uv) <= threshold {
        discard;
    }
}

@else
@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    let coverage = twine_coverage(in.uv);
    if coverage < 0.01 {
        discard;
    }
    var pbr = pbr_input_from_standard_material(in, is_front);
    pbr.material.base_color.a = min(coverage * 1.15, 1.0);
    var out: FragmentOutput;
    out.color = main_pass_post_lighting_processing(pbr, apply_pbr_lighting(pbr));
    return out;
}
