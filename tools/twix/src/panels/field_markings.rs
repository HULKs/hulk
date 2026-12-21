use std::f32::consts::{FRAC_PI_2, PI, TAU};

use coordinate_systems::Field;
use linear_algebra::{Point2, point};
use types::field_dimensions::{FieldDimensions, Half, Side};

pub(super) fn segments(d: &FieldDimensions) -> impl Iterator<Item = [Point2<Field>; 2]> + '_ {
    let across_halves = [
        [d.t_crossing(Side::Left), d.t_crossing(Side::Right)],
        [
            d.corner(Half::Own, Side::Left),
            d.corner(Half::Opponent, Side::Left),
        ],
        [
            d.corner(Half::Own, Side::Right),
            d.corner(Half::Opponent, Side::Right),
        ],
    ];
    let halves = [Half::Own, Half::Opponent]
        .into_iter()
        .flat_map(move |half| {
            let boxes = [Side::Left, Side::Right]
                .into_iter()
                .flat_map(move |side| box_segments(d, half, side));
            half_segments(d, half).into_iter().chain(boxes)
        });
    across_halves.into_iter().chain(halves)
}

pub(super) fn arcs(
    d: &FieldDimensions,
) -> impl Iterator<Item = (Point2<Field>, f32, f32, f32)> + '_ {
    let corner = |half, side, start| {
        (
            d.corner(half, side),
            d.corner_arc_radius,
            start,
            start + FRAC_PI_2,
        )
    };
    [
        (d.center(), d.center_circle_diameter / 2.0, 0.0, TAU),
        corner(Half::Own, Side::Left, -FRAC_PI_2),
        corner(Half::Own, Side::Right, 0.0),
        corner(Half::Opponent, Side::Left, PI),
        corner(Half::Opponent, Side::Right, FRAC_PI_2),
    ]
    .into_iter()
}

fn half_segments(d: &FieldDimensions, half: Half) -> [[Point2<Field>; 2]; 5] {
    let spot = d.penalty_spot(half);
    let radius = d.penalty_marker_size / 2.0;
    [
        [d.corner(half, Side::Left), d.corner(half, Side::Right)],
        [
            d.goal_box_corner(half, Side::Left),
            d.goal_box_corner(half, Side::Right),
        ],
        [
            d.penalty_box_corner(half, Side::Left),
            d.penalty_box_corner(half, Side::Right),
        ],
        [
            point![spot.x() - radius, spot.y()],
            point![spot.x() + radius, spot.y()],
        ],
        [
            point![spot.x(), spot.y() - radius],
            point![spot.x(), spot.y() + radius],
        ],
    ]
}

fn box_segments(d: &FieldDimensions, half: Half, side: Side) -> [[Point2<Field>; 2]; 2] {
    [
        [
            d.goal_box_corner(half, side),
            d.goal_box_goal_line_intersection(half, side),
        ],
        [
            d.penalty_box_corner(half, side),
            d.penalty_box_goal_line_intersection(half, side),
        ],
    ]
}
