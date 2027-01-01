"""Pitch dimensions in metres. Shared with the offline asset builders."""

from dataclasses import dataclass, replace
from typing import Literal

PAINT_HEIGHT = 0.001  # Separate coplanar turf and paint in the rasterizer.


@dataclass(frozen=True)
class Field:
    """Lengths include the full stroke. Goal dimensions are clear openings."""

    length: float
    width: float
    goal_area_width: float
    penalty_area_length: float
    penalty_area_width: float
    penalty_distance: float
    center_diameter: float
    corner_radius: float
    line_width: float
    mark_diameter: float
    goal_width: float
    goal_height: float
    goal_depth: float
    ball_radius: float
    goal_area_length: float = 1.0
    post_diameter: float = 0.10
    border: float = 1.0
    mark_shape: Literal["disc", "cross"] = "disc"
    mark_stroke: float = 0.0
    mark_angle: float = 0.0

    @property
    def extent(self) -> tuple[float, float]:
        """Reserve half the pitch plus turf borders and goal backs."""
        rear = max(self.border, self.goal_depth + self.post_diameter)
        return self.length / 2 + rear, self.width / 2 + self.border

    def restroke(self, width: float) -> "Field":
        """Widen around the same axes, keeping the carpet edge fixed."""
        grow = width - self.line_width
        return replace(
            self,
            line_width=width,
            length=self.length + grow,
            width=self.width + grow,
            goal_area_length=self.goal_area_length + grow,
            goal_area_width=self.goal_area_width + grow,
            penalty_area_length=self.penalty_area_length + grow,
            penalty_area_width=self.penalty_area_width + grow,
            penalty_distance=self.penalty_distance + grow / 2,
            center_diameter=self.center_diameter + grow,
            border=self.border - grow / 2,
        )

    def with_goal(self, post: float, depth: float) -> "Field":
        """Thinner posts increase the opening without moving the axes."""
        difference = self.post_diameter - post
        return replace(
            self,
            post_diameter=post,
            goal_width=self.goal_width + difference,
            goal_height=self.goal_height + difference / 2,
            goal_depth=depth,
        )


# Division order also defines the seed offsets for procedural draws.
FIELDS = {
    "small": Field(
        9, 6, 3, 2, 4, 1.5, 1.5, 0, 0.05, 0.10, 1.8, 1.2, 0.5, 0.075
    ),
    "medium": Field(
        14, 9, 4, 3, 6, 2, 3, 0.5, 0.05, 0.10, 2.4, 1.8, 0.7, 0.095
    ),
    "large": Field(22, 14, 5, 3.5, 7, 2.5, 4, 1, 0.12, 0.15, 3, 2, 1, 0.11),
}
