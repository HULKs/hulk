"""Measure distinguishable paint in the final RGB at each training size."""

import cv2
import numpy as np
from scipy.ndimage import distance_transform_edt
from scipy.spatial.distance import cdist

from ..camera import Camera
from ..fields import Field
from .geometry import normals
from .view import View, bounds, patch, region, remap


def recognizable(
    rgb: np.ndarray,
    ground: np.ndarray,
    paint: np.ndarray,
    *,
    measured: bool = False,
) -> np.ndarray:
    """Compare brightness and Lab colour to a turf-only neighbourhood."""
    rgb = rgb.astype(np.float32)
    lab = cv2.cvtColor(rgb / 255, cv2.COLOR_RGB2Lab)
    luma = rgb @ np.array([0.2126, 0.7152, 0.0722], np.float32)
    turf = ground.astype(np.float32)
    weight = cv2.GaussianBlur(turf, (0, 0), 8)
    missing = paint & (weight <= 0.02)
    if not ground.any():
        return np.zeros_like(paint)
    # A bright fringe can contaminate the nearest turf sample on wide tape.
    # Use a flat window only where the Gaussian found too little turf.
    window = (65, 65)
    wide = None
    if measured and missing.any():
        mass = cv2.blur(turf, window)
        wide = missing & (mass > 0.02)
        weight[wide] = mass[wide]
        missing &= ~wide
    nearest = ()
    if missing.any():
        indices = distance_transform_edt(
            ~ground, return_distances=False, return_indices=True
        )
        nearest = tuple(indices[:, missing])

    def difference(values: np.ndarray) -> np.ndarray:
        channel = np.s_[..., None] if values.ndim == 3 else np.s_[...]
        masked = values * turf[channel]
        blurred = cv2.GaussianBlur(masked, (0, 0), 8)
        if wide is not None:
            blurred[wide] = cv2.blur(masked, window)[wide]
        reference = blurred / np.maximum(weight[channel], 1e-6)
        if nearest:
            reference[missing] = values[nearest]
        return values - reference

    return paint & (
        (difference(luma) >= 6) | (np.linalg.norm(difference(lab), axis=2) >= 6)
    )


def offsets(
    view: View, x: np.ndarray, y: np.ndarray, position: list
) -> np.ndarray:
    world = view.world(x, y)
    return world[:, :2] - position[:2]


def sectors(delta: np.ndarray) -> np.ndarray:
    """Group points into the core (-1) and four cardinal arms."""
    axis = np.abs(delta).argmax(axis=1)
    arm = 2 * axis + (delta[np.arange(len(axis)), axis] > 0)
    return np.where(np.abs(delta).max(axis=1) <= 0.04, -1, arm)


def complete(
    view: View, nominal: np.ndarray, visible: np.ndarray, position: list
) -> bool:
    x, y = cv2.findNonZero(nominal.view(np.uint8)).reshape(-1, 2).T
    color = visible[y, x]
    groups = sectors(offsets(view, x, y, position))
    if color.mean() < 0.35:
        return False
    for i in range(4):
        arm = color[groups == i]
        if len(arm) >= 3 and arm.mean() < 0.35:
            return False
    return True


def occluded(
    view: View, surface: np.ndarray, triangles: np.ndarray, position: list
) -> bool:
    """Sample expected geometry too, since an entire arm may be missing."""
    samples = []
    for a, b, c in triangles:
        edge = max(np.linalg.norm(b - a), np.linalg.norm(c - a))
        n = min(int(np.ceil(edge / 0.01)), 60)
        i, j = np.tril_indices(n + 1)
        u, v = (n - i[:, None]) / max(n, 1), j[:, None] / max(n, 1)
        samples.append(a + (b - a) * u + (c - a) * v)
    points = np.concatenate(samples)
    uv, z = view.camera.project(points)
    h, w = surface.shape
    valid = (z > 0) & ((uv >= 0) & (uv < [w, h])).all(axis=1)
    x, y = uv[valid].astype(int).T
    groups = sectors(points[valid, :2] - position[:2])
    for i in range(-1, 4):
        # Perspective can send many samples to one pixel. Count it once.
        pixels = np.unique((y * w + x)[groups == i])
        if len(pixels) >= 3 and (~surface.flat[pixels]).mean() >= (
            0.5 if i == -1 else 0.6
        ):
            return True
    return False


