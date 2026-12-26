// Spectators sway in their own rhythm and jump when their team scores. The roof
// disappears where it is seen from outside.
import bevy_pbr::render::{
    forward_io::{FragmentOutput, Vertex, VertexOutput, decompress_vertex},
    mesh_functions,
    mesh_view_bindings::{globals, view},
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    view_transformations::position_world_to_clip,
};

struct Crowd {
    // Celebration of the HULKs' and the opponents' fans.
    cheer: vec4<f32>,
    // Half extents and corner radius of the space that the stands enclose.
    bowl: vec4<f32>,
}
@group(constants::MATERIAL_BIND_GROUP) @binding(100) var<uniform> crowd: Crowd;

/// The direction in which the ranks rise at a point.
fn outward(point: vec3<f32>) -> vec2<f32> {
    return sign(point.xz) * max(abs(point.xz) - crowd.bowl.xy + crowd.bowl.z, vec2(0.0));
}

@vertex
fn vertex(compressed: Vertex) -> VertexOutput {
    let in = decompress_vertex(compressed, compressed.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(in.instance_index);
    var position = in.position;
    // Allegiance (HULKs, opponents, neutral) and a random phase. Building: -1, -2 for its shell.
    if in.uv.x >= 0.0 {
        let phase = in.uv.y * 6.2832;
        let joy = crowd.cheer[u32(in.uv.x)];
        let sway = sin(globals.time * (1.0 + in.uv.y) + phase);
        position.x += 0.02 * sway;
        position.y += 0.012 * sin(globals.time * 2.3 + phase * 3.0)
            + 0.34 * smoothstep(0.0, 0.4, joy) * abs(sin(globals.time * (4.2 + in.uv.y) + phase));
    }
    var out: VertexOutput;
    out.world_position = mesh_functions::mesh_position_local_to_world(world_from_local, vec4(position, 1.0));
    out.position = position_world_to_clip(out.world_position.xyz);
    out.world_normal = mesh_functions::mesh_normal_local_to_world(in.normal, in.instance_index);
    out.uv = in.uv;
    out.color = in.color;
    @if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = in.instance_index;
    return out;
}

@fragment
fn fragment(in: VertexOutput, @builtin(front_facing) is_front: bool) -> FragmentOutput {
    let sight = in.world_position.xyz - view.world_position;
    let from_outside = dot(sight.xz, outward(in.world_position.xyz)) < 0.0;
    // The roof with what it carries and spectators right at the camera would hide the pitch.
    if from_outside && (in.uv.x < -1.5 || (in.uv.x >= 0.0 && length(sight) < 2.5)) {
        discard;
    }
    let pbr = pbr_input_from_standard_material(in, is_front);
    var out: FragmentOutput;
    var color = apply_pbr_lighting(pbr);
    // Spectators a little further away frame the picture as silhouettes.
    if from_outside {
        color = vec4(color.rgb * mix(0.12, 1.0, smoothstep(5.0, 18.0, length(sight))), color.a);
    }
    out.color = main_pass_post_lighting_processing(pbr, color);
    return out;
}
