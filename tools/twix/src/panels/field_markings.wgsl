fn segment_distance(pixel: vec2f, segment: vec4f) -> f32 {
    let a = pixel - segment.xy;
    let b = pixel - segment.zw;
    let edge = segment.zw - segment.xy;
    if dot(a, edge) <= 0.0 { return length(a); }
    if dot(b, edge) >= 0.0 { return length(b); }

    // Measure from the closer endpoint: near-plane clipping can send the other far away.
    let offset = select(a, b, dot(b, b) < dot(a, a));
    return abs(dot(offset, vec2f(-edge.y, edge.x))) / length(edge);
}

fn line_coverage(distance: f32, half_width: f32, pixel_size: f32) -> f32 {
    return clamp(0.5 + (half_width - distance) / pixel_size, 0.0, min(1.0, 2.0 * half_width / pixel_size));
}
