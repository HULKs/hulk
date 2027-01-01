"""Estimate local illumination once per registered capture and response."""

from dataclasses import dataclass, replace
from functools import cache
from pathlib import Path

import cv2
import numpy as np
from scipy.ndimage import map_coordinates
from scipy.sparse import csr_matrix
from scipy.spatial import KDTree
from scipy.special import eval_legendre, sph_harm_y

from ..storage import builder_key, content_key, publish
from .ply import Splat
from .venue import Manifest, Selection, Tile, Venue


def _directional(
    splat: Splat, up: np.ndarray, indices: np.ndarray, rgb: np.ndarray, z: float
) -> None:
    """Average each real SH band around field up, in the source basis."""
    names = splat.columns
    if "f_rest_44" not in names:
        message = "Directional turf metering needs degree-three harmonics"
        raise ValueError(message)
    data = splat.rows()
    x, y, vertical = up / np.linalg.norm(up)
    theta, phi = np.arctan2(np.hypot(x, y), vertical), np.arctan2(y, x)
    # A ring average is the value at its axis times P_l(cos(theta_ring)).
    for degree in range(1, 4):
        for m in range(-degree, degree + 1):
            harmonic = sph_harm_y(degree, abs(m), theta, phi)
            value = harmonic.imag if m < 0 else harmonic.real
            weight = value * (np.sqrt(2) if m else 1) * eval_legendre(degree, z)
            if abs(weight) > 1e-12:
                offset = degree * (degree + 1) + m - 1
                columns = [
                    names.index(f"f_rest_{offset + c * 15}") for c in range(3)
                ]
                rgb += weight * data[indices[:, None], columns]


def _grid(
    xy: np.ndarray, rgb: np.ndarray, half: np.ndarray
) -> tuple[np.ndarray, float]:
    # One vote per occupied quarter-metre square prevents dense regions
    # dominating the reference. Require three independent votes per square.
    shape = np.rint(8 * half).astype(int)
    u, v = np.floor((xy / half + 1) * shape / 2).astype(int).T
    sums = np.zeros((*shape[::-1], 4), np.float32)
    np.add.at(sums, (v, u), np.column_stack((rgb.clip(0, 1), np.ones(len(u)))))
    valid = sums[..., 3] >= 3
    if valid.mean() < 0.5:
        message = "Insufficient measured carpet coverage"
        raise ValueError(message)
    sums[~valid] = 0
    sums[valid] /= sums[valid, 3, None]
    median = np.median(sums[valid, :3], axis=0)
    blur = cv2.GaussianBlur(sums, (0, 0), 1.6)
    grid = blur[..., :3] / np.maximum(blur[..., 3:], 1e-6)
    grid[blur[..., 3] < 0.1] = median
    return grid, float(median[1])


def _subset(indices: np.ndarray, limit: int) -> np.ndarray:
    if len(indices) <= limit:
        return indices
    return indices[np.linspace(0, len(indices) - 1, limit, dtype=int)]


@dataclass(frozen=True)
class Room:
    half: np.ndarray
    carpet: np.ndarray
    reference: float
    gain: float
    panels: np.ndarray
    maps: np.ndarray
    pitch: float = 0
    contrast: float = 0

    def sample(self, world: np.ndarray, reflected: np.ndarray) -> np.ndarray:
        x, y = (world[:, :2] / self.half + 1).T
        coords = np.array([y, 2 * x, *_angles(reflected)])
        return sample_rgb(self.maps, coords)

    def turf(self, xy: np.ndarray) -> np.ndarray:
        size = np.array(self.carpet.shape[1::-1])
        uv = (xy / self.half + 1) * size / 2 - 0.5
        return sample_rgb(self.carpet, uv[:, ::-1].T)


def sample_rgb(grid: np.ndarray, coords: np.ndarray) -> np.ndarray:
    return np.column_stack(
        [
            map_coordinates(channel, coords, order=1, mode="nearest")
            for channel in np.moveaxis(grid, -1, 0)
        ]
    )


