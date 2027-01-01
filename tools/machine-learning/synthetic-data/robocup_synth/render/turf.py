"""One carpet per condition, with applied tape and pile near the observer."""

import json
from dataclasses import asdict
from itertools import pairwise
from math import cos, sin
from pathlib import Path

import cv2
import numpy as np
import trimesh
from PIL import Image
from scipy.spatial import KDTree

from .. import gltf
from ..assets import Asset, Lookup
from ..camera import Camera
from ..carpet import Canvas, Carpet, Layer, Paint, paint_field
from ..fields import PAINT_HEIGHT, Field
from ..records import Condition
from ..scene.field import ground, markings, paint
from ..storage import builder_key, content_key, publish

LANES = 4  # Adjacent samples of two metres of adhesive tape.
TAPE_LENGTH = 2.0
THICKNESS = 0.00035


def _lane(seed: int, index: int, dirt: float) -> tuple[np.ndarray, ...]:
    """Tile a tape lane lengthwise, keeping sticky edges and folds distinct."""
    rng = np.random.default_rng([seed, 7142, index])
    width, height = 1024, 64

    def noise(columns: int, rows: int) -> np.ndarray:
        tile = rng.standard_normal((rows, columns)).astype(np.float32)
        tile = np.pad(tile, ((0, 0), (2, 2)), mode="wrap")
        margin = 2 * width // columns
        full = cv2.resize(
            tile, (width + 2 * margin, height), interpolation=cv2.INTER_CUBIC
        )
        return full[:, margin:-margin]

    stain = 0.6 * noise(8, 2) + 0.5 * noise(32, 3) + 0.3 * noise(128, 8)
    scuff = np.clip(noise(128, 16) - 1.1, 0, 1)
    pile = noise(256, 16)
    folds = np.zeros((height, width), np.float32)
    for group in rng.uniform(0, width, rng.integers(1, 6)):
        for place in rng.normal(group, 45, rng.integers(1, 7)):
            start = (round(place), round(rng.uniform(-0.6, 1.2) * height))
            end = (round(place + rng.normal(0, 7)), round(1.2 * height))
            crease = np.zeros_like(folds)
            cv2.line(crease, start, end, rng.uniform(0.3, 1), 1, cv2.LINE_AA)
            np.maximum(folds, crease, out=folds)
    if rng.random() < 0.5:
        folds = folds[::-1]
    folds = cv2.GaussianBlur(folds, (0, 0), 0.7) * 1.5
    shade = 1 - 0.26 * dirt * np.clip(0.45 + 0.5 * stain, 0, 1.3)
    shade -= 0.15 * dirt * scuff + 0.2 * folds
    shade *= (1 + 0.025 * pile) * rng.uniform(0.88, 1)
    across = np.abs(np.linspace(-1, 1, height, dtype=np.float32))[:, None]
    shade -= (0.04 + 0.12 * dirt) * np.clip(across - 0.8, 0, 0.2) * 5
    bumps = 0.35 * noise(64, 4) + 0.3 * pile + 1.6 * folds
    down, right = np.gradient(cv2.GaussianBlur(bumps, (0, 0), 1))
    normal = np.dstack((-right, down, np.full_like(bumps, 0.9)))
    normal /= np.linalg.norm(normal, axis=2, keepdims=True)
    return np.maximum(shade, 0.35), normal, 0.5 + 0.25 * dirt + 0.05 * stain


