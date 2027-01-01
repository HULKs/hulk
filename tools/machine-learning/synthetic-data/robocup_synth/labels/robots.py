"""Surface evidence for anatomical joints and partially visible players."""

from collections import Counter
from contextlib import closing
from threading import Lock
from typing import Protocol

import cv2
import numpy as np
import trimesh
from rtree import index as spatial
from scipy.spatial import KDTree
from scipy.spatial.transform import Rotation
from trimesh.constants import tol
from trimesh.intersections import planes_lines
from trimesh.triangles import points_to_barycentric

from ..scene import rig
from .view import View, bounds, patch, region

DHRP_COUNT = 14
RADIUS = 0.075
_index_lock = Lock()


def ground_point(kind: str, links: dict, height: float = 0.0) -> list[float]:
    """Project the midpoint of both shoes vertically onto the field."""
    # Link poses cover both feet even when the pose label is absent.
    points = []
    for name, offset in rig._anchors(kind)[DHRP_COUNT:]:
        link = links[name]
        rotation = Rotation.from_quat(link[3:], scalar_first=True)
        points.append(rotation.apply(offset) + link[:3])
    x, y, _ = np.mean(points, axis=0)
    return [float(x), float(y), height]


def _face_order(lo: np.ndarray, hi: np.ndarray) -> np.ndarray:
    """Match the first triangle visited by trimesh at a shared edge."""
    # libspatialindex is not thread safe. Only retain the traversal order.
    with (
        _index_lock,
        closing(
            spatial.Index(
                (np.arange(len(lo)), lo, hi),
                properties=spatial.Property(dimension=3),
            )
        ) as tree,
    ):
        order = np.fromiter(tree.intersection(tree.bounds), dtype=np.int32)
    return np.argsort(order).astype(np.int32)


class Model(Protocol):
    robot_type: str
    anchors: list
    meshes: dict[str, trimesh.Trimesh]

    def surface_links(self, index: int) -> tuple[str, ...]: ...


class Surface:
    """Immutable triangle index for a single rigid link, in local metres."""

    def __init__(self, mesh: trimesh.Trimesh) -> None:
        self.xyz = np.asarray(mesh.vertices)
        self.faces = np.asarray(mesh.faces)
        self.normals = np.asarray(mesh.face_normals)
        triangles = self.xyz[self.faces]
        lo, hi = triangles.min(axis=1), triangles.max(axis=1)
        self.rank = _face_order(lo, hi)
        centers = (lo + hi) / 2
        self.radii = np.linalg.norm(hi - lo, axis=1) / 2
        # Separate large faces so they do not inflate every search radius.
        self.groups = []
        bins = np.ceil(np.log2(np.maximum(self.radii, 0.002)))
        for size in np.unique(bins):
            indices = np.flatnonzero(bins == size)
            self.groups.append((KDTree(centers[indices]), indices, 2.0**size))

    def hits(self, origin: np.ndarray, anchor: np.ndarray) -> np.ndarray:
        direction = anchor - origin
        direction /= np.linalg.norm(direction)
        # Cover the 150 mm ray segment with overlapping balls. Every hit
        # lies within 2.5 mm of a sample plus the face's bounding radius.
        samples = anchor + np.linspace(-RADIUS, RADIUS, 31)[:, None] * direction
        candidates = []
        for tree, indices, radius in self.groups:
            nearby = tree.query_ball_point(samples, radius + 0.002501)
            local = np.unique(np.concatenate(nearby).astype(int))
            if len(local):
                delta = tree.data[local] - anchor
                distance = np.linalg.norm(np.cross(delta, direction), axis=1)
                selected = indices[local]
                candidates.append(
                    selected[distance <= self.radii[selected] + 1e-8]
                )
        if not candidates:
            return np.empty((0, 3))
        faces = np.concatenate(candidates)
        if not len(faces):
            return np.empty((0, 3))
        triangles = self.xyz[self.faces[faces]]
        shape = (len(faces), 3)
        locations, valid = planes_lines(
            triangles[:, 0],
            self.normals[faces],
            np.broadcast_to(origin, shape),
            np.broadcast_to(direction, shape),
        )
        weights = points_to_barycentric(triangles[valid], locations)
        inside = ((weights > -tol.zero) & (weights < 1 + tol.zero)).all(axis=1)
        forward = (locations - origin) @ direction > -1e-6
        hit = inside & forward
        order = np.argsort(self.rank[faces[valid][hit]])
        points = locations[hit][order]
        unique = points[trimesh.grouping.unique_rows(points)[0]]
        return unique[np.linalg.norm(unique - anchor, axis=1) <= RADIUS]


