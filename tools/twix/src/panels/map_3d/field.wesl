import bevy_pbr::render::{
    forward_io::{VertexOutput, FragmentOutput},
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
};

struct Field {
    half_size: vec2f,
    center_radius: f32,
    corner_radius: f32,
    goal_post: vec2f,
    post_radius: f32,
    half_width: f32,
    segments: array<vec4f, 21>,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> field: Field;

fn markings(pixel: vec2f) -> f32 {
    // Differentiate before folding distances so centerlines retain their pixel width.
    let size = max(fwidth(pixel), vec2f(1e-6));
    let center = length(pixel);
    let corner = field.half_size - abs(pixel);
    let radius = length(corner);
    let corner_size = max(fwidth(radius), 1e-6);
    let center_size = max(fwidth(center), 1e-6);
    var coverage = 0.0;
    if field.center_radius > 0.0 {
        coverage = line_coverage(abs(center - field.center_radius), field.half_width, center_size);
    }
    if all(corner >= vec2f(0.0)) && field.corner_radius > 0.0 {
        coverage = max(coverage, line_coverage(abs(radius - field.corner_radius), field.half_width, corner_size));
    }

    for (var i = 0u; i < 21u; i++) {
        let segment = field.segments[i];
        let width = select(size.y, size.x, segment.x == segment.z);
        coverage = max(coverage, line_coverage(segment_distance(pixel, segment), field.half_width, width));
    }

    let post = length(abs(pixel) - field.goal_post);
    return max(coverage, line_coverage(post, field.post_radius, max(size.x, size.y)));
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    let pixel = vec2f(in.world_position.x, -in.world_position.z);
    let pbr = pbr_input_from_standard_material(in, is_front);
    let grass = main_pass_post_lighting_processing(pbr, apply_pbr_lighting(pbr));
    var out: FragmentOutput;
    out.color = mix(grass, vec4f(1.0), markings(pixel));
    return out;
}