def _adhesive(seed: int, dirt: float, brightness: float) -> dict:
    lanes = [_lane(seed, i, dirt) for i in range(LANES)]
    shade, normal, rough = (np.vstack(m) for m in zip(*lanes, strict=True))
    rng = np.random.default_rng([seed, 7143])
    white = np.array([236, 236, 230]) * brightness + rng.normal(0, 1.5, 3)
    # A yellow cast develops as dirt accumulates.
    color = white * shade[..., None] ** np.array([1, 1.03, 1.2])
    arm = np.zeros((*shade.shape, 3), np.uint8)
    arm[..., 0] = 255
    arm[..., 1] = np.clip(rough * 255, 90, 250)
    return {
        "name": "tape",
        "doubleSided": True,
        "normalTexture": gltf.texture(
            Image.fromarray(
                ((normal + 1) * 127.5).clip(0, 255).astype(np.uint8)
            )
        ),
        "pbrMetallicRoughness": {
            "baseColorTexture": gltf.texture(
                Image.fromarray(color.clip(0, 255).astype(np.uint8))
            ),
            "metallicRoughnessTexture": gltf.texture(Image.fromarray(arm)),
            "metallicFactor": 0,
            "roughnessFactor": 1,
        },
    }


class Tape:
    """Lay overlapping ribbons in order, alternating their heights at joints."""

    def __init__(self, seed: int) -> None:
        self.rng = np.random.default_rng([seed, 7141])
        self.loose = self.rng.uniform(0, 0.35)
        self.vertices: list[np.ndarray] = []
        self.uv: list[np.ndarray] = []
        self.faces: list[np.ndarray] = []
        self.count = 0

    def _add(
        self, points: np.ndarray, uv: np.ndarray, faces: np.ndarray
    ) -> None:
        self.vertices.append(points.reshape(-1, 3))
        self.uv.append(uv.reshape(-1, 2))
        self.faces.append(faces.reshape(-1, 3) + self.count)
        self.count += points.size // 3

    def strip(
        self,
        start: np.ndarray,
        end: np.ndarray,
        width: float,
        *,
        curved: bool = False,
    ) -> None:
        rng = self.rng
        length = float(np.linalg.norm(end - start))
        along = (end - start) / length
        across = np.array([-along[1], along[0]])
        offsets = rng.normal(0, 0.0018, 2).clip(-0.0035, 0.0035)
        width *= rng.uniform(0.97, 1)
        # Fine subdivisions let a few centimetres peel off at either end.
        tips = np.array([0, 0.006, 0.014, 0.026, 0.045])
        middle = np.arange(0.2, max(length - 0.2, 0.2), 0.5)
        stations = np.unique(np.r_[tips, middle, length - tips].clip(0, length))
        z = np.zeros_like(stations)
        if not curved:
            for distance in (stations, length - stations):
                if rng.random() < self.loose:
                    reach = rng.uniform(0.015, 0.045)
                    z += (
                        rng.uniform(0.0015, 0.007)
                        * np.clip(1 - distance / reach, 0, 1) ** 2
                    )
        z += PAINT_HEIGHT + THICKNESS * (len(self.vertices) % 3)
        share = stations / length
        offset = (1 - share) * offsets[0] + share * offsets[1]
        centers = start + stations[:, None] * along + offset[:, None] * across
        # Torn ends need not be perpendicular to the stroke.
        skew = np.zeros((len(z), 2))
        skew[[0, -1]] = rng.normal(0, 0.0015, (2, 2)).clip(-0.003, 0.003)
        signs = np.array([-1, 1])
        points = np.empty((len(z), 2, 3))
        points[..., :2] = (
            centers[:, None]
            + signs[:, None] * width / 2 * across
            + skew[..., None] * along
        )
        points[..., 2] = z[:, None]
        uv = np.empty((len(z), 2, 2))
        uv[..., 0] = rng.random() + stations[:, None] / TAPE_LENGTH
        uv[..., 1] = (rng.integers(LANES) + 0.5 + 0.44 * signs) / LANES
        faces = 2 * np.arange(len(z) - 1)[:, None, None] + np.array(
            [[0, 2, 1], [1, 2, 3]]
        )
        self._add(points, uv, faces)

    def line(self, line: dict, field: Field) -> None:
        start, end = np.array([line["start"], line["end"]], float)
        along = (end - start) / np.linalg.norm(end - start)
        limit = np.array([field.length, field.width]) / 2
        start = np.clip(start - along * field.line_width / 2, -limit, limit)
        end = np.clip(end + along * field.line_width / 2, -limit, limit)
        length = float(np.linalg.norm(end - start))
        cuts = [0.0]
        while cuts[-1] < length:
            cuts.append(cuts[-1] + max(0.6, self.rng.exponential(4)))
        cuts[-1] = length
        if len(cuts) > 2 and cuts[-1] - cuts[-2] < 0.3:
            cuts.pop(-2)
        for a, b in pairwise(cuts):
            lap = self.rng.uniform(0.01, 0.05) if a else 0
            self.strip(
                start + along * (a - lap), start + along * b, field.line_width
            )

    def arc(self, line: dict, width: float) -> None:
        # Split the six-millimetre chord error equally inside and outside.
        radius = line["radius"]
        a, b = line["start_angle"], line["end_angle"]
        step = 2 * np.arccos(1 - min(0.006 / radius, 0.5))
        angles = np.linspace(a, b, max(2, int(np.ceil((b - a) / step))) + 1)
        axes = np.column_stack((np.cos(angles), np.sin(angles)))
        for start, end in pairwise(line["center"] + axes * (radius + 0.003)):
            lap = (end - start) / np.linalg.norm(end - start) * 0.004
            self.strip(start - lap, end + lap, width, curved=True)

    def spot(self, x: float, field: Field) -> None:
        radius = field.mark_diameter / 2
        center = np.array([x, 0])
        if field.mark_shape == "cross":
            angle = field.mark_angle if x else 0
            c, s = cos(angle), sin(angle)
            reach = (radius - field.mark_stroke / 2 * abs(s)) / c
            for axis in (np.array([c, s]), np.array([-s, c])):
                offset = axis * reach
                self.strip(center - offset, center + offset, field.mark_stroke)
            return
        angle = np.linspace(0, 2 * np.pi, 16, endpoint=False)
        ring = np.column_stack((np.cos(angle), np.sin(angle)))
        ring *= radius * self.rng.uniform(0.96, 1, (16, 1))
        points = np.vstack(([0, 0], ring))
        z = np.full(17, PAINT_HEIGHT + 3 * THICKNESS)
        uv = 0.5 / LANES + points / radius * [
            radius / TAPE_LENGTH,
            0.44 / LANES,
        ]
        indices = np.arange(1, 17)
        faces = np.column_stack(
            (np.zeros(16, int), indices, np.roll(indices, -1))
        )
        self._add(np.column_stack((points + center, z)), uv, faces)


