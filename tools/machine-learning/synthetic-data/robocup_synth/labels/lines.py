"""Visible stretches of field paint, in OpenCV pixel-centre coordinates."""

from itertools import pairwise

import cv2
import numpy as np

from ..camera import Camera
from .geometry import edges, length, normals
from .training import line_ignores
from .view import View, remap

# Refine geometry before looking for breaks. Compress only within one run.
SPACING = 0.45
CHORD_ERROR = 0.02
SAMPLE_STEP = 0.025
RESOLVABLE_WIDTH = 3
KINDS = (
    "sideline",
    "goal_line",
    "center_line",
    "penalty_area",
    "goal_area",
    "center_circle",
    "corner_arc",
)


def _sample(line: dict, width: float, camera: Camera) -> np.ndarray:
    """Start at measured stations or every 25 mm on procedural strokes."""

    def projected(t: np.ndarray) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
        uv, z = camera.project(edges(line, width, t).mean(axis=0))
        uv[z <= 0] = np.nan
        near = ((uv > -2) & (uv < [camera.width + 2, camera.height + 2])).all(
            axis=1
        )
        return uv, np.asarray(near), z

    count = (
        len(line["edges"])
        if line["kind"] == "ribbon"
        else max(3, int(np.ceil(length(line) / SAMPLE_STEP)) + 1)
    )
    t = np.linspace(0, 1, count)
    while True:
        mid = (t[:-1] + t[1:]) / 2
        ends, near, z = projected(t)
        middle, between, _ = projected(mid)
        if line["kind"] == "ribbon":
            # A sparse interval can cross the crop with both ends and its
            # midpoint outside. Also bisect if one end is behind the eye.
            low = np.minimum(ends[:-1], ends[1:])
            high = np.maximum(ends[:-1], ends[1:])
            size = [camera.width, camera.height]
            between |= ((high >= 0) & (low < size)).all(axis=1)
            between |= np.diff(z > 0) & (
                np.maximum(z[:-1], z[1:]) >= camera.near
            )
        spacing = np.linalg.norm(np.diff(ends, axis=0), axis=1)
        error = np.linalg.norm(middle - (ends[:-1] + ends[1:]) / 2, axis=1)
        split = (between | near[:-1] | near[1:]) & ~(
            (spacing <= SPACING) & (error <= CHORD_ERROR)
        )
        # A near-plane crossing can have unbounded projected length.
        split &= np.diff(t) > 1e-9
        if not split.any():
            return t
        t = np.sort(np.concatenate((t, mid[split])))


def _visibility(
    view: View,
    uv: np.ndarray,
    z: np.ndarray,
    semantic: np.ndarray,
    classes: tuple[str, ...],
) -> np.ndarray:
    camera = view.camera
    reason = np.full(len(z), "outside_image", dtype="<U16")
    reason[z <= 0] = "behind_camera"
    reason[(z > 0) & (z < camera.near)] = "near_clip"
    reason[z > camera.far] = "far_clip"
    inside = ((uv >= 0) & (uv <= [camera.width - 1, camera.height - 1])).all(
        axis=1
    )
    i = np.flatnonzero(inside & (z >= camera.near) & (z <= camera.far))
    x, y = np.rint(uv[i]).astype(int).T
    depth = view.depth[y, x]
    ids = semantic[y, x]
    # Turf can be closer than the centreline at grazing angles. Never
    # bridge a foreground actor or net, even with ambiguous depth.
    close = depth < z[i] - np.maximum(0.03, z[i] * 0.01)
    ground = np.isin(ids, [classes.index("turf"), classes.index("line_paint")])
    other = np.isin(ids, [classes.index("background"), classes.index("floor")])
    reason[i] = "visible"
    reason[i[other & close]] = "depth_occlusion"
    reason[i[depth == 0]] = "unknown_depth"
    reason[i[~(ground | other)]] = "occlusion"
    return reason


