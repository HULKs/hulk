"""Avoid poses resolving suspect paint before rendering a captured field."""

import numpy as np
from numpy.lib.stride_tricks import sliding_window_view
from scipy.spatial.distance import cdist

from ..camera import Camera
from ..labels.geometry import normals
from ..labels.lines import RESOLVABLE_WIDTH, SAMPLE_STEP
from ..records import VIEWS, CameraPose
from .venue import Venue

TRACE_TOLERANCE = 0.025


def sample(points: np.ndarray) -> np.ndarray:
    """Resample a trace or both ribbon edges by centreline distance."""
    axis = points.mean(axis=1) if points.ndim == 3 else points
    delta = np.diff(axis, axis=0)
    if points.ndim == 2 and (not len(delta) or not delta.any(axis=1).all()):
        message = "Pick distinct points along each stretch"
        raise ValueError(message)
    arc = np.r_[0, np.cumsum(np.linalg.norm(delta, axis=1))]
    t = np.linspace(0, arc[-1], 1 + round(arc[-1] / SAMPLE_STEP))
    return np.column_stack(
        [np.interp(t, arc, x) for x in points.reshape(len(points), -1).T]
    ).reshape(len(t), *points.shape[1:])


def nearby_trace(
    points: np.ndarray, starts: np.ndarray, ends: np.ndarray
) -> np.ndarray:
    """Measure to continuous traces, independent of station spacing."""
    delta = ends - starts
    radius = TRACE_TOLERANCE + np.linalg.norm(delta, axis=1) / 2
    i, j = np.nonzero(cdist(points, (starts + ends) / 2) <= radius)
    offset = points[i] - starts[j]
    direction = delta[j]
    length2 = (direction**2).sum(axis=1).clip(min=1e-16)
    t = ((offset * direction).sum(axis=1) / length2).clip(0, 1)
    distance = np.linalg.norm(offset - t[:, None] * direction, axis=1)
    nearby = np.zeros(len(points), bool)
    nearby[i[distance <= TRACE_TOLERANCE]] = True
    return nearby


def consecutive(mask: np.ndarray) -> bool:
    return len(mask) >= 3 and bool(
        sliding_window_view(mask, 3).all(axis=1).any()
    )


def _resolved(camera: Camera, edges: np.ndarray, nearby: np.ndarray) -> bool:
    """Require three consecutive stations at least three pixels wide."""
    uv, depth = camera.project(edges.mean(axis=1))
    inside = ((uv >= 0) & (uv < [camera.width, camera.height])).all(axis=1)
    inside &= (depth > camera.near) & (depth < camera.far)
    with np.errstate(invalid="ignore"):
        normal = normals(uv)
        a, b = camera.project(edges)[0].swapaxes(0, 1)
        width = np.abs(((a - b) * normal).sum(axis=1))
    visible = nearby & inside & (width >= RESOLVABLE_WIDTH)
    return consecutive(visible)


def avoid(venue: Venue, appearance: str, pose: CameraPose) -> bool:
    """Retry a pose before rendering if either crop resolves suspect tape."""
    from ..scene.observer import camera

    volume = venue.volume(appearance, np.asarray(pose.position))
    if not volume.doubts:
        return False
    survey = venue.survey
    traces = [survey.doubts[k] for k in volume.doubts]
    starts = np.concatenate([trace[:-1] for trace in traces])
    ends = np.concatenate([trace[1:] for trace in traces])
    cameras = [camera(pose, w, h) for w, h, _ in VIEWS]
    for ribbon in survey.ribbons.values():
        edges = sample(ribbon)
        nearby = nearby_trace(edges.mean(axis=1), starts, ends)
        if nearby.sum() >= 3 and any(
            _resolved(c, edges, nearby) for c in cameras
        ):
            return True
    return False