def lay_tape(field: Field, seed: int, lines: list[dict]) -> Tape:
    """Keep ordered edge pairs at each station along every strip."""
    tape = Tape(seed)
    for line in lines:
        first = len(tape.vertices)
        if line["kind"] == "segment":
            tape.line(line, field)
        else:
            tape.arc(line, field.line_width)
        line["ribbons"] = [v.reshape(-1, 2, 3) for v in tape.vertices[first:]]
    penalty = field.length / 2 - field.penalty_distance
    for x in (-penalty, penalty, 0):
        tape.spot(x, field)
    return tape


def tape_mesh(
    field: Field, seed: int, dirt: float, brightness: float
) -> gltf.Primitive:
    """Use the same displaced tape mesh for rendering and semantic evidence."""
    tape = lay_tape(field, seed, markings(field)[1])
    mesh = trimesh.Trimesh(
        np.concatenate(tape.vertices),
        np.concatenate(tape.faces),
        process=False,
    )
    return gltf.Primitive(
        mesh, _adhesive(seed, dirt, brightness), np.concatenate(tape.uv)
    )


PIXELS_PER_METER = 256
MAPS = ("color.png", "finish.png", "normal.png")
BUILDER = builder_key(
    "render/turf.py",
    "gltf.py",
    "carpet.py",
    "fields.py",
    "scene/field.py",
    "scene/schedule.py",
)