def _vertices(uv: np.ndarray) -> list[int]:
    """Keep endpoints with at most 6 px spacing and 0.15 px error per chord."""
    arc = np.r_[0, np.cumsum(np.linalg.norm(np.diff(uv, axis=0), axis=1))]
    keep = [0]
    while keep[-1] + 1 < len(uv):
        a = keep[-1]
        b = max(a + 1, int(arc.searchsorted(arc[a] + 6, side="right")) - 1)
        while b > a + 1:
            chord = uv[b] - uv[a]
            delta = uv[a:b] - uv[a]
            along = np.clip(delta @ chord / max(chord @ chord, 1e-15), 0, 1)
            if (
                np.linalg.norm(delta - along[:, None] * chord, axis=1).max()
                <= 0.15
            ):
                break
            b = (a + b) // 2
        keep.append(b)
    return keep


def _evidence(points: list[dict], luma: np.ndarray, turf: np.ndarray) -> dict:
    """Integrate contrast and paint support independently of occlusion."""
    if len(points) == 1:
        points[0].update(ideal_paint_fraction=None, luma_contrast=None)
        return {"length_px": 0.0, "supported_length_px": 0.0}
    uv = np.array([p["uv"] for p in points])
    normal = -normals(uv, 1e-15)
    radius = np.array([p["width_px"] for p in points]) / 2
    # Estimate stripe area on a 4x4 grid within the nearest pixel.
    axis = (np.arange(4) + 0.5) / 4 - 0.5
    grid = np.stack(np.meshgrid(axis, axis), axis=-1).reshape(16, 2)
    offsets = (np.rint(uv) - uv)[:, None] + grid
    distance = np.abs((offsets * normal[:, None]).sum(axis=2))
    fraction = (distance <= radius[:, None]).mean(axis=1)
    # Compare against turf two pixels beyond either projected edge.
    flank = normal * (radius[:, None] + 2)
    sites = np.stack((uv, uv - flank, uv + flank), axis=1).astype(np.float32)
    x, y = sites[..., 0], sites[..., 1]
    values = remap(luma, x, y, cv2.INTER_LINEAR).astype(float)
    valid = remap(turf, x, y, cv2.INTER_NEAREST)[:, 1:] > 0
    background = (values[:, 1:] * valid).sum(axis=1) / valid.sum(axis=1).clip(
        min=1
    )
    support = np.zeros(len(points))
    for i, point in enumerate(points):
        tangent = bool(normal[i].any())
        measured = tangent and valid[i].any()
        contrast = float(values[i, 0] - background[i])
        point.update(
            ideal_paint_fraction=float(fraction[i]) if tangent else None,
            luma_contrast=round(contrast, 3) if measured else None,
        )
        support[i] = (
            measured
            and contrast >= 8
            and (point["paint_supported"] or fraction[i] >= 0.125)
        )
    lengths = np.linalg.norm(np.diff(uv, axis=0), axis=1)
    supported = lengths @ ((support[1:] + support[:-1]) / 2)
    return {
        "length_px": round(float(lengths.sum()), 6),
        "supported_length_px": round(float(supported), 6),
    }


def _stretches(
    line: dict,
    width: float,
    camera: Camera,
    view: View,
    semantic: np.ndarray,
    classes: tuple[str, ...],
    luma: np.ndarray,
    turf: np.ndarray,
) -> list[dict]:
    t = _sample(line, width, camera)
    sides = edges(line, width, t)
    xyz = sides.mean(axis=0)
    uv, depth = camera.project(xyz)
    state = _visibility(view, uv, depth, semantic, classes)
    if not (state == "visible").any():
        return []
    # Measure perpendicular width, even on a foreshortened stroke.
    a, b = camera.project(sides)[0]
    widths = np.abs(((b - a) * normals(uv, 1e-15)).sum(axis=1))
    ranges = np.linalg.norm(xyz - camera.pos, axis=1)
    name = line["id"]
    kind = next((k for k in KINDS if name.startswith(k)), name)
    stretches = []
    cuts = np.r_[0, np.flatnonzero(state[1:] != state[:-1]) + 1, len(t)]
    for start, end in pairwise(cuts):
        if state[start] != "visible":
            continue
        points = []
        for offset in _vertices(uv[start:end]):
            i = start + offset
            x, y = np.rint(uv[i]).astype(int)
            points.append(
                {
                    "uv": uv[i].round(6).tolist(),
                    "field_xyz_m": xyz[i].round(8).tolist(),
                    "line_parameter": float(t[i]),
                    "resolvable": bool(widths[i] >= RESOLVABLE_WIDTH),
                    "paint_supported": bool(
                        semantic[y, x] == classes.index("line_paint")
                    ),
                    "width_px": float(widths[i]),
                    "visibility": "visible",
                    "optical_depth_m": float(depth[i]),
                    "camera_distance_m": float(ranges[i]),
                }
            )
        stretches.append(
            {
                "line_id": name,
                "line_type": kind,
                "stretch_id": len(stretches) + 1,
                "geometry_kind": line["kind"],
                "source_geometry": public_geometry(line),
                "start_reason": state[start - 1] if start else "line_endpoint",
                "end_reason": state[end] if end < len(t) else "line_endpoint",
                "endpoint_uncertainty_px": SPACING,
                "points": points,
                **_evidence(points, luma, turf),
            }
        )
    return stretches