class Meter:
    """Measure carpet on the same opaque samples during fit and rendering."""

    def __init__(self, manifest: Manifest, splat: Splat) -> None:
        field = manifest.field
        self.half = np.array([field.length, field.width]) / 2
        self.data = splat.rows()
        self.names = splat.columns
        transform = manifest.source_to_field.matrix()
        columns = [self.names.index(k) for k in "xyz"]
        self.xyz = self.data[:, columns] @ transform[:3, :3].T
        self.xyz += transform[:3, 3]
        self.opaque = self.data[:, self.names.index("opacity")] > 0
        floor = np.flatnonzero(self.opaque & (np.abs(self.xyz[:, 2]) < 0.045))
        z = manifest.response.turf_direction_z
        if z is not None:
            floor = _subset(floor, 1_000_000)
        xy = self.xyz[floor, :2]
        rgb = self.dc(floor)
        if z is not None:
            _directional(splat, transform[2, :3], floor, rgb, z)
        r, g, b = rgb.T
        # Directional measurements include yellow-green fibres. Exclude paint.
        green = (
            (g > r - 0.022) & (g > b + 0.05) & (g < 0.73)
            if z is not None
            else (g > 1.18 * np.maximum(r, b)) & (g < 0.65)
        )
        keep = green & (g > 0.1) & (np.abs(xy) < self.half).all(axis=1)
        self.carpet, self.reference = _grid(xy[keep], rgb[keep], self.half)
        rows = _subset(np.flatnonzero(keep), 60_000)
        self.samples, self.green = floor[rows], g[rows]

    def dc(self, indices: np.ndarray) -> np.ndarray:
        columns = [self.names.index(f"f_dc_{i}") for i in range(3)]
        return 0.5 + self.data[indices[:, None], columns] / np.sqrt(4 * np.pi)


def fit(venue: Venue, selection: Selection) -> Room:
    response = venue.manifest.response
    meter = Meter(venue.manifest, selection.splat)
    xyz, opaque, half = meter.xyz, meter.opaque, meter.half
    reference = meter.reference
    gain = response.gain or float(
        np.clip(1.5 * np.sqrt(0.42 / reference), 1.12, 1.86)
    )
    lamps = venue.survey.lamps
    height = (
        float(np.median(lamps[lamps[:, 7] == 1, 2])) if lamps[:, 7].any() else 0
    )
    detected = np.empty((0, 8))
    if not len(venue.survey.panels) and height > 0:
        near = np.flatnonzero(
            opaque & (abs(xyz[:, 2] - height) < 0.04 * height)
        )
        detected = _panels(
            xyz[near],
            meter.dc(near),
            height,
            max(2 * height, half.max()),
            venue.survey.fixtures,
        )
    flux = venue.manifest.appearances[selection.appearance].flux
    indices = _subset(np.flatnonzero(opaque), 180_000)
    maps = _maps(xyz[indices], meter.dc(indices), half)
    room = Room(
        half,
        meter.carpet,
        reference,
        gain,
        _emitters(venue, detected, flux),
        maps,
    )

    if response.detail != "baked":
        columns = [meter.names.index(f"scale_{i}") for i in range(3)]
        radii = meter.data[meter.samples[:, None], columns]
        major = np.sort(radii, axis=1)[:, 1:].mean(axis=1)
        radius = np.exp(np.clip(float(np.median(major)), -30, 30))
        pitch = min(radius * selection.source_to_field.scale, 0.008)
        if isinstance(response.detail, Tile):
            contrast = response.detail.contrast
        else:
            ratio = meter.green / room.turf(xyz[meter.samples, :2])[:, 1]
            low, high = np.percentile(ratio, [16, 84])
            contrast = round(min(float(high - low) / 2, 0.20), 3)
        room = replace(room, pitch=round(pitch, 4), contrast=contrast)
    return room


def measured(venue: Venue, selection: Selection, cache: Path) -> Room:
    key = content_key(
        "illumination",
        builder_key("captures/probes.py", "captures/venue.py"),
        venue.manifest.model_dump(mode="json"),
        venue.assets["survey.npz"].sha256,
        selection.appearance,
        selection.splat.sha256,
    )
    path = cache / "illumination" / f"{key}.npz"
    if not path.exists():
        room = fit(venue, selection)
        with publish(path) as output:
            np.savez(output, allow_pickle=False, **vars(room))
        return room
    with np.load(path, allow_pickle=False) as arrays:
        return Room(
            arrays["half"],
            arrays["carpet"],
            float(arrays["reference"]),
            float(arrays["gain"]),
            arrays["panels"],
            arrays["maps"],
            float(arrays["pitch"]),
            float(arrays["contrast"]),
        )