def _atlas(
    field: Field,
    condition: Condition,
    lookup: Lookup,
    cache: Path,
    *,
    sunlit: bool | None,
) -> tuple[Carpet, Asset, Canvas, Path]:
    if sunlit is None:
        sunlit = (
            condition.venue == "stadium" and condition.severity != "ordinary"
        )
    carpet = Carpet.sample(condition, sunlit=sunlit)
    asset = lookup(carpet.pile)
    key = content_key(
        BUILDER,
        asdict(field),
        asdict(condition),
        sunlit,
        asset.sha256,
        asset.measurements["tile_meters"],
    )
    half = np.array([field.length, field.width]) / 2 + field.border
    bounds = np.stack((-half, half))
    w, h = np.ceil(2 * half * PIXELS_PER_METER).astype(int)
    return (
        carpet,
        asset,
        Canvas(bounds, (int(w), int(h)), condition.seed),
        cache / "turf" / key,
    )


def _mask(triangles: np.ndarray, canvas: Canvas) -> np.ndarray:
    """Integrate covered subpixels in strips to bound peak memory."""
    low, high = canvas.bounds
    uv = (triangles[..., :2] - low) / (high - low) * canvas.size
    uv[..., 1] = canvas.size[1] - uv[..., 1]
    w, h = canvas.size
    scale = 8
    faces = np.rint(uv * scale - 0.5).astype(np.int32)
    mask = np.empty((h, w), np.uint8)
    for y in range(0, h, 64):
        rows = min(64, h - y)
        tile = np.zeros((scale * rows, scale * w), np.uint8)
        for face in faces - np.array([0, y * scale], np.int32):
            cv2.fillConvexPoly(tile, face, 255)
        mask[y : y + rows] = cv2.resize(
            tile, (w, rows), interpolation=cv2.INTER_AREA
        )
    return mask


def _maps(
    field: Field,
    condition: Condition,
    carpet: Carpet,
    asset: Asset,
    canvas: Canvas,
    mask: np.ndarray,
) -> tuple[np.ndarray, ...]:
    seed = condition.seed + 7120
    film = None
    if condition.paint != "tape":
        film = Paint.sample(
            seed,
            condition.paint,
            condition.fade,
            field,
            thin_spray=condition.venue == "convention-hall",
        )
    lines = Canvas(canvas.bounds, canvas.size, seed)
    return paint_field(
        Layer(field, carpet, asset, canvas),
        canvas,
        film,
        mask,
        lines,
        carpet.patch,
        carpet.brightness,
    )


def _save_map(path: Path, image: np.ndarray) -> None:
    if path.exists():
        return
    ok, data = cv2.imencode(
        ".png",
        cv2.cvtColor(image, cv2.COLOR_RGB2BGR),
        [
            cv2.IMWRITE_PNG_COMPRESSION,
            1,
            cv2.IMWRITE_PNG_FILTER,
            cv2.IMWRITE_PNG_FILTER_SUB,
        ],
    )
    if not ok:
        raise OSError(path)
    with publish(path) as output:
        output.write(data.tobytes())


def _textured(
    path: Path, mesh: trimesh.Trimesh, uv: np.ndarray, *, pile: bool = False
) -> None:
    """Share external maps. Blade normals already include the pile direction."""
    color, finish, normal = [gltf.texture(path.parent / name) for name in MAPS]
    material = {
        "name": "yarn" if pile else "carpet",
        "doubleSided": True,
        "pbrMetallicRoughness": {
            "baseColorTexture": color,
            "metallicRoughnessTexture": finish,
            "metallicFactor": 1,
            "roughnessFactor": 1,
        },
    }
    if not pile:
        material["normalTexture"] = normal
    gltf.write(path, [gltf.Primitive(mesh, material, uv)])