def public_geometry(line: dict) -> dict:
    """Only the sampled, visible portions of a survey can leave the run."""
    if line["kind"] == "ribbon":
        return {"id": line["id"], "kind": "ribbon"}
    return line


def target(
    frame: dict, view: View, semantic: np.ndarray, luma: np.ndarray
) -> dict:
    """Use the delivered intrinsics and depth, including millimetre rounding."""
    c = frame["camera"]
    camera = Camera(
        c["width"],
        c["height"],
        c["near"],
        c["far"],
        np.linalg.inv(c["field_from_camera"]),
        np.array(c["K"], float),
    )
    classes = frame["segment_classes"]
    turf = (semantic == classes.index("turf")).view(np.uint8)
    width = frame["field_model"]["line_width"]
    return {
        **{
            k: frame[k]
            for k in (
                "id",
                "split",
                "family",
                "scene_seed",
                "condition_id",
                "venue",
                "image",
            )
        },
        "schema_version": "field_lines.v1",
        "coordinate_system": "pinhole_opencv_pixel_centres",
        "image_size": [camera.width, camera.height],
        "camera": c,
        "line_width_m": width,
        "ignore_regions": line_ignores(view),
        "polylines": [
            stretch
            for line in frame["field_model"]["lines"]
            for stretch in _stretches(
                line, width, camera, view, semantic, classes, luma, turf
            )
        ],
    }


def _row(
    size: np.ndarray, low: np.ndarray, high: np.ndarray, points: np.ndarray
) -> str:
    values = np.r_[
        (low + high) / (2 * size), (high - low) / size, points.ravel()
    ]
    return "0 " + " ".join(f"{n:.9f}" for n in values)


def rows(data: dict) -> tuple[list[str], list[str], list[str]]:
    """Both pose trees share five ordered samples and neighbouring ignores."""
    size = np.array(data["image_size"])
    scale = size[0] / 544
    native, padded, ignore = [], [], []
    for line in data["polylines"]:
        vertices = line["points"]
        uv = np.array([p["uv"] for p in vertices]) + 0.5
        radius = np.maximum(1, [p["width_px"] for p in vertices])[:, None] / 2
        low = (uv - radius).min(axis=0).clip(0, size)
        high = (uv + radius).max(axis=0).clip(0, size)
        arc = np.r_[0, np.cumsum(np.linalg.norm(np.diff(uv, axis=0), axis=1))]
        samples = np.linspace(0, arc[-1], 5)
        x, y = (np.interp(samples, arc, values) for values in uv.T)
        points = np.column_stack((x / size[0], y / size[1], np.full(5, 2)))
        native.append(_row(size, low, high, points))
        if line["supported_length_px"] >= max(
            12 * scale, line["length_px"] / 2
        ):
            extent = (high - low).clip(4 * scale, size)
            low = ((low + high - extent) / 2).clip(0, size - extent)
            high = low + extent
        padded.append(_row(size, low, high, points))
    for region in data["ignore_regions"]:
        xy = np.array(region["polygon"]).clip(0, size)
        ignore.append(_row(size, xy.min(axis=0), xy.max(axis=0), np.zeros(15)))
    return native, padded, ignore
