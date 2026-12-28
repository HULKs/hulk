// Evening sky above the stadium and the city around it.
import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_view_bindings::{globals, view},
};
import super::noise::{hash21, value_noise};

// Direction of the evening glow.
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> sun: vec4<f32>;

fn clouds(direction: vec3<f32>) -> f32 {
    let p = direction.xz / (direction.y + 0.12) * 1.3 + globals.time * 0.004;
    let n = value_noise(p * vec2(0.8, 2.0)) * 0.55
        + value_noise(p * vec2(2.1, 4.6) + 11.0) * 0.28
        + value_noise(p * vec2(5.0, 9.0) + 5.0) * 0.17;
    return smoothstep(0.50, 0.82, n) * smoothstep(0.02, 0.16, direction.y);
}

fn sky(direction: vec3<f32>) -> vec3<f32> {
    let height = max(direction.y, 0.0);
    let toward_sun = max(dot(direction, sun.xyz), 0.0);
    let warmth = 0.35 + 0.65 * pow(toward_sun, 2.0);
    let horizon = mix(vec3(0.44, 0.42, 0.50), vec3(0.98, 0.50, 0.22), warmth);
    var color = mix(horizon, vec3(0.25, 0.33, 0.50), smoothstep(0.0, 0.24, height));
    color = mix(color, vec3(0.055, 0.115, 0.255), smoothstep(0.12, 0.85, height));
    color += vec3(1.0, 0.62, 0.30) * (0.45 * pow(toward_sun, 18.0) + 0.5 * pow(toward_sun, 240.0));
    let lit = mix(vec3(0.36, 0.33, 0.42), vec3(1.0, 0.60, 0.40), warmth);
    color = mix(color, lit, clouds(direction) * 0.62);
    return color + vec3(1.0, 0.86, 0.62) * smoothstep(0.99955, 0.99975, toward_sun) * 2.0;
}

/// Two rows of buildings with a few lit windows, as height above the horizon.
fn skyline(direction: vec3<f32>, base: vec3<f32>) -> vec3<f32> {
    if direction.y > 0.09 || direction.y < 0.0 {
        return base;
    }
    let azimuth = atan2(direction.z, direction.x);
    var color = base;
    for (var row = 0; row < 2; row++) {
        let density = 130.0 - 45.0 * f32(row);
        let x = azimuth * density + f32(row) * 31.7;
        let block = hash21(vec2(floor(x), 3.0 + f32(row)));
        let district = value_noise(vec2(azimuth * 5.0 + f32(row) * 9.0, 1.0));
        var top = 0.006 + 0.026 * district * (0.45 + 0.75 * block) - 0.004 * f32(row);
        // A few church spires, as Hamburg has.
        if block > 0.93 {
            top += 0.040 * max(0.0, 1.0 - abs(fract(x) - 0.5) * 5.0);
        }
        if direction.y < top {
            let haze = 0.62 - 0.22 * f32(row);
            color = mix(vec3(0.085, 0.085, 0.13), base, haze);
            let window = floor(vec2(x * 5.0, direction.y * 950.0));
            color += vec3(1.0, 0.72, 0.38) * 0.42 * step(0.90, hash21(window));
        }
    }
    return color;
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let direction = normalize(in.world_position.xyz - view.world_position.xyz);
    if direction.y > 0.0 {
        return vec4(skyline(direction, sky(direction)), 1.0);
    }
    // Parks and streets fade into the haze.
    let depth = view.world_position.y / max(-direction.y, 1e-3);
    let p = view.world_position.xz + direction.xz * depth;
    let land = mix(vec3(0.030, 0.045, 0.024), vec3(0.075, 0.070, 0.072), value_noise(p * 0.06));
    let haze = sky(normalize(vec3(direction.x, 0.004, direction.z)));
    return vec4(mix(land, haze, smoothstep(20.0, 500.0, depth)), 1.0);
}
