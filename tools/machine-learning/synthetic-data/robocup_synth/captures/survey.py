"""Geometry shared by all appearances of a captured field, in metres."""

from dataclasses import dataclass
from pathlib import Path

import numpy as np
from scipy.ndimage import map_coordinates

from ..fields import PAINT_HEIGHT


def valid_ribbon(pair: np.ndarray) -> bool:
    return (
        len(pair) >= 2
        and not (pair[:, 0, :2] == pair[:, 1, :2]).all(axis=1).any()
    )


@dataclass(frozen=True)
class Surface:
    vertices: np.ndarray
    faces: np.ndarray


@dataclass(frozen=True)
class Survey:
    heights: np.ndarray
    spacing: float
    anchors: dict[str, tuple[str, np.ndarray]]
    ribbons: dict[str, np.ndarray]
    solids: dict[str, Surface]
    coverage: np.ndarray
    lamps: np.ndarray
    panels: np.ndarray
    fixtures: np.ndarray
    doubts: dict[str, np.ndarray]

    def painted(self, xy: np.ndarray) -> np.ndarray:
        """Lift both ribbon edges just above the measured floor."""
        return np.dstack((xy, self.height_at(xy) + PAINT_HEIGHT))

    def height_at(self, xy: np.ndarray) -> np.ndarray:
        """Bilinear floor height, clamping the apron to the nearest edge."""
        grid = xy[..., ::-1] / self.spacing + np.array(self.heights.shape) // 2
        samples = map_coordinates(
            self.heights, grid.reshape(-1, 2).T, order=1, mode="nearest"
        )
        return samples.reshape(xy.shape[:-1])

    def supports(self, xyz: np.ndarray) -> bool:
        return bool(
            np.isfinite(xyz).all()
            and np.all(self.coverage[:, :3] @ xyz + self.coverage[:, 3] <= 0)
        )

    def ground(self, length: float, width: float, border: float) -> Surface:
        def axis(count: int, extent: float) -> np.ndarray:
            end = extent / 2 + border
            samples = (np.arange(count) - count // 2) * self.spacing
            if samples[0] <= -end or samples[-1] >= end:
                message = "Survey grid must lie inside the field apron"
                raise ValueError(message)
            return np.r_[-end, samples, end]

        h, w = self.heights.shape
        x, y = np.meshgrid(axis(w, length), axis(h, width))
        z = np.pad(self.heights, 1, mode="edge")
        vertices = np.stack((x, y, z), axis=-1).reshape(-1, 3)
        i = np.arange(x.size).reshape(x.shape)[:-1, :-1].ravel()
        j = i + x.shape[1]
        return Surface(
            vertices, np.vstack((np.c_[i, i + 1, j], np.c_[i + 1, j + 1, j]))
        )

    def paint(self) -> Surface:
        vertices, faces = [], []
        start = 0
        for ribbon in self.ribbons.values():
            # Rasterization culls the back of a strip, independent of how
            # the surveyor ordered its edges.
            a, b = ribbon[0, :, :2]
            dx, dy = ribbon[1, 0, :2] - a
            if dx * (b[1] - a[1]) < dy * (b[0] - a[0]):
                ribbon = ribbon[:, ::-1]
            vertices.append(ribbon.reshape(-1, 3))
            i = start + 2 * np.arange(len(ribbon) - 1)
            faces.extend((np.c_[i, i + 2, i + 1], np.c_[i + 2, i + 3, i + 1]))
            start += 2 * len(ribbon)
        return Surface(np.vstack(vertices), np.vstack(faces))


def _array(
    data: dict[str, np.ndarray], name: str, *shape: int | None
) -> np.ndarray:
    values = data.pop(name)
    if (
        values.ndim != len(shape)
        or any(
            n is not None and n != s
            for n, s in zip(shape, values.shape, strict=True)
        )
        or values.dtype.kind not in "fiu"
        or not np.isfinite(values).all()
    ):
        message = f"Invalid survey array {name}, expected finite {shape}"
        raise ValueError(message)
    return values


def _solids(data: dict[str, np.ndarray]) -> dict[str, Surface]:
    solids = {}
    for key in list(data):
        if not key.startswith("vertices."):
            continue
        name = key.removeprefix("vertices.")
        if name in {"ground", "markings", "nets", "ball"}:
            message = f"Reserved part name: {name}"
            raise ValueError(message)
        vertices = _array(data, key, None, 3)
        faces = _array(data, f"faces.{name}", None, 3)
        if (
            not name
            or not len(faces)
            or faces.dtype.kind not in "iu"
            or faces.min() < 0
            or faces.max() >= len(vertices)
        ):
            message = f"Invalid triangles for {name}"
            raise ValueError(message)
        solids[name] = Surface(vertices, faces)
    return solids


def _names(data: dict[str, np.ndarray], name: str) -> list[str]:
    strings = data.pop(name)
    if strings.ndim != 1 or strings.dtype.kind != "U" or np.any(strings == ""):
        message = f"Expected nonempty strings in {name}"
        raise ValueError(message)
    return strings.tolist()


def read_survey(path: Path, spacing: float) -> Survey:
    with np.load(path, allow_pickle=False) as archive:
        data = {key: archive[key] for key in archive.files}
    heights = _array(data, "heights", None, None)
    if min(heights.shape) < 2 or heights.dtype.kind != "f":
        message = "Expected a floating point height grid"
        raise ValueError(message)
    ids = _names(data, "anchor_ids")
    classes = _names(data, "anchor_classes")
    xyz = _array(data, "anchor_xyz", len(ids), 3)
    anchors = {i: (c, p) for i, c, p in zip(ids, classes, xyz, strict=True)}
    if not anchors or len(anchors) != len(ids):
        message = "Expected distinct landmark IDs"
        raise ValueError(message)
    ribbons = {
        key.removeprefix("line."): _array(data, key, None, 2, 3)
        for key in list(data)
        if key.startswith("line.")
    }
    if not ribbons or any(
        not name or not valid_ribbon(r) for name, r in ribbons.items()
    ):
        message = "Paint needs two or more stations per ribbon"
        raise ValueError(message)
    coverage = _array(data, "coverage", None, 4)
    if np.any(~np.any(coverage[:, :3], axis=1)):
        message = "Camera planes need a nonzero normal"
        raise ValueError(message)
    lamps = _array(data, "lamps", None, 8)
    if (
        not len(lamps)
        or np.any(lamps[:, 6] <= 0)
        or not np.isin(lamps[:, 7], (0, 1)).all()
    ):
        message = "Lamps need positive power and a binary shadow flag"
        raise ValueError(message)
    doubts = {
        key.removeprefix("doubt."): _array(data, key, None, 3)
        for key in list(data)
        if key.startswith("doubt.")
    }
    if any(not name or len(points) < 2 for name, points in doubts.items()):
        message = "Doubtful stretches need at least two centreline points"
        raise ValueError(message)
    survey = Survey(
        heights,
        spacing,
        anchors,
        ribbons,
        _solids(data),
        coverage,
        lamps,
        _array(data, "panels", None, 8),
        _array(data, "fixtures", None, 2),
        doubts,
    )
    if data:
        message = f"Unexpected survey arrays {list(data)}"
        raise ValueError(message)
    return survey