def build(
    field: Field,
    condition: Condition,
    lookup: Lookup,
    cache: Path,
    *,
    sunlit: bool | None = None,
) -> tuple[Path, Path]:
    """Build the ground and its raised painted or taped semantic surface."""
    carpet, asset, canvas, folder = _atlas(
        field, condition, lookup, cache, sunlit=sunlit
    )
    paths = folder / "ground.glb", folder / "markings.glb"
    if all(p.is_file() for p in paths):
        return paths
    strokes = paint(field) if condition.paint != "tape" else None
    mask = (
        _mask(strokes, canvas)
        if strokes is not None
        else np.empty(canvas.size[::-1], np.uint8)
    )
    color, normal, finish = _maps(field, condition, carpet, asset, canvas, mask)
    for name, pixels in zip(MAPS, (color, finish, normal), strict=True):
        _save_map(folder / name, pixels)
    low, high = canvas.bounds
    for path, faces in zip(paths, (ground(field), strokes), strict=True):
        if faces is None:
            tape = tape_mesh(
                field, condition.seed + 7120, condition.fade, carpet.brightness
            )
            gltf.write(path, [tape])
        else:
            vertices = faces.reshape(-1, 3)
            mesh = trimesh.Trimesh(
                vertices, np.arange(len(vertices)).reshape(-1, 3), process=False
            )
            _textured(path, mesh, (vertices[:, :2] - low) / (high - low))
    return paths


CELL = 0.05
BLADES_PER_TUFT = 6
BLADES_PER_M2 = 18000
EXPECTED_LIMIT = 140000
FULL_DISTANCE, FADE_DISTANCE = 1.5, 2.9


def _tufts(
    canvas: Canvas,
    carpet: Carpet,
    cameras: tuple[Camera, ...],
    rng: np.random.Generator,
) -> tuple[np.ndarray, np.ndarray]:
    """Cull against both projections to share pile between matching rays."""
    low, high = canvas.bounds
    shape = np.floor((high - low) / CELL).astype(int)
    cells = np.indices(tuple(shape)).reshape(2, -1).T
    corners = low + cells * CELL
    centers = np.column_stack((corners + CELL / 2, np.zeros(len(cells))))
    visible = np.zeros(len(cells), bool)
    for camera in cameras:
        pixels, z = camera.project(centers)
        size = np.array([camera.width, camera.height])
        margin = size * 0.06
        visible |= (z > CELL) & np.all(
            (pixels > -margin) & (pixels < size + margin), axis=1
        )
    distance = np.linalg.norm(centers - cameras[0].pos, axis=1)
    fade = np.clip(
        (FADE_DISTANCE - distance) / (FADE_DISTANCE - FULL_DISTANCE), 0, 1
    )
    fade = fade * fade * (3 - 2 * fade)
    selected = visible & (fade > 0.02)
    # Increase density at short range and for short, thin pile.
    crowd = np.clip((1.2 / np.maximum(distance[selected], 0.01)) ** 2, 1, 9)
    density = BLADES_PER_M2 * np.clip((0.013 / carpet.blade) ** 0.5, 0.7, 1.4)
    expected = density / BLADES_PER_TUFT * CELL**2 * (fade[selected] * crowd)
    expected *= min(
        1, EXPECTED_LIMIT / BLADES_PER_TUFT / max(expected.sum(), 1)
    )
    owners = np.repeat(np.flatnonzero(selected), rng.poisson(expected))
    roots = corners[owners] + rng.uniform(0, CELL, (len(owners), 2))
    return roots, fade[owners]


