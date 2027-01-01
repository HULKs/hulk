// Turf, painted lines and the surroundings in one draw, plus the grass blades on the pitch.
// Blades reuse the ground's color, so lines continue on them. With distance, they thin out
// one by one while the others widen, and their shading approaches that of the ground.
import bevy_pbr::render::{
    forward_io::{FragmentOutput, Vertex, VertexOutput, decompress_vertex},
    mesh_functions,
    mesh_view_bindings::view,
    pbr_fragment::pbr_input_from_standard_material,
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    view_transformations::{frag_coord_to_ndc, position_world_to_clip},
};
import super::noise::value_noise;

const GRASS_COLOR: vec3<f32> = vec3(0.060, 0.162, 0.025);
const BLADE_HEIGHT: f32 = 0.022;
const BLADE_HALF_WIDTH: f32 = 0.00115;
const MOWER_BEND: f32 = 0.50;
/// Blades in every 2^level-th row and column remain where the others are gone.
const COARSEST_LEVEL: u32 = 3;
/// Size of a pixel on the pitch at which half the contrast between blades is left.
const DETAIL_PIXEL: f32 = 0.0045;
/// Added to the height along a blade to tell it from the ground, even where a pixel's
/// center lies next to the blade and its height is extrapolated.
const BLADE: f32 = 8.0;
/// Imprints fade out before the distance at which `press` in turf.rs drops them.
const PRESS_RADIUS: f32 = 8.0;
const MAX_PRESSED: u32 = 24u;

struct Imprint {
    center: vec2<f32>,
    inverse_radius_squared: f32,
    strength: f32,
}

struct Turf {
    // Half length, half width, line width.
    field: vec3<f32>,
    contact_count: u32,
    // Penalty area depth and half width, goal area depth and half width.
    areas: vec4<f32>,
    // Penalty mark distance and size, center circle radius, corner arc radius.
    marks: vec4<f32>,
    // Blade spacing or zero for flat grass, full-density distance, share of blades
    // needed when looking along the ground, distance at which they thin out faster.
    blades: vec4<f32>,
    // Stripe counts before the penalty area, before the goal area and inside it, plus target width.
    stripes: vec4<f32>,
    // Half extents and corner radius of the front of the ranks, then whether the stadium is hidden.
    bowl: vec4<f32>,
    // Live contacts first, then recovering imprints.
    pressed: array<Imprint, MAX_PRESSED>,
}
@group(constants::MATERIAL_BIND_GROUP) @binding(100) var<uniform> turf: Turf;
// Brightness, transverse slope, tuft noise and longitudinal slope.
@group(constants::MATERIAL_BIND_GROUP) @binding(101) var grass_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102) var grass_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(103) var thresholds: texture_2d<f32>;

/// Grass ends at a kerb, followed by a paved strip in front of the ranks.
const KERB: f32 = 0.85;

/// A ray has one paint coordinate, whichever part of a blade or gap it hits.
/// The perspective camera's far plane is at infinity, so z=0 yields a direction.
fn ground_hit(pixel: vec4<f32>) -> vec2<f32> {
    let ray = view.world_from_clip * vec4(frag_coord_to_ndc(pixel).xy, 0.0, 1.0);
    return view.world_position.xz + ray.xz * (view.world_position.y / max(-ray.y, 1e-5));
}

/// Fraction of a pixel covered by a stroke, even when narrower than one pixel.
fn stroke(d: f32, pixel: f32) -> f32 {
    let h = turf.field.z * 0.5;
    return saturate(0.5 + (h - d) / pixel) - saturate(0.5 + (-h - d) / pixel);
}

fn arc(p: vec2<f32>, radius: f32, dx: vec2<f32>, dy: vec2<f32>) -> f32 {
    let r = length(p);
    let n = p / max(r, 1e-5);
    let pixel = length(vec2(dot(n, dx), dot(n, dy)));
    return stroke(r - radius, max(pixel, 0.002));
}

/// Three sides of a goal or penalty area. The goal line closes the box.
fn area(q: vec2<f32>, size: vec2<f32>, pixel: vec2<f32>) -> f32 {
    let d = q - size;
    let end = saturate(vec2(0.5) + (0.5 * turf.field.z - d) / pixel);
    return max(stroke(d.x, pixel.x) * end.y, stroke(d.y, pixel.y) * end.x);
}

