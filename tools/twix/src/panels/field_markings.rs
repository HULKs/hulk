use std::f32::consts::{FRAC_PI_2, PI, TAU};

use coordinate_systems::Field;
use linear_algebra::{Point2, point};
use types::field_dimensions::{FieldDimensions, Half, Side};

const SIDES: [Side; 2] = [Side::Left, Side::Right];
const HALVES: [Half; 2] = [Half::Own, Half::Opponent];

pub(super) fn segments(d: &FieldDimensions) -> impl Iterator<Item = [Point2<Field>; 2]> + '_ {
    let halfway = SIDES.map(|side| d.t_crossing(side));
    let sidelines = SIDES.map(|side| HALVES.map(|half| d.corner(half, side)));
    std::iter::once(halfway)
        .chain(sidelines)
        .chain(HALVES.into_iter().flat_map(|half| half_segments(d, half)))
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

fn half_segments(d: &FieldDimensions, half: Half) -> impl Iterator<Item = [Point2<Field>; 2]> + '_ {
    let spot = d.penalty_spot(half);
    let radius = d.penalty_marker_size / 2.0;
    let across = [
        SIDES.map(|side| d.corner(half, side)),
        SIDES.map(|side| d.goal_box_corner(half, side)),
        SIDES.map(|side| d.penalty_box_corner(half, side)),
        [-radius, radius].map(|dx| point![spot.x() + dx, spot.y()]),
        [-radius, radius].map(|dy| point![spot.x(), spot.y() + dy]),
    ];
    let boxes = SIDES.into_iter().flat_map(move |side| {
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
    });
    across.into_iter().chain(boxes)
}