def _contrast(paint: np.ndarray, turf: np.ndarray) -> np.ndarray:
    r, g, b = np.moveaxis(paint.astype(float) - turf, -1, 0)
    return np.maximum(0.299 * r + 0.587 * g + 0.114 * b, (r + b - 2 * g) / 3)


def kickoff(
    view: View, visible: np.ndarray, position: list, field: Field
) -> bool:
    """A kickoff mark must widen the halfway stripe on both sides."""
    y, x = np.where(visible & (view.depth > 0))
    delta = offsets(view, x, y, position)
    dash = field.mark_shape == "cross"
    diameter = field.mark_diameter
    stroke = field.mark_stroke if dash else diameter
    half = field.line_width / 2
    wings = np.abs(delta[:, 0]) > half
    if dash:
        wings &= (np.abs(delta[:, 1]) <= stroke / 2 + 0.005) & (
            np.abs(delta[:, 0]) <= diameter / 2 + 0.005
        )
    else:
        wings &= np.linalg.norm(delta, axis=1) <= stroke / 2 + 0.005
    if not wings.any():
        return False
    free = diameter / 2 - half
    axis, _ = view.camera.project(np.add(position, [[0, 0, 0], [0, stroke, 0]]))
    offset = axis[1] - axis[0]
    offset *= max(1, 3 / max(np.linalg.norm(offset), 1e-6))
    across = (offset / max(np.linalg.norm(offset), 1e-6))[::-1] * [1, -1]
    tips, _ = view.camera.project(
        np.add(position, [[free, 0, 0], [-free, 0, 0]])
    )
    span = np.min(np.abs((tips - axis[0]) @ across))
    if span < 0.9:
        return False
    # Compare against the same distance from the stripe along its length.
    sites = np.column_stack([x[wings], y[wings]])[:, None] + np.array(
        [-offset, offset]
    )
    u, v = sites.astype("f").transpose(2, 0, 1)
    reference = remap(view.rgb, u, v, cv2.INTER_LINEAR, cv2.BORDER_REPLICATE)
    signal = _contrast(view.rgb[y[wings], x[wings]], reference.mean(axis=1))
    reach = np.array([-1, 1])[:, None] * delta[wings, 0] - half
    short = dash and (
        (reach > 0).sum(axis=1).min() < 3 or reach.max(axis=1).min() < free / 2
    )
    for side in reach:
        evidence = np.sort(signal[side > 0])[-4:]
        if len(evidence) < 2 or np.clip(evidence - 4, 0, 12).sum() < 18:
            return False
        if short and (
            side.max() < free * max(0.3, 0.5 - 0.5 / span) or evidence[-2] < 20
        ):
            return False
    return True


def penalty(
    view: View,
    ground: np.ndarray,
    visible: np.ndarray,
    pixel: np.ndarray,
    scale: float,
) -> bool:
    """A compact patch at the anchor may include optical spread onto turf."""
    roi = region(bounds(visible), round(4 * scale))
    rgb, turf, paint = view.rgb[roi], ground[roi], visible[roi]
    if turf.sum() < 4:
        return False
    signal = _contrast(rgb, np.median(rgb[turf], axis=0))
    peak = np.percentile(signal[paint], 90)
    noise = np.median(np.abs(signal[turf]))
    if peak < max(10, 4 * noise):
        return False
    # Reject glints as common in nearby grass as in the mark.
    grass = turf & (
        cv2.dilate(paint.view(np.uint8), np.ones((3, 3), np.uint8)) == 0
    )
    bright = signal >= 0.8 * peak
    if (grass & bright).sum() >= max(
        4, (paint & bright).sum(), 0.1 * grass.sum()
    ):
        return False
    core = (turf | paint) & (signal >= max(6, 2 * noise, peak * 0.12))
    _, labels = cv2.connectedComponents(core.view(np.uint8))
    anchor = pixel.astype(int) - [roi[1].start, roi[0].start]
    for label in np.unique(labels[patch(anchor)]):
        selected = labels == label
        if not label or (paint & selected).sum() < 3:
            continue
        coords = np.argwhere(selected)
        if len(coords) < (5 if peak >= 30 else 9):
            continue
        minor, major = np.linalg.eigvalsh(np.cov(coords.T))
        if minor >= 0.09 and major <= 100 * minor:
            return True
        # A long foreshortened dash still needs a thick, graded core.
        if (
            scale > 1
            and minor >= 0.4
            and peak >= max(30, 6 * noise)
            and major <= 225 * minor
            and np.percentile(signal[selected], 25) < 0.8 * peak
        ):
            return True
    return False


