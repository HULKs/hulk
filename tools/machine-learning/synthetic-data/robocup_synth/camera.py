"""Rectified pinhole geometry in image-edge coordinates and metres."""

from dataclasses import dataclass

import numpy as np


@dataclass(frozen=True)
class Camera:
    width: int
    height: int
    near: float
    far: float
    world_to_camera: np.ndarray
    intrinsics: np.ndarray

    @property
    def pos(self) -> np.ndarray:
        transform = self.world_to_camera
        return -transform[:3, :3].T @ transform[:3, 3]

    def optical(self, points: np.ndarray) -> np.ndarray:
        transform = self.world_to_camera
        return points @ transform[:3, :3].T + transform[:3, 3]

    def project(self, points: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
        pixels = self.optical(points) @ self.intrinsics.T
        with np.errstate(divide="ignore", invalid="ignore"):
            return pixels[..., :2] / pixels[..., 2:], pixels[..., 2]

    def rays(self, pixels: np.ndarray) -> np.ndarray:
        """A ray with Z=1 reaches its sample at the measured optical depth."""
        ones = np.ones((*pixels.shape[:-1], 1))
        return (
            np.concatenate((pixels, ones), axis=-1)
            @ np.linalg.inv(self.intrinsics).T
        )

    def bbox(self, triangles: np.ndarray) -> list[float] | None:
        """Clip in homogeneous image coordinates before dividing by depth."""
        if not len(triangles):
            return None
        pixels = self.optical(triangles.reshape(-1, 3)) @ self.intrinsics.T
        pixels = _clip(pixels, pixels[:, 2] - self.near)
        pixels = _clip(pixels, self.far - pixels[:, 2])
        for axis, limit in enumerate((self.width, self.height)):
            pixels = _clip(pixels, pixels[:, axis])
            pixels = _clip(pixels, limit * pixels[:, 2] - pixels[:, axis])
        if not len(pixels):
            return None
        uv = pixels[:, :2] / pixels[:, 2:]
        low = np.maximum(uv.min(axis=0), 0)
        high = np.minimum(uv.max(axis=0), (self.width, self.height))
        if (high <= low).any():
            return None
        return [*low.tolist(), *high.tolist()]


def _clip(pixels: np.ndarray, distance: np.ndarray) -> np.ndarray:
    """Split all triangles straddling a plane in one batch."""
    if not len(pixels) or distance.min() >= 0:
        return pixels
    triangles = pixels.reshape(-1, 3, 3)
    distance = distance.reshape(-1, 3)
    inside = distance >= 0
    count = inside.sum(axis=1)
    whole = triangles[count == 3]
    rows = np.flatnonzero((count == 1) | (count == 2))
    if not len(rows):
        return whole.reshape(-1, 3)

    # Rotate each triangle so A is alone on one side of the plane.
    single = count[rows] == 1
    first = (inside[rows] == single[:, None]).argmax(axis=1)
    order = rows[:, None], (first[:, None] + np.arange(3)) % 3
    a, b, c = triangles[order].swapaxes(0, 1)
    x, y, z = distance[order].T[..., None]
    ab = a + (b - a) * (x / (x - y))
    ac = a + (c - a) * (x / (x - z))
    # Keep either the tip or the quadrilateral on the opposite side.
    tip = np.stack((a, ab, ac), axis=1)[single]
    left = np.stack((ab, b, c), axis=1)[~single]
    right = np.stack((ab, c, ac), axis=1)[~single]
    return np.concatenate((whole, tip, left, right)).reshape(-1, 3)