def _ribbons(
    roots: np.ndarray,
    direction: np.ndarray,
    rise: np.ndarray,
    half: np.ndarray,
    length: np.ndarray,
) -> tuple[np.ndarray, np.ndarray]:
    """Bend five vertices per side. Separate the two faces by 0.1 mm."""
    vertices = np.empty((len(roots), 5, 3), np.float32)
    middle = roots + direction * (length * 0.42)[:, None]
    vertices[:, 0, :2], vertices[:, 1, :2] = roots - half, roots + half
    vertices[:, 2, :2], vertices[:, 3, :2] = middle - half, middle + half
    vertices[:, 4, :2] = roots + direction * length[:, None]
    vertices[:, :2, 2] = 0
    vertices[:, 2:4, 2] = (length * rise * 0.62)[:, None]
    vertices[:, 4, 2] = length * rise
    across = np.column_stack((half, np.zeros(len(roots))))
    along = np.column_stack((direction, rise))
    front = np.cross(across, along)
    front /= np.linalg.norm(front, axis=1, keepdims=True)
    front = front[:, None].astype(np.float32)
    both = np.concatenate(
        (vertices + 0.00005 * front, vertices - 0.00005 * front), axis=1
    )
    np.maximum(both[..., 2], 0, out=both[..., 2])
    # Translucent yarn receives much of its light from above on both sides.
    normals: np.ndarray = np.repeat(
        np.concatenate((front, -front), axis=1), 5, axis=1
    )
    normals[..., 2] += 1.2
    normals /= np.linalg.norm(normals, axis=2, keepdims=True)
    return both, normals


def _grow(
    canvas: Canvas, carpet: Carpet, cameras: tuple[Camera, ...]
) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    rng = np.random.default_rng([canvas.seed, 7143])
    tufts, fade = _tufts(canvas, carpet, cameras, rng)
    # Neighbouring tufts tend to lean together along the brushing direction.
    x, y = (tufts * 2 * np.pi).T
    turn = 0.5 * np.sin(x * 3.1 + 1.3 * np.sin(y * 2.3))
    turn += 0.5 * np.sin(y * 4.7 + 1.1 * np.sin(x * 3.7))
    turn += rng.normal(0, 0.5, len(tufts))
    lean = 0.35 + 1.6 * carpet.brushed + rng.normal(0, 0.12, len(tufts))
    owner = np.repeat(np.arange(len(tufts)), BLADES_PER_TUFT)
    count = len(owner)
    angle = carpet.heading + turn[owner]
    direction = (
        np.column_stack((np.cos(angle), np.sin(angle))) * lean[owner, None]
    )
    direction += rng.normal(0, 0.38, (count, 2))
    # The atlas already represents the lower part of the pile.
    length = 0.55 * carpet.blade * rng.uniform(0.6, 1.1, count)
    length *= 0.4 + 0.6 * fade[owner]
    norm = np.linalg.norm(direction, axis=1)
    reach = np.minimum(norm, 0.93)
    direction *= (reach / np.maximum(norm, 1e-12))[:, None]
    roots = tufts[owner] + rng.normal(0, 0.0016, (count, 2))
    twist = angle + rng.normal(0, 0.9, count) + np.pi / 2
    width = rng.uniform(0.0011, 0.0021, count)
    half = np.column_stack((np.cos(twist), np.sin(twist))) * width[:, None] / 2
    vertices, normals = _ribbons(
        roots, direction, np.sqrt(1 - reach**2), half, length
    )
    return vertices, normals, roots


def _yarn_uv(color: np.ndarray, row: np.ndarray, col: np.ndarray) -> np.ndarray:
    """Choose a typical nearby tone instead of a dark gap between tufts."""
    h, w = color.shape[:2]
    green = color[..., 1].astype(np.float32)
    typical = cv2.blur(green, (7, 7))[row, col] * 1.08
    best = np.full(len(row), np.inf, np.float32)
    u, v = col.copy(), row.copy()
    for dy, dx in ((0, 0), (-1, 1), (1, 2), (2, -1), (-2, -2)):
        y, x = (row + dy).clip(0, h - 1), (col + dx).clip(0, w - 1)
        error = np.abs(green[y, x] - typical)
        better = error < best
        best[better] = error[better]
        u[better], v[better] = x[better], y[better]
    return np.column_stack((u + 0.5, h - v - 0.5)) / (w, h)


