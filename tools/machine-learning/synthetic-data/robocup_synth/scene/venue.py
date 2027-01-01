"""The fixed part of a draw, shared by placement and assembly."""

from copy import deepcopy
from dataclasses import dataclass

import numpy as np

from ..assets import Asset, Lookup
from ..fields import FIELDS, Field
from ..recipe import allocation_seed
from ..records import Frame, Prop
from .field import restyle
from .goals import choose
from .hall.floor import GROUND, Floor, rectangle
from .stadium import arrange


@dataclass(frozen=True)
class Venue:
    """The floor reserves goal boxes and scenery, leaving the pitch free.

    Treat the index as read-only. Each draw reserves its own actors on a copy.
    """

    field: Field
    goal: Asset
    props: tuple[Prop, ...]
    neighbours: tuple[tuple[float, float], ...]
    floor: Floor
    seats: tuple[dict, ...]
    hall: dict | None
    layout: dict
    lookup: Lookup

    def goal_bounds(self, end: int) -> tuple[np.ndarray, np.ndarray]:
        """Include the rear feet, both drapes and 2 cm for the woven cords."""
        bounds = np.array(self.goal.bounds) * [end, end, 1]
        bounds[:, 0] += end * (self.field.length - self.field.line_width) / 2
        return bounds.min(0) - 0.02, bounds.max(0) + 0.02


def build(frame: Frame, lookup: Lookup) -> Venue:
    """Resolve the split's furniture, then fit this condition's goals."""
    division, condition = frame.division, frame.condition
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
    for end in (-1, 1):
        low, high = venue.goal_bounds(end)
        venue.floor.take(rectangle(*low[:2], *high[:2]), f"goal_{end}")
    return venue
