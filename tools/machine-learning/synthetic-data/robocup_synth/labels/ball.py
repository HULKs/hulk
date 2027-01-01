"""Small-ball contrast and support against the projected disc."""

import cv2
import numpy as np
import trimesh
from scipy.spatial.transform import Rotation

from ..records import Ball
from .view import View, bounds, region


def step(gray: np.ndarray, mask: np.ndarray) -> float:
    edge = mask[:-2] & ~mask[2:]
    return (
        float(np.median(gray[:-2][edge] - gray[2:][edge]))
        if edge.any()
        else 0.0
    )


def contrast(
    view: View, visible: np.ndarray, box: list, *, clipped: bool
) -> bool:
    short, long = sorted(np.subtract(box[2:], box[:2]))
    if short > 10 or visible.sum() > 100:
        return True
    roi = region(box, 4)
    mask = visible[roi]
    gray = cv2.cvtColor(view.rgb[roi], cv2.COLOR_RGB2GRAY).astype(float)
    ring = cv2.dilate(mask.view(np.uint8), np.ones((3, 3), np.uint8)) == 0
    if not ring.any():
        return False
    background = np.median(gray[ring])
    noise = np.median(np.abs(gray[ring] - background))
    delta = abs(np.median(gray[mask]) - background)
    sides = np.array(
        [
            step(a, b)
            for g, m in ((gray, mask), (gray.T, mask.T))
            for a, b in ((g, m), (g[::-1], m[::-1]))
        ]
    )

    def outline(limit: float) -> bool:
        return bool(max((sides >= limit).sum(), (sides <= -limit).sum()) >= 3)

    if not clipped and long <= 4 and not outline(10):
        return False
    if clipped and long > 2 * short:
        ends = sides[:2] if box[3] - box[1] == long else sides[2:]
        if np.min(np.abs(ends)) < 12 or ends.prod() < 0:
            return False
    if (
        not clipped
        and short >= 0.75 * long
        and mask.sum() >= 0.65 * short * long
        and delta > 2 * noise
        and outline(max(6, noise))
    ):
        return True
    # Dark and light panels can cancel in the median.
    panels = np.ptp(np.percentile(gray[mask], [10, 90]))
    texture = np.ptp(np.percentile(gray[ring], [10, 90]))
    if delta >= max(5, 0.5 * noise) or panels > max(50, 1.5 * texture):
        return bool((np.abs(sides) >= 10).sum() >= 2)
    threshold = max(12, noise)
    return bool(max((sides > threshold).sum(), (sides < -threshold).sum()) >= 3)


def label(view: View, ball: Ball, mesh: trimesh.Trimesh) -> dict:
    base = {"id": "ball", "class_name": "Ball"}
    count = view.count("ball")
    if count < 4:
        return {**base, "reason": "insufficient_visible_support"}
    visible = view.mask("ball")
    box = bounds(visible)
    clipped = (
        0 in box[:2]
        or box[2] == view.camera.width
        or box[3] == view.camera.height
    )
    rotation = Rotation.from_quat(ball.rotation, scalar_first=True).as_matrix()
    vertices = mesh.vertices @ rotation.T * ball.radius + ball.position
    full = view.camera.bbox(vertices[mesh.faces])
    entry = {
        **base,
        "task": "ball_detection",
        "class_id": 0,
        "bbox": box,
        "keypoints": [],
    }
    if not contrast(view, visible, box, clipped=clipped):
        return {**entry, "reason": "unrecognizable_ball"}
    if full is not None:
        diameter = np.subtract(full[2:], full[:2])
        stats = cv2.connectedComponentsWithStats(
            visible[region(box)].view(np.uint8)
        )[2]
        if not (stats[1:, 2:4] >= diameter / 5).all(axis=1).any():
            return {**entry, "reason": "unrecognizable_ball"}
    return {
        **entry,
        "asset_id": ball.asset_id,
        "visible_bbox": box,
        "projected_bbox": full,
        "visible_pixels": count,
        "truncated": clipped,
    }