class RobotModel:
    """Build once per dressed model. All poses reuse these local indices."""

    def __init__(self, model: Model) -> None:
        self.kind = model.robot_type
        self.anchors = model.anchors
        self.links = [model.surface_links(i) for i in range(len(self.anchors))]
        self.surfaces = {
            name: Surface(model.meshes[name])
            for name in {n for links in self.links for n in links}
        }

    def proxy(
        self, index: int, anchor: np.ndarray, pose: dict, camera: np.ndarray
    ) -> np.ndarray:
        hits = []
        local = []
        for name in self.links[index]:
            transform = pose[name]
            origin, point = trimesh.transform_points(
                [camera, anchor], np.linalg.inv(transform)
            )
            surface = self.surfaces[name]
            locations = surface.hits(origin, point)
            hits.extend(trimesh.transform_points(locations, transform))
            local.append((surface.xyz, point, transform))
        if hits:
            return min(hits, key=lambda p: np.linalg.norm(p - camera))
        # A joint can lie between two meshes. Use the nearest vertex
        # on either adjoining link, still subject to the 75 mm limit.
        nearest = []
        for vertices, point, transform in local:
            vertex = vertices[np.linalg.norm(vertices - point, axis=1).argmin()]
            nearest.append(trimesh.transform_points([vertex], transform)[0])
        proxy = min(nearest, key=lambda p: np.linalg.norm(p - anchor))
        return proxy if np.linalg.norm(proxy - anchor) <= RADIUS else anchor

    def label(self, view: View, name: str, pose: dict) -> dict:
        base = {"id": name, "class_name": "Robot"}
        # Fitted jerseys and driven parts share their wearer's silhouette.
        parts = view.instances.get(name, [])
        count = int(view.counts[parts].sum())
        if count < 4:
            return {**base, "reason": "insufficient_visible_support"}
        camera = view.camera
        points = np.array(
            [trimesh.transform_points([p], pose[n])[0] for n, p in self.anchors]
        )
        pixels, z = camera.project(points)
        inside = [view.inside(p, d) for p, d in zip(pixels, z, strict=True)]
        # Only the original joints determine whether a player is labelled.
        body = inside[:DHRP_COUNT]
        if not any(body):
            return {**base, "reason": "no_in_frame_keypoints"}
        mask = np.isin(view.ids, parts)
        fragment = bounds(mask)
        box = pose_box(pixels[:DHRP_COUNT][body], view.ids.shape)
        valid = (z > camera.near) & (z < camera.far)
        joints = pixels[:DHRP_COUNT][valid[:DHRP_COUNT]]
        entry = {**base, "task": "robot_pose", "class_id": 0}
        # A lone in-frame joint defines a one-pixel pose box. Require
        # enough of the player to identify it even when the joint is hidden.
        tiny_crop = sum(body) == 1 and count < 0.001 * view.ids.size
        if tiny_crop or not substantial(mask[region(fragment)], joints):
            return {
                **entry,
                "reason": "unrecognizable_robot",
                "bbox": fragment,
                "keypoints": [],
            }
        eye = np.asarray(camera.pos)
        proxies = np.array(
            [self.proxy(i, p, pose, eye) for i, p in enumerate(points)]
        )
        uv, depth = camera.project(proxies)
        keypoints = []
        for i, pixel in enumerate(pixels):
            if not inside[i]:
                keypoints.append([0, 0, 0])
                continue
            seen = False
            if i in (10, 13) or i >= DHRP_COUNT:
                links = self.links[i]
                if i < DHRP_COUNT:
                    # Include the shank and its driven parts at the ankle.
                    links = (*links, self.anchors[i - 1][0])
                seen = foot_visible(view, name, links, points[i], pixel, z[i])
            elif view.inside(uv[i], depth[i]):
                roi = patch(uv[i], 2)
                links = [
                    v
                    for v in parts
                    if view.parts[v].owner_link in self.links[i]
                ]
                close = (
                    np.abs(view.depth[roi] - depth[i])
                    < 0.015 + 0.002 * depth[i]
                )
                seen = (close & np.isin(view.ids[roi], links)).any()
                if i == 0:
                    front = pose[self.anchors[0][0]][:3, 0]
                    seen &= np.dot(front, eye - points[i]) > 0
            keypoints.append([*pixel.tolist(), 2 if seen else 1])
        return {
            **entry,
            "type": self.kind,
            "bbox": box,
            "visible_bbox": fragment,
            "visible_pixels": count,
            "world_keypoints": points.tolist(),
            "keypoints": keypoints,
            "surface_proxies": proxies.tolist(),
        }