/// Filter across each stroke, never along it. This matters when looking downfield.
fn paint(p: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> f32 {
    let pixel = max(sqrt(dx * dx + dy * dy), vec2(0.002));
    let half = turf.field.xy;
    let q = abs(p);
    let goal = vec2(half.x - q.x, q.y);
    let inside = saturate(vec2(0.5) + (half - q + 0.5 * turf.field.z) / pixel);
    var c = area(q, half, pixel);
    c = max(c, stroke(q.x, pixel.x) * inside.y);
    c = max(c, arc(p, turf.marks.z, dx, dy));
    c = max(c, inside.x * max(area(goal, turf.areas.xy, pixel), area(goal, turf.areas.zw, pixel)));
    let mark = abs(goal - vec2(turf.marks.x, 0.0));
    let arm = 0.5 * (turf.marks.y + turf.field.z);
    let ends = saturate(vec2(0.5) + (arm - mark) / pixel);
    c = max(c, max(stroke(mark.x, pixel.x) * ends.y, stroke(mark.y, pixel.y) * ends.x));
    if turf.marks.w > 0.0 {
        c = max(c, arc(q - half, turf.marks.w, dx * sign(p), dy * sign(p)) * inside.x * inside.y);
    }
    return c;
}

/// Position across the mown stripes in stripe widths from the halfway line, and the local width.
/// Stripes start and end at the field lines, so a whole number is always the edge of a stripe.
fn stripe(x: f32) -> vec2<f32> {
    let penalty_line = turf.field.x - turf.areas.x;
    let goal_area_line = turf.field.x - turf.areas.z;
    let counts = turf.stripes;
    if x < penalty_line {
        let width = penalty_line / counts.x;
        return vec2(x / width, width);
    }
    if x < goal_area_line {
        let width = (goal_area_line - penalty_line) / counts.y;
        return vec2(counts.x + (x - penalty_line) / width, width);
    }
    if x < turf.field.x {
        let width = turf.areas.z / counts.z;
        return vec2(counts.x + counts.y + (x - goal_area_line) / width, width);
    }
    // Whole stripes also fill the grass between the goal line and the kerb.
    let verge = turf.bowl.x - KERB - turf.field.x;
    let width = verge / max(round(verge / counts.w), 1.0);
    return vec2(counts.x + counts.y + counts.z + (x - turf.field.x) / width, width);
}

/// Signed tilt along Z. The same mower pass bends the geometry and tilts
/// the mean surface normal seen once individual blades become subpixel.
fn mow(x: f32, pixel: f32) -> f32 {
    let band = stripe(abs(x));
    let phase = fract(0.5 * (sign(x) * band.x + 0.5));
    let edge = min(0.5, max(0.014, 0.5 * pixel) / band.y);
    return 2.0 * smoothstep(0.5 - edge, 0.5 + edge, 2.0 * abs(phase - 0.5)) - 1.0;
}

/// Sample the same stand of grass everywhere, then orient its folds in the
/// lighting calculation. A mower pass never changes the underlying pigment.
/// Blades are the fibers themselves and only share the larger tufts.
fn lawn(p: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, on_blade: bool) -> vec4<f32> {
    let tufts = textureSampleGrad(grass_texture, grass_sampler, p / 6.7, dx / 6.7, dy / 6.7);
    let slope = 0.55 * (tufts.ga - 0.5);
    if on_blade {
        return vec4(0.0, slope.x, tufts.b - 0.5, slope.y);
    }
    let scale = 1.0 / 0.8;
    let fibers = textureSampleGrad(grass_texture, grass_sampler, p * scale, dx * scale, dy * scale) - 0.5;
    return vec4(fibers.r + 0.1, slope.x + fibers.g, tufts.b - 0.5, slope.y + fibers.a);
}

/// Exposure along a blade, roughly zero on average when looking along the ground.
fn relief(along: f32, tint: f32) -> f32 {
    return (along - 0.52) * 0.85 + (tint - 0.5) * 0.46;
}

/// A ball or boot blocks light from the sky and the surrounding floodlights.
fn contact_shadow(p: vec2<f32>) -> f32 {
    var shade = 0.0;
    for (var i = 0u; i < turf.contact_count; i++) {
        let press = turf.pressed[i];
        let d = p - press.center;
        let reach = saturate(1.0 - dot(d, d) * press.inverse_radius_squared);
        shade = max(shade, reach * reach * press.strength);
    }
    return shade;
}

/// Distance to the front wall of the ranks; positive on the side of the pitch.
fn wall_distance(p: vec2<f32>) -> f32 {
    let q = abs(p) - turf.bowl.xy + turf.bowl.z;
    return turf.bowl.z - length(max(q, vec2(0.0))) - min(max(q.x, q.y), 0.0);
}

/// Kerb and pavement along the wall, then the park outside the stadium.
fn surroundings_color(p: vec2<f32>, wall: f32, footprint: f32) -> vec3<f32> {
    let grain = value_noise(p * 0.45) * 0.4 + value_noise(p * 3.1) * 0.3
        + mix(0.5, value_noise(p * 41.0), clamp(1.0 - footprint * 30.0, 0.0, 1.0)) * 0.3;
    let soft = max(footprint, 0.004);
    let kerb = smoothstep(KERB - 0.12 - soft, KERB - 0.12 + soft, wall);
    // The wall keeps light from the ground at its foot.
    let shadow = 1.0 - 0.55 * exp(-max(wall, 0.0) * 5.0);
    let pavement = mix(vec3(0.105, 0.107, 0.112), vec3(0.30, 0.30, 0.29), kerb) * (0.7 + 0.6 * grain) * shadow;
    let edge = -wall + 5.0 * value_noise(p * 0.12);
    let park = mix(vec3(0.030, 0.060, 0.018), vec3(0.070, 0.085, 0.030), value_noise(p * 0.21))
        * (0.7 + 0.6 * grain);
    return mix(pavement, park, smoothstep(15.0, 16.0, edge));
}

/// Mix a world-cell index into four pairs of random numbers, stable as we move.
fn scatter(cell: vec2<i32>) -> vec4<u32> {
    let seed = bitcast<u32>(cell.x) * 0x9e3779b9u + bitcast<u32>(cell.y) * 0x85ebca6bu;
    var h = seed + vec4<u32>(0u, 0x68bc21ebu, 0x02e5be93u, 0x967a889bu);
    h = (h ^ (h >> vec4<u32>(16u))) * 0x7feb352du;
    h = (h ^ (h >> vec4<u32>(15u))) * 0x846ca68bu;
    return h ^ (h >> vec4<u32>(16u));
}

/// Look up the blade in the coarsest grid it belongs to, even on a finer mesh.
fn vanishing(cell: vec2<i32>, level: u32) -> f32 {
    let mask = vec2<i32>(textureDimensions(thresholds)) - 1;
    let index = (cell >> vec2<u32>(level)) & mask;
    return textureLoad(thresholds, index, 0).x / f32(1u << (2u * level));
}

/// The fraction of blades drawn at some distance, above 1 where all of them are.
/// `density` in turf.rs does the same.
fn density(range: f32) -> f32 {
    let steepness = view.world_position.y / range;
    let sparse = range / turf.blades.w;
    return turf.blades.y / range * mix(turf.blades.z, 1.0, steepness) / (1.0 + sparse * sparse);
}

/// How much single blades stand out from the turf around them.
fn detail_at(range: f32) -> f32 {
    let ratio = range * 2.0 / (view.clip_from_view[1][1] * view.viewport.w * DETAIL_PIXEL);
    return 1.0 / (1.0 + ratio * ratio);
}

/// Only bending fades with distance. Live contacts still cast shadows.
fn press_at(range: f32) -> f32 {
    return 1.0 - smoothstep(0.6 * PRESS_RADIUS, PRESS_RADIUS, range);
}

@vertex
fn vertex(compressed: Vertex) -> VertexOutput {
    let in = decompress_vertex(compressed, compressed.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(in.instance_index);
    var out: VertexOutput;
    out.world_normal = vec3(0.0, 1.0, 0.0);
    out.uv = in.uv;
    var world = mesh_functions::mesh_position_local_to_world(world_from_local, vec4(in.position, 1.0)).xyz;
    // Negative UV.y marks the plane. On a blade, it is the height.
    if in.uv.y >= 0.0 {
        let t = in.uv.y;
        let cell = vec2<i32>(round(world.xz / turf.blades.x));
        let level = min(countTrailingZeros(u32(cell.x | cell.y)), COARSEST_LEVEL);
        let seed = scatter(cell);
        let random = vec4<f32>(seed & vec4<u32>(65535u)) / 65536.0;
        let shape = vec4<f32>(seed >> vec4<u32>(16u)) / 65536.0;
        // Blades that remain in the distance are spread as evenly as they are sparse.
        let jitter = 1.3 * (vec2(random.y, shape.x) - 0.5) * f32(1u << level);
        let root = (vec2<f32>(cell) + jitter) * turf.blades.x;
        let range = distance(vec3(root.x, 0.0, root.y), view.world_position);
        let limit = vanishing(cell, level);
        let grown = smoothstep(limit, 1.3 * limit, density(range));
        if grown < 0.01 || wall_distance(root) < KERB + 0.02 {
            out.position = vec4(0.0, 0.0, 0.0, 1.0);
            return out;
        }
        let angle = 6.2831853 * shape.w;
        let facing = vec2(cos(angle), sin(angle));
        var height = BLADE_HEIGHT * (0.75 + 0.50 * random.w) * sqrt(grown);
        let lean = mow(root.x, 0.0) * MOWER_BEND;
        var bend = vec2(0.42 * (value_noise(root * 11.0) - 0.5), lean * (0.7 + 0.6 * shape.y))
            + (0.35 + 0.53 * random.x) * facing;
        let near = press_at(range);
        for (var i = 0u; near > 0.0 && i < MAX_PRESSED; i++) {
            let press = turf.pressed[i];
            if press.strength == 0.0 {
                break;
            }
            let away = root - press.center;
            let d2 = dot(away, away);
            let normalized = d2 * press.inverse_radius_squared;
            if normalized < 1.0 {
                let flatten = near * (1.0 - smoothstep(0.3, 1.0, sqrt(normalized))) * press.strength;
                bend = mix(bend, away * inverseSqrt(max(1e-5, d2)) * 1.1, flatten);
                height *= 1.0 - 0.6 * flatten;
            }
        }
        let across = vec2(-facing.y, facing.x);
        // Keep about the same width on screen, filling the space of the missing blades.
        let spread = pow(max(range / turf.blades.y, 1.0), 0.95);
        let width = BLADE_HALF_WIDTH * (0.76 + shape.z * 0.48) * spread * grown;
        let point = root + across * (width * in.uv.x) + bend * height * t * mix(0.12, 1.0, t);
        world = vec3(point.x, height * t * (1.0 - 0.29 * dot(bend, bend) * t), point.y);
        // The blade curves forward with a slight fold down its length.
        let slope = -bend * (1.55 - 0.94 * t) + across * (in.uv.x * 0.65);
        out.world_normal = vec3(slope.x, 1.0, slope.y);
        out.uv = vec2(random.z, BLADE + t);
    }
    out.world_position = vec4(world, 1.0);
    out.position = position_world_to_clip(world);
    @if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = in.instance_index;
    return out;
}

@fragment
fn fragment(in: VertexOutput) -> FragmentOutput {
    var pbr = pbr_input_from_standard_material(in, true);
    let p = ground_hit(in.position);
    let dx = dpdx(p);
    let dy = dpdy(p);
    // At the horizon adjacent rays can diverge by hundreds of metres.
    // Keep the edge filter from bleeding lit turf into the plain backdrop.
    let footprint = min(max(length(dx), length(dy)), KERB);
    let wall = wall_distance(p);
    let on_turf = smoothstep(KERB - footprint, KERB + footprint, wall);
    let stadium_hidden = turf.bowl.w > 0.0;
    let plain = pbr.material.base_color.rgb;
    var out: FragmentOutput;
    if stadium_hidden && on_turf == 0.0 {
        out.color = vec4(plain, 1.0);
        return out;
    }
    var color = vec3(0.0);
    var contact = 0.0;
    var roughness = 0.78;
    var reflectance = 0.35;
    if on_turf > 0.0 {
        let range = distance(in.world_position.xyz, view.world_position);
        let lean = mow(p.x, length(vec2(dx.x, dy.x)));
        let on_blade = in.uv.y > 0.5 * BLADE;
        let along = saturate(in.uv.y - BLADE);
        // Blades and the thatch between them approach the same mean, so that neither
        // their number nor their size affects how bright the pitch is.
        let detail = select(0.0, detail_at(range), turf.blades.x > 0.0);
        let tile = lawn(p, dx, dy, on_blade);
        let comb = vec2(0.0, -lean * MOWER_BEND * (1.0 + 0.6 * tile.z));
        var tilt = comb + tile.yw * vec2(1.0, lean);
        var fiber = tile.x * 1.24 - 0.10 * detail;
        var edge = tile.yw * 0.008;
        var worn = 1.0;
        if on_blade {
            tilt = mix(tilt, 0.65 * clamp(in.world_normal.xz, vec2(-1.4), vec2(1.4)) + 0.85 * comb, detail);
            // From above, more of the dark lower parts shows. Make up for it.
            fiber = (relief(along, in.uv.x) + 0.045 + 0.28 * pbr.V.y) * detail;
            // A few millimetres of variation per leaf break up the paint edge.
            // Keep it anchored to the ground even when looking along the grass.
            edge = vec2(in.uv.x - 0.5) * 0.005;
            worn = 1.0 - 0.2 * detail * (1.0 - along);
        }
        let coverage = paint(p + edge, dx, dy) * worn;
        // Chalk collects on the tips but preserves the smaller folds.
        let slope = (tilt - 0.72 * coverage * comb) * on_turf;
        pbr.N = normalize(vec3(slope.x, 1.0, slope.y));
        // Bias the shadow map along the pitch, independent of the local fold.
        pbr.world_normal = vec3(0.0, 1.0, 0.0);

        let exposed = saturate(0.5 + fiber);
        contact = contact_shadow(in.world_position.xz);
        let occlusion = 0.30 + 0.65 * exposed;
        pbr.diffuse_occlusion *= occlusion;
        pbr.specular_occlusion *= occlusion * saturate(2.0 * dot(pbr.N, pbr.V));
        pbr.directional_shadow_factor *= 0.60 + 0.40 * exposed;
        // The exposed faces of fresh leaves are waxier than the deep thatch.
        roughness = mix(0.78 - 0.30 * exposed, 0.78, coverage);
        reflectance = mix(0.20 + 0.20 * exposed, 0.21, coverage);

        color = GRASS_COLOR * (1.0 + 0.52 * fiber + 0.96 * tile.z);
        color.r *= 1.0 + 0.28 * fiber;
        let chalk = vec3(0.72, 0.74, 0.70) * (1.0 + 0.34 * fiber + 0.12 * tile.z);
        color = mix(color, chalk, coverage);
    }
    if !stadium_hidden && on_turf < 1.0 {
        color = mix(surroundings_color(p, wall, footprint), color, on_turf);
    }
    pbr.material.base_color = vec4(color, 1.0);
    pbr.material.perceptual_roughness = mix(0.78, roughness, on_turf);
    pbr.material.reflectance = vec3(mix(0.35, reflectance, on_turf));
    // The park outside the stadium fades into the haze at the horizon.
    let haze = smoothstep(25.0, 140.0, length(p)) * step(wall, 0.0);
    // The directional shadow factor only affects lights with a shadow map.
    // Close to the ground the object also screens the three fill lights.
    let surface = apply_pbr_lighting(pbr).rgb * (1.0 - 0.82 * contact);
    let lit = mix(surface, vec3(0.52, 0.38, 0.36), haze);
    out.color = main_pass_post_lighting_processing(pbr, vec4(lit, 1.0));
    if stadium_hidden {
        out.color = mix(vec4(plain, 1.0), out.color, on_turf);
    }
    return out;
}