def _project_arm(camera: Camera, arm: np.ndarray, width: float) -> np.ndarray:
    """Resample along the projected curve at one-pixel intervals."""
    normal = normals(arm[:, :2])
    edge = arm.copy()
    edge[:, :2] += normal * width / 2
    uv, z = camera.project(np.stack([arm, edge]))
    valid = np.isfinite(uv).all(axis=(0, 2)) & (z > camera.near).all(axis=0)
    n = np.cumprod(valid).sum()
    if n < 2:
        return np.empty((0, 3))
    center, side = uv[:, :n] - 0.5
    ds = np.linalg.norm(np.diff(center, axis=0), axis=1)
    distance = np.r_[0, np.cumsum(ds)]
    normal = normals(center)
    radius = np.abs(((side - center) * normal).sum(axis=1))
    reach = np.clip(6 * radius[0] + 5, 32, 128)
    steps = np.arange(0, min(distance[-1] + 0.01, reach))
    return np.column_stack(
        [np.interp(steps, distance, v) for v in (*center.T, radius)]
    )


def junction(
    view: View,
    ground: np.ndarray,
    paint: np.ndarray,
    arms: list[np.ndarray],
    width: float,
    *,
    adaptive: bool,
) -> bool:
    """Each arm needs its own ridge beyond the shared core."""
    paths = [_project_arm(view.camera, arm, width) for arm in arms]
    if not paths or min(map(len, paths)) < 5:
        return False
    for i, path in enumerate(paths):
        center, radius = path[:, :2], path[:, 2]
        others = np.concatenate(paths[:i] + paths[i + 1 :])
        distinct = (cdist(center, others[:, :2]) - others[:, 2]).min(
            axis=1
        ) >= 1
        eligible = np.flatnonzero(distinct & (np.arange(len(path)) >= 3))
        if len(eligible) < 2:
            return False
        start = eligible[0]
        scale = max(1, view.camera.width / 544)
        margin = np.maximum(2 * scale, radius / 2) if adaptive else 2
        offset = normals(center) * (radius + margin)[:, None]
        sites = np.stack([center, center - offset, center + offset], axis=1)
        u, v = sites.astype("f").transpose(2, 0, 1)
        values = cv2.remap(view.rgb, u, v, cv2.INTER_LINEAR)
        turf = cv2.remap(ground.view(np.uint8), u, v, cv2.INTER_NEAREST) > 0
        stripe = (
            cv2.remap(paint.view(np.uint8), u, v, cv2.INTER_NEAREST)[:, 0] > 0
        )
        surface = stripe | ((radius < 0.75) & turf[:, 0])
        contrast = _contrast(values[:, 0, None], values[:, 1:])
        flank = turf[:, 1:]
        ridge = np.where(flank, contrast, np.inf).min(axis=1)
        evidence = np.where(surface & flank.any(axis=1) & distinct, ridge, 0)
        # Each pair contributes at most 20. Require two strong pairs,
        # or three when searching the larger adaptive window.
        if adaptive:
            reach = round(max(15 * scale, 2 * radius[start]))
            blocked = np.flatnonzero(~(stripe | turf[:, 0]))
            stop = (
                min(start + reach, blocked[0])
                if len(blocked)
                else start + reach
            )
            section = evidence[start:stop]
            if len(section) < 3 or not continuous(section, reach, 54):
                return False
        elif not continuous(
            evidence[start : start + (15 if len(paths) > 2 else 9)], 8, 36
        ):
            return False
    return True


def continuous(signal: np.ndarray, core: int, minimum: int) -> bool:
    """Credit the weaker adjacent sample, limiting isolated highlights."""
    strength = np.clip(np.minimum(signal[1:], signal[:-1]) - 3, 0, 20)
    return bool(
        strength[:core].sum() >= 12
        and strength.sum() >= (18 if len(strength) == 1 else minimum)
    )