def foot_visible(
    view: View,
    name: str,
    links: tuple[str, ...],
    point: np.ndarray,
    pixel: np.ndarray,
    z: float,
) -> bool:
    """Require resolved surface on this shoe near the anatomical point."""
    scale = view.camera.intrinsics[0, 0] / z
    shoe = [i for i in view.instances[name] if view.parts[i].link == links[0]]
    if view.counts[shoe].sum() < 4:
        return False

    # A nearer solid covering most of the centre hides the point even if
    # some shoe peeks out around it. Allow the same leg's ankle mechanism.
    centre = patch(pixel, int(0.020 * scale))
    ids = view.ids[centre]
    near = ids[view.depth[centre] < z]
    blocked = 0
    for value, count in zip(*np.unique(near, return_counts=True), strict=True):
        if value in view.solids:
            part = view.parts[value]
            if part.owner != name or part.owner_link not in links:
                blocked += count
    if 2 * blocked > ids.size:
        return False

    support = view.support(shoe, point, pixel, scale, 0.060)
    # At least two samples and 3 cm² of projected shoe surface.
    return bool(support >= max(2, 0.0003 * scale**2))


def include_feet(entry: dict) -> None:
    """Extend the training box only after all recognition checks."""
    x, y, u, v = entry["bbox"]
    for px, py, visibility in entry["keypoints"][DHRP_COUNT:]:
        if visibility:
            x, y = min(x, px), min(y, py)
            u, v = max(u, px), max(v, py)
    entry["bbox"] = [x, y, u, v]


def pose_box(points: np.ndarray, shape: tuple) -> list:
    size = np.array(shape[::-1])
    lo, hi = points.min(axis=0), points.max(axis=0)
    pad = (hi - lo) * 0.15
    lo, hi = np.maximum(lo - pad, 0), np.minimum(hi + pad, size)
    span = np.maximum(hi - lo, 1)
    lo = np.clip((hi + lo) / 2 - span / 2, 0, size - span)
    return [*lo.tolist(), *(lo + span).tolist()]


def substantial(mask: np.ndarray, joints: np.ndarray) -> bool:
    if len(joints) < 2:
        return True
    short, long = sorted(1.3 * np.ptp(joints, axis=0))
    stats = cv2.connectedComponentsWithStats(mask.view(np.uint8))[2]
    spans = np.sort(stats[1:, 2:4], axis=1)
    return bool(
        (spans >= [min(3, short / 5), min(8, long / 10)]).all(axis=1).any()
    )


def dominated(view: View, entry: dict) -> bool:
    """Check a single occluder inside the padded pose (excluding shoes)."""
    ids = view.ids[region(entry["bbox"])]
    if entry["visible_pixels"] >= 0.08 * ids.size:
        return False
    counts = Counter()
    for value, n in zip(*np.unique(ids, return_counts=True), strict=True):
        if value == 0:
            continue
        part = view.parts[value]
        if (
            part.kind in {"robot", "person", "own_body"}
            and part.owner != entry["id"]
        ):
            counts[part.owner] += n
    if max(counts.values(), default=0) <= ids.size / 2:
        return False
    mask = np.isin(ids, view.instances[entry["id"]])
    stats = cv2.connectedComponentsWithStats(mask.view(np.uint8))[2]
    return not (stats[1:, 2:4] >= 0.4 * max(ids.shape)).any()


def coherent(
    view: View, entry: dict, mask: np.ndarray, ids: np.ndarray, extent: list
) -> bool:
    width, height = np.subtract(extent[2:], extent[:2])
    area, length = width * height, max(width, height)
    _, components, stats, _ = cv2.connectedComponentsWithStats(
        mask.view(np.uint8)
    )
    whole = (stats[1:, 4] >= 0.055 * area) & (
        stats[1:, 2:4].max(axis=1) >= 0.4 * length
    )
    if whole.any() and mask.sum() >= 0.11 * area and not dominated(view, entry):
        return True
    # Shorter upper bodies need a resolved head, trunk and shoulder or arm
    # in the same connected component.
    for i, (_, _, _, h, size) in enumerate(stats[1:], 1):
        if h < 0.375 * length or size < 0.08 * area:
            continue
        head = trunk = arm = 0
        for value, n in zip(
            *np.unique(ids[components == i], return_counts=True), strict=True
        ):
            part = (view.parts[value].owner_link or "").lower()
            if "head" in part:
                head += n
            elif "trunk" in part:
                trunk += n
            elif "arm" in part or "shoulder" in part:
                arm += n
        if (
            head >= max(0.02 * area, (view.camera.width / 160) ** 2)
            and trunk >= 0.02 * area
            and arm >= 0.015 * area
        ):
            return True
    return False
