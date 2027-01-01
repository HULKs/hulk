"""Frame inputs in image-edge coordinates and metres of optical depth."""

from dataclasses import dataclass
from functools import cached_property

import cv2
import numpy as np

from ..camera import Camera
from ..records import Part


def region(box: list, pad: int = 0) -> tuple[slice, slice]:
    x, y, u, v = box
    return np.s_[
        max(0, int(y) - pad) : int(np.ceil(v)) + pad,
        max(0, int(x) - pad) : int(np.ceil(u)) + pad,
    ]


def patch(pixel: np.ndarray, radius: int = 1) -> tuple[slice, slice]:
    x, y = pixel.astype(int)
    return np.s_[
        max(0, y - radius) : y + radius + 1, max(0, x - radius) : x + radius + 1
    ]


def bounds(mask: np.ndarray, x: int = 0, y: int = 0) -> list:
    """Exclusive maximum of a nonempty mask in a crop starting at x, y."""
    u, v, w, h = cv2.boundingRect(mask.view(np.uint8))
    return [x + u, y + v, x + u + w, y + v + h]


@dataclass(frozen=True)
class View:
    """Raw parts identify geometry. Owners unite links and fitted clothing."""

    camera: Camera
    rgb: np.ndarray
    depth: np.ndarray
    ids: np.ndarray
    parts: dict[int, Part]

    @cached_property
    def by_part(self) -> dict[str, list[int]]:
        result: dict[str, list[int]] = {}
        for i, part in self.parts.items():
            result.setdefault(part.name, []).append(i)
        return result

    @cached_property
    def instances(self) -> dict[str, list[int]]:
        result: dict[str, list[int]] = {}
        for i, part in self.parts.items():
            if part.owner:
                result.setdefault(part.owner, []).append(i)
        return result

    @cached_property
    def solids(self) -> list[int]:
        kinds = {
            "robot",
            "person",
            "own_body",
            "border_object",
            "ball",
            "goal_post",
        }
        return [i for i, part in self.parts.items() if part.kind in kinds]

    @cached_property
    def post_solids(self) -> list[int]:
        # Crossbars and braces touch their uprights by construction.
        return [
            i
            for i in self.solids
            if not (self.parts[i].owner or "").startswith("goal_")
        ]

    @cached_property
    def counts(self) -> np.ndarray:
        return np.bincount(self.ids.ravel(), minlength=max(self.parts) + 1)

    def mask(self, name: str) -> np.ndarray:
        return np.isin(self.ids, self.by_part.get(name, []))

    def count(self, name: str) -> int:
        return int(self.counts[self.by_part.get(name, [])].sum())

    def world(self, x: np.ndarray, y: np.ndarray) -> np.ndarray:
        rays = self.camera.rays(np.column_stack((x, y)) + 0.5)
        points = rays * self.depth[y, x, None]
        return points @ self.camera.world_to_camera[:3, :3] + self.camera.pos

    def inside(self, pixel: np.ndarray, z: float) -> bool:
        x, y = pixel
        c = self.camera
        return bool(
            c.near <= z <= c.far and 0 <= x < c.width and 0 <= y < c.height
        )

    def cut(
        self, name: str, box: list
    ) -> tuple[np.ndarray, np.ndarray, tuple] | None:
        """A nearer solid must touch the target along an edge or corner."""
        roi = region(box, 1)
        ids, z = self.ids[roi], self.depth[roi]
        own = np.isin(ids, self.instances.get(name, []))
        solid = self.post_solids if name.startswith("post_") else self.solids
        others = np.isin(ids, solid) & ~own & (z > 0)
        nearest = cv2.erode(
            np.where(others, z, np.inf), np.ones((3, 3), np.uint8)
        )
        return (own, ids, roi) if (own & (nearest < z)).any() else None

    def support(
        self,
        parts: list[int],
        point: np.ndarray,
        pixel: np.ndarray,
        scale: float,
        radius: float,
    ) -> int:
        """Count samples on these parts within a metric radius of a point."""
        # Overestimate the crop at oblique angles. Distances are tested in 3D,
        # so the near end cannot stand in for the hidden far end.
        roi = patch(pixel, int(np.ceil(2 * radius * scale)))
        y, x = np.nonzero(np.isin(self.ids[roi], parts))
        pixels = np.column_stack((x + roi[1].start, y + roi[0].start)) + 0.5
        surface = self.camera.rays(pixels) * self.depth[roi][y, x, None]
        distance = np.linalg.norm(surface - self.camera.optical(point), axis=1)
        return int(np.count_nonzero(distance < radius))


def remap(
    image: np.ndarray,
    x: np.ndarray,
    y: np.ndarray,
    interpolation: int,
    border: int = cv2.BORDER_CONSTANT,
) -> np.ndarray:
    """Sample a list of profiles without exceeding the signed map size."""
    limit = 32766
    if len(x) <= limit:
        return cv2.remap(image, x, y, interpolation, borderMode=border)
    return np.concatenate(
        [
            cv2.remap(
                image,
                x[i : i + limit],
                y[i : i + limit],
                interpolation,
                borderMode=border,
            )
            for i in range(0, len(x), limit)
        ]
    )