def _panels(
    xyz: np.ndarray,
    rgb: np.ndarray,
    height: float,
    reach: float,
    fixtures: np.ndarray,
) -> np.ndarray:
    """Find spatially supported over-range DC highlights at ceiling height."""
    keep = (np.abs(xyz[:, :2]) < reach).all(axis=1) & (
        rgb @ [0.2126, 0.7152, 0.0722] > 1
    )
    xy, colors = xyz[keep, :2], rgb[keep]
    cells = 320
    grid = np.zeros((cells, cells), np.uint8)
    x, y = ((xy / reach + 1) * (cells / 2)).astype(int).T
    grid[y, x] = 1
    _, groups = cv2.connectedComponents(
        cv2.dilate(grid, np.ones((3, 3), np.uint8))
    )
    votes = np.bincount(groups[grid != 0])
    rows = []
    for group in np.flatnonzero(votes >= 5):
        member = groups[y, x] == group
        if member.sum() < 12:
            continue
        lo, hi = np.percentile(xy[member], [5, 95], axis=0)
        size = hi - lo
        if size.min() < 0.12 or size.max() > 1.2:
            continue
        tint = np.maximum(0, np.median(colors[member], axis=0))
        if tint.mean() > 0:
            rows.append(
                [lo[0], hi[0], lo[1], hi[1], height, *(tint / tint.mean())]
            )
    panels = np.array(rows).reshape(-1, 8)
    if len(panels) and len(fixtures):
        centres = (panels[:, [0, 2]] + panels[:, [1, 3]]) / 2
        distance = np.linalg.norm(fixtures[:, None] - centres, axis=2)
        nearest = distance.argmin(axis=1)
        panels = panels[np.unique(nearest[distance.min(axis=1) <= 0.50])]
    return panels


def _emitters(venue: Venue, detected: np.ndarray, flux: float) -> np.ndarray:
    panels = venue.survey.panels
    lamps = venue.survey.lamps
    emitted = (panels if len(panels) else detected).astype(float)
    for row in emitted:
        left, right, front, back, z = row[:5]
        area = (right - left) * (back - front)
        if right <= left or back <= front:
            message = "Invalid reflector rectangle"
            raise ValueError(message)
        # Measured strips can share their power across many point samples.
        # Each automatically detected fixture carries one unit of flux.
        power = 1.0
        if len(panels):
            x, y, h = lamps[:, :3].T
            inside = (x >= left) & (x <= right) & (y >= front) & (y <= back)
            samples = inside & np.isclose(h, z) & (lamps[:, 7] == 1)
            if samples.any():
                power = lamps[samples, 6].sum()
        row[5:] *= 0.11 * flux * power / area
    return emitted


# Include both poles. The last longitude repeats the first for interpolation.
_LAT, _LON = 32, 64


def _angles(direction: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    x, y, z = direction.T
    return (
        np.arctan2(np.hypot(x, y), z) * (_LAT / np.pi),
        np.arctan2(y, x) * (_LON / (2 * np.pi)) % _LON,
    )


@cache
def _kernel() -> csr_matrix:
    """Smooth over a spherical cap with solid-angle weighting near the poles."""
    i, j = np.indices((_LAT + 1, _LON)).reshape(2, -1)
    theta, phi = i * (np.pi / _LAT), j * (2 * np.pi / _LON)
    ring = np.sin(theta)
    sphere = KDTree(
        np.column_stack((ring * np.cos(phi), ring * np.sin(phi), np.cos(theta)))
    )
    sigma = 0.145
    kernel = sphere.sparse_distance_matrix(
        sphere, 3 * sigma, output_type="coo_matrix"
    )
    area = np.maximum(ring, np.pi / (8 * _LAT))
    kernel.data = np.exp(-0.5 * (kernel.data / sigma) ** 2) * area[kernel.col]
    return kernel.tocsr()


def _maps(xyz: np.ndarray, rgb: np.ndarray, half: np.ndarray) -> np.ndarray:
    maps = np.empty((3, 5, _LAT + 1, _LON + 1, 3), np.float32)
    color = rgb.clip(0, 1) ** 2.2
    for i, j in np.ndindex(3, 5):
        position = [(j / 2 - 1) * half[0], (i - 1) * half[1], 0.8]
        direction = xyz - position
        distance = np.einsum("ij,ij->i", direction, direction)
        lat, lon = _angles(direction)
        cell = np.rint(lat).astype(int) * _LON + np.rint(lon).astype(int) % _LON
        # Ignore centres inside the probe. Each direction contributes only
        # its nearest opaque hit, independent of reconstruction density.
        valid = distance > 0.25**2
        nearest = np.full((_LAT + 1) * _LON, np.inf)
        np.minimum.at(nearest, cell[valid], distance[valid])
        hits = nearest[cell] == distance
        bins = np.zeros((len(nearest), 4))
        bins[cell[hits], :3] = color[hits]
        bins[cell[hits], 3] = 1
        smooth = _kernel() @ bins
        supported = smooth[:, :3] / np.maximum(smooth[:, 3:], 1e-5)
        maps[i, j, :, :-1] = supported.reshape(_LAT + 1, _LON, 3)
        maps[i, j, :, -1] = maps[i, j, :, 0]
    return maps