def _uncovered(
    folder: Path, roots: np.ndarray, vertices: np.ndarray
) -> np.ndarray:
    """Keep blades whose entire projected footprint clears the tape."""
    mesh = trimesh.load_mesh(
        folder / "markings.glb", process=False, skip_materials=True
    )
    triangles = mesh.triangles[..., :2]
    centers = triangles.mean(axis=1)
    reach = np.linalg.norm(vertices[..., :2] - roots[:, None], axis=2).max()
    radius = np.linalg.norm(triangles - centers[:, None], axis=2).max(axis=1)
    nearby = KDTree(roots).query_ball_point(centers, radius + reach)
    clear = np.ones(len(roots), bool)
    for face, indices in zip(triangles, nearby, strict=True):
        if indices:
            # Faces wind counterclockwise. Require a separating edge even
            # for blades leaning into the tape from roots outside the strip.
            normals = (np.roll(face, -1, axis=0) - face)[:, ::-1] * [1, -1]
            side = vertices[indices, :, :2] @ normals.T
            clear[indices] &= (
                side.min(axis=1) > (face * normals).sum(axis=1)
            ).any(axis=1)
    return clear


def _patches(
    field: Field,
    condition: Condition,
    canvas: Canvas,
    carpet: Carpet,
    cameras: tuple[Camera, ...],
    folder: Path,
    key: str,
) -> dict[str, Path]:
    vertices, normals, roots = _grow(canvas, carpet, cameras)
    if not len(roots):
        return {}
    w, h = canvas.size
    x, y = ((roots - canvas.bounds[0]) * PIXELS_PER_METER).astype(int).T
    row, col = (h - 1 - y).clip(0, h - 1), x.clip(0, w - 1)
    if condition.paint == "tape":
        groups = {"turf": _uncovered(folder, roots, vertices)}
    else:
        painted = _mask(paint(field), canvas)[row, col] > 127
        groups = {"turf": ~painted, "markings": painted}
    color = cv2.imread(str(folder / MAPS[0]), cv2.IMREAD_COLOR_RGB)
    if color is None:
        raise OSError(folder / MAPS[0])
    uv = _yarn_uv(color, row, col)
    faces = np.array([[0, 1, 2], [1, 3, 2], [2, 3, 4]])
    faces = np.concatenate((faces, faces[:, ::-1] + 5))
    paths = {}
    for name, chosen in groups.items():
        if not chosen.any():
            continue
        path = folder / f"{name}-{key}.glb"
        paths[name] = path
        if not path.exists():
            first = 10 * np.arange(int(chosen.sum()))[:, None, None]
            mesh = trimesh.Trimesh(
                vertices[chosen].reshape(-1, 3),
                (faces + first).reshape(-1, 3),
                vertex_normals=normals[chosen].reshape(-1, 3),
                process=False,
            )
            _textured(path, mesh, np.repeat(uv[chosen], 10, axis=0), pile=True)
    return paths


def blades(
    field: Field,
    condition: Condition,
    lookup: Lookup,
    cache: Path,
    cameras: tuple[Camera, ...],
    *,
    sunlit: bool | None = None,
) -> dict[str, Path]:
    """Return only this camera pose's visible pile, shared by its two views."""
    carpet, _, canvas, folder = _atlas(
        field, condition, lookup, cache, sunlit=sunlit
    )
    key = content_key(
        [
            (
                c.width,
                c.height,
                c.world_to_camera.tolist(),
                c.intrinsics.tolist(),
            )
            for c in cameras
        ]
    )
    index = folder / f"{key}.json"
    if index.exists():
        return {
            k: folder / v for k, v in json.loads(index.read_bytes()).items()
        }
    # A previous writer may have stopped between the colour and finish maps.
    if not all(
        (folder / name).is_file() for name in (*MAPS[:2], "markings.glb")
    ):
        build(field, condition, lookup, cache, sunlit=sunlit)
    paths = _patches(field, condition, canvas, carpet, cameras, folder, key)
    with publish(index) as output:
        output.write(json.dumps({k: p.name for k, p in paths.items()}).encode())
    return paths
