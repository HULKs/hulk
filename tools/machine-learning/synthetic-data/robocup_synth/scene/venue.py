"""The fixed part of a draw, shared by placement and assembly."""

from copy import deepcopy
from dataclasses import dataclass, replace

import numpy as np
import trimesh

from ..assets import Asset, Lookup
from ..captures.venue import Venue as Capture
from ..fields import FIELDS, Field
from ..recipe import Captured, allocation_seed
from ..records import Ball, Frame, Prop
from .field import restyle
from .goals import choose
from .hall.floor import GROUND, Floor, rectangle
from .stadium import arrange

GOAL_END = {
    name: end
    for end in (-1, 1)
    for name in (
        f"post_{end}_-1",
        f"post_{end}_1",
        f"crossbar_{end}",
        f"supports_{end}",
    )
}


@dataclass(frozen=True)
class Venue:
    """The floor reserves goal boxes and scenery, leaving the pitch free.

    Treat the index as read-only. Each draw reserves its own actors on a copy.
    """

    field: Field
    goal: Asset | None
    props: tuple[Prop, ...]
    neighbours: tuple[tuple[float, float], ...]
    floor: Floor
    seats: tuple[dict, ...]
    hall: dict | None
    layout: dict
    lookup: Lookup
    capture: Capture | None = None
    spec: Captured | None = None

    @classmethod
    def measured(cls, capture: Capture, lookup: Lookup) -> "Venue":
        """Reserve the measured goal boxes and low obstacles on the apron."""
        field = capture.manifest.field
        x, y = field.extent
        floor = Floor([-x, -y, x, y], margin=0)
        venue = cls(field, None, (), (), floor, (), None, {}, lookup, capture)
        for name, solid in capture.survey.solids.items():
            if name not in GOAL_END:
                xy = solid.vertices[:, :2]
                floor.take(rectangle(*xy.min(0), *xy.max(0)))
        venue.reserve_goals()
        return venue

    @property
    def goal_asset(self) -> Asset:
        if self.goal is None:
            message = "A surveyed goal has no authored mesh"
            raise ValueError(message)
        return self.goal

    def height_at(self, xy: np.ndarray) -> float:
        if self.capture:
            return float(self.capture.survey.height_at(xy))
        return 0.0

    def ball_clear(self, ball: Ball) -> bool:
        """Allow a ball inside the goal envelope, clear of the actual rails."""
        point = np.asarray(ball.position)
        radius = ball.radius
        if not self.floor.free(
            rectangle(*(point[:2] - radius), *(point[:2] + radius)),
            ignore=("goal_-1", "goal_1"),
        ):
            return False
        if self.capture:
            for solid in self.capture.survey.solids.values():
                vertices = solid.vertices
                if (
                    (point + radius < vertices.min(0))
                    | (point - radius > vertices.max(0))
                ).any():
                    continue
                triangles = vertices[solid.faces]
                closest = trimesh.triangles.closest_point(
                    triangles, np.broadcast_to(point, (len(triangles), 3))
                )
                if (np.linalg.norm(closest - point, axis=1) < radius).any():
                    return False
        return True

    def blockers(self) -> np.ndarray:
        boxes = [self.goal_bounds(end) for end in (-1, 1)]
        if self.capture:
            boxes.extend(
                (solid.vertices.min(0), solid.vertices.max(0))
                for name, solid in self.capture.survey.solids.items()
                if name not in GOAL_END
            )
        return np.array(boxes)

    def reserve_goals(self) -> None:
        for end in (-1, 1):
            low, high = self.goal_bounds(end)
            self.floor.take(rectangle(*low[:2], *high[:2]), f"goal_{end}")

    def goal_bounds(self, end: int) -> tuple[np.ndarray, np.ndarray]:
        """Include the rear feet, both drapes and 2 cm for the woven cords."""
        if self.capture:
            pieces = [
                solid.vertices
                for name, solid in self.capture.survey.solids.items()
                if GOAL_END.get(name) == end
            ]
            if not pieces:
                message = f"Missing goal survey for end {end}"
                raise ValueError(message)
            bounds = np.vstack(pieces)
            return bounds.min(0) - 0.02, bounds.max(0) + 0.02
        bounds = np.array(self.goal_asset.bounds) * [end, end, 1]
        bounds[:, 0] += end * (self.field.length - self.field.line_width) / 2
        return bounds.min(0) - 0.02, bounds.max(0) + 0.02


def build(
    frame: Frame,
    lookup: Lookup,
    measured: tuple[Captured, Capture] | None = None,
) -> Venue:
    """Resolve the split's furniture, then fit this condition's goals."""
    division, condition = frame.division, frame.condition
    if measured:
        spec, capture = measured
        if (condition.venue, division, frame.split) != (
            "capture",
            spec.division,
            "train",
        ):
            raise ValueError(frame.name)
        return replace(Venue.measured(capture, lookup), spec=spec)
    if condition.venue == "capture":
        raise ValueError(frame.allocation)
    seed = allocation_seed(frame)
    layout = arrange(
        seed, division, frame.split, condition.layout, condition.venue, lookup
    )
    plan = layout["hall"]
    goal = lookup(f"goal_{choose(condition.seed).design}_{division}")
    dimensions = goal.measurements
    field = restyle(FIELDS[division], condition.seed).with_goal(
        dimensions["post"], dimensions["depth"]
    )
    # Empty board slots stay reserved, even when the bank has no sponsor.
    props = [
        Prop(p["id"], p["asset_id"], tuple(p["position"]), p["yaw"])
        for p in layout["instances"]
        if p["kind"] != "board" or "print" in p
    ]
    props.extend(
        Prop(f"surround/dressing_{i}", name, (x, y, GROUND), yaw)
        for i, (name, x, y, yaw) in enumerate(plan["dressing"])
    )
    venue = Venue(
        field,
        goal,
        tuple(props),
        tuple((x, y) for x, y in plan["neighbours"]),
        deepcopy(layout["floor"]),
        tuple(layout["seats"]),
        plan if condition.venue == "convention-hall" else None,
        layout,
        lookup,
    )
    venue.reserve_goals()
    return venue
