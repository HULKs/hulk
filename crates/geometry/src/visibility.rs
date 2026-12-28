use linear_algebra::Point2;

use crate::{Distance, circle::Circle, line::Line2, line_segment::LineSegment};

/// Returns the parts of `target` visible from `origin`, in target order.
/// Segment endpoints may touch circles.
pub fn visible_segments<Frame: Copy>(
    origin: Point2<Frame>,
    target: LineSegment<Frame>,
    circles: &[Circle<Frame>],
) -> Vec<LineSegment<Frame>> {
    let line = Line2::from(target);
    if target.length_squared() == 0.0 || line.distance_to(origin) <= f32::EPSILON {
        return Vec::new();
    }

    let mut boundaries = vec![0.0, 1.0];
    for circle in circles {
        let Some(tangents) = circle.tangents_with_point(origin) else {
            return Vec::new();
        };
        for tangent in [tangents.0, tangents.1] {
            boundaries.push(target.projection_factor(line.intersection(&Line2::from(tangent))));
        }

        let center = target.projection_factor(circle.center);
        let closest = line.closest_point(circle.center);
        let half_chord_squared = circle.radius.powi(2) - (closest - circle.center).norm_squared();
        if half_chord_squared >= 0.0 {
            let offset = (half_chord_squared / target.length_squared()).sqrt();
            boundaries.extend([center - offset, center + offset]);
        }
    }
    boundaries.retain(|value| (0.0..=1.0).contains(value));
    boundaries.sort_unstable_by(f32::total_cmp);
    boundaries.dedup();

    let point_at = |factor| target.0 + (target.1 - target.0) * factor;
    let is_visible = |point| {
        circles
            .iter()
            .all(|circle| !circle.intersects_line_segment(&LineSegment(origin, point)))
    };
    let mut segments: Vec<LineSegment<Frame>> = Vec::new();
    // Visibility is constant between analytic boundaries, so one midpoint suffices.
    for pair in boundaries.windows(2) {
        if !is_visible(point_at((pair[0] + pair[1]) / 2.0)) {
            continue;
        }
        let start = point_at(pair[0]);
        let end = point_at(pair[1]);
        if let Some(previous) = segments.last_mut()
            && (previous.1 - start).norm_squared() == 0.0
            && is_visible(start)
        {
            previous.1 = end;
        } else {
            segments.push(LineSegment(start, end));
        }
    }
    segments
}

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;
    use coordinate_systems::Field;
    use linear_algebra::point;

    use super::*;

    #[test]
    fn visible_segments_follow_target_order_and_end_at_the_shadow() {
        let origin = point![0.0, 0.0];
        let target = LineSegment::<Field>(point![4.0, -2.0], point![4.0, 2.0]);
        for (center_x, half_width) in [(2.0, 2.0 / 3.75_f32.sqrt()), (4.3, 0.4)] {
            let circles = [Circle::new(point![center_x, 0.0], 0.5)];
            let lower = LineSegment(target.0, point![4.0, -half_width]);
            let upper = LineSegment(point![4.0, half_width], target.1);
            assert_relative_eq!(
                visible_segments(origin, target, &circles).as_slice(),
                [lower, upper].as_slice(),
                epsilon = 1e-6
            );
            assert_relative_eq!(
                visible_segments(origin, target.flip(), &circles).as_slice(),
                [upper.flip(), lower.flip()].as_slice(),
                epsilon = 1e-6
            );
        }
    }

    #[test]
    fn visibility_is_limited_to_the_segment_from_origin_to_target() {
        let origin = point![0.0, 0.0];
        let target = LineSegment::<Field>(point![4.0, -2.0], point![4.0, 2.0]);
        let outside = [
            Circle::new(point![-2.0, 0.0], 0.5),
            Circle::new(point![5.0, 0.0], 0.5),
        ];
        assert_eq!(visible_segments(origin, target, &outside), [target]);
        let overlapping = [
            Circle::new(point![2.0, -0.5], 0.75),
            Circle::new(point![2.0, 0.5], 0.75),
        ];
        assert!(visible_segments(origin, target, &overlapping).is_empty());
        assert!(visible_segments(origin, target, &[Circle::new(origin, 0.5)]).is_empty());
        assert!(visible_segments(target.0, target, &[]).is_empty());
        assert!(visible_segments(origin, LineSegment(target.0, target.0), &[]).is_empty());
    }
}
