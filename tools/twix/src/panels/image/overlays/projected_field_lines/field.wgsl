struct Uniforms {
    pixel_to_field: mat3x3f,
    origin: vec2f,
    scale: f32,
    segment_count: u32,
    half_size: vec2f,
    center_radius: f32,
    corner_radius: f32,
    segments: array<vec4f, 21>,
}

@group(0) @binding(0) var<uniform> u: Uniforms;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4f {
    let vertices = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
    return vec4f(vertices[index], 0, 1);
}

fn circle_distance(p: vec3f, center: vec2f, radius: f32) -> f32 {
    let delta = p.xy - center * p.z;
    let radial = length(delta);
    let r = radius * p.z;
    // Only use the local distance approximation near the arc.
    if radial == 0.0 || radial > 2.0 * r { return 1e20; }

    // Measure against the projected tangent, then refine it once near foreshortened tips.
    var normal = delta / radial;
    var distance = -1e20f;
    for (var i = 0; i < 2; i++) {
        let tangent = vec3f(normal, -dot(normal, center) - radius);
        let gradient = (tangent * u.pixel_to_field).xy;
        let slope = max(length(gradient), 1e-20);
        let step = dot(tangent, p) / slope;
        distance = max(distance, step);
        if i == 1 || step <= 0.0 || step > 2.0 * u.scale { break; }
        // Stop at the closest approach to the center so we don't jump across a thin ellipse.
        let ray = u.pixel_to_field * vec3f(gradient / slope, 0);
        let direction = ray.xy - center * ray.z;
        let closest = dot(delta, direction) / max(dot(direction, direction), 1e-20);
        normal = normalize(delta - direction * clamp(closest, 0.0, step));
    }
    return abs(distance);
}

@fragment
fn fs_main(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let scale = u.scale;
    let pixel = u.origin + position.xy * scale;
    var d = 1e20f;
    for (var i = 0u; i < u.segment_count; i++) {
        d = min(d, segment_distance(pixel, u.segments[i]));
    }

    let p = u.pixel_to_field * vec3f(pixel, 1);
    if p.z > 0.0 {
        d = min(d, circle_distance(p, vec2f(0), u.center_radius));
        if all(abs(p.xy) <= u.half_size * p.z) {
            let corner = select(-u.half_size, u.half_size, p.xy >= vec2f(0));
            d = min(d, circle_distance(p, corner, u.corner_radius));
        }
    }

    // Keep the line half-width at one screen pixel across zoom levels.
    let coverage = line_coverage(d, scale, scale);
    let alpha = coverage * (200.0 / 255.0);
    return vec4f(vec3f(80, 220, 255) / 255.0, 1) * alpha;
}
