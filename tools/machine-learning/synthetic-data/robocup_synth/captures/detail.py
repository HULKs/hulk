"""Reconstruct missing carpet frequencies and sample registered corrections."""

from functools import cache, lru_cache
from pathlib import Path

import cv2
import numpy as np
from scipy.ndimage import map_coordinates

from ..camera import Camera
from ..color import linear
from .probes import Room, sample_rgb
from .venue import Patch, Tile, Venue


@cache
def _noise() -> np.ndarray:
    # A single realization fixed in field coordinates across all pairs.
    grain = np.random.default_rng(11632).standard_normal(
        (1024, 1024), dtype=np.float32
    )
    return grain - cv2.GaussianBlur(grain, (5, 5), 0.9)


@lru_cache(maxsize=2)
def _tile(path: Path, _digest: str) -> tuple[np.ndarray, np.ndarray]:
    with np.load(path, allow_pickle=False) as data:
        tile = data["detail"]
    if (
        tile.ndim != 2
        or not tile.size
        or tile.dtype.kind not in "if"
        or not np.isfinite(tile).all()
    ):
        raise ValueError(path)
    fine = tile.astype(np.float32) / 32
    pad = np.pad(fine, 3, mode="wrap")
    coarse = cv2.GaussianBlur(pad, (7, 7), 0.85)[3:-3, 3:-3].copy()
    return fine, coarse


@lru_cache(maxsize=4)
def _patch(path: Path, _digest: str) -> np.ndarray:
    with np.load(path, allow_pickle=False) as data:
        rgb = data["rgb"]
    if (
        rgb.ndim != 3
        or rgb.shape[2] != 3
        or not rgb.size
        or rgb.dtype != np.uint8
    ):
        raise ValueError(path)
    return linear(rgb.astype(np.float32) / 255)


def _texture(
    venue: Venue,
    room: Room,
    camera: Camera,
    world: np.ndarray,
    depth: np.ndarray,
    ground: np.ndarray,
    codes: np.ndarray,
    lit: np.ndarray,
) -> None:
    mode = venue.manifest.response.detail
    if mode == "baked":
        return
    spacing = mode.pitch if isinstance(mode, Tile) else 0.6 * room.pitch
    if room.pitch <= 0 or room.contrast <= 0:
        return
    r, g, b = codes.astype(np.float32).T
    excess = (g - np.maximum(r, b)) / np.maximum(g, 1)
    keep = ground & (excess > 0.075)
    if not keep.any():
        return
    uv = world[keep, 1::-1].T / spacing
    # Inverse square root of the number of tufts under a projected pixel.
    fx, fy = camera.intrinsics.diagonal()[:2]
    dz = np.maximum(0, camera.pos[2] - world[keep, 2])
    pixels_per_metre = np.sqrt(fx * fy * dz / depth[keep] ** 3)
    weight = ((excess[keep] - 0.075) / 0.25).clip(0, 1) * np.minimum(
        room.pitch * pixels_per_metre, 1
    )

    def sample(tile: np.ndarray) -> np.ndarray:
        return map_coordinates(tile, uv, order=1, mode="grid-wrap")

    if isinstance(mode, Tile):
        asset = venue.assets["detail.npz"]
        fine, coarse = _tile(asset.path, asset.sha256)
        coverage = spacing * pixels_per_metre
        blend = ((coverage - 0.06) / 0.40).clip(0, 1)
        grain = sample(coarse) * (1 - blend) + sample(fine) * blend
        weight *= 1 - 0.30 * ((coverage - 0.33) / 0.5).clip(0, 1)
    else:
        grain = sample(_noise())
    # Restore RMS after interpolation, bounding large outliers at seams.
    residual = (1.85 * room.contrast * weight * grain).clip(-0.43, 0.43)
    lit[keep] *= (1 + residual[:, None]) ** 2


def _filtered(
    camera: Camera,
    patch: Patch,
    rgb: np.ndarray,
    points: np.ndarray,
    depth: np.ndarray,
) -> np.ndarray:
    """Integrate a 3 by 3 pixel footprint over the local horizontal plane."""
    delta = points - camera.pos
    step = (
        camera.world_to_camera[:2, :3] / camera.intrinsics.diagonal()[:2, None]
    )
    scale = np.array([1, -1]) / patch.pitch
    centre = (np.array(rgb.shape[1::-1]) - 1) / 2
    uv = centre + (points[:, :2] - patch.origin) * scale

    slope = delta[:, :2] / delta[:, 2:]

    def offset(ray: np.ndarray) -> np.ndarray:
        return (ray[:2] - ray[2] * slope) * depth[:, None] * scale / 3

    dx, dy = offset(step[0]), offset(step[1])
    result = np.zeros_like(points, dtype=np.float32)
    for i in (-1, 0, 1):
        for j in (-1, 0, 1):
            grid = (uv + i * dx + j * dy)[:, ::-1].T
            result += sample_rgb(rgb, grid)
    return result / 9


def apply(
    venue: Venue,
    room: Room,
    camera: Camera,
    world: np.ndarray,
    depth: np.ndarray,
    ground: np.ndarray,
    codes: np.ndarray,
    lit: np.ndarray,
) -> np.ndarray:
    """Apply detail only to reliable receivers, before shadow attenuation."""
    _texture(venue, room, camera, world, depth, ground, codes, lit)
    for patch in venue.manifest.response.patches:
        distance = np.abs(world[:, :2] - patch.center) / patch.half_size
        # Fade near the window edge and retain directional detail up close.
        inside = (distance < 1).all(axis=1) & (depth > 0.95)
        inside &= world[:, 2] - camera.pos[2] < -0.05 * depth
        if not inside.any():
            continue
        asset = venue.assets[patch.file]
        texture = _patch(asset.path, asset.sha256)
        rgb = _filtered(camera, patch, texture, world[inside], depth[inside])
        blend = ((1 - distance[inside]) / 0.45).clip(0, 1).prod(axis=1)
        blend *= 0.84 * ((depth[inside] - 0.95) / 1.45).clip(0, 1)
        lit[inside] += blend[:, None] * (rgb - lit[inside])
    return lit
