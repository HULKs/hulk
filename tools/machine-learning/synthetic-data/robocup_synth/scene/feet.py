"""Plan visible ankle contacts and matched shoe negatives in both crops."""

from dataclasses import dataclass, replace
from functools import lru_cache
from math import cos, pi, sin

import cv2
import numpy as np
import trimesh

from ..assets import Asset
from ..captures.survey import Survey
from ..records import (
    VIEWS,
    Ball,
    CameraPose,
    FootView,
    Frame,
    Person,
    Scene,
    ShoePair,
)
from .hall.floor import footprint, rectangle
from .observer import attach, camera, options
from .robots import Body, Geometry, catalog
from .venue import Venue


def clear(origin: np.ndarray, target: np.ndarray, boxes: np.ndarray) -> bool:
    """Intersect the open segment with the three slabs of each box."""
    delta = target - origin
    t = (boxes - origin) / np.where(abs(delta) < 1e-10, 1e-10, delta)
    start = np.maximum(0, t.min(1).max(1))
    stop = np.minimum(1, t.max(1).min(1))
    return not (start < stop).any()


def fits(
    pose: CameraPose,
    point: np.ndarray,
    foot: np.ndarray,
    radius: float,
    *,
    small: bool,
) -> bool:
    """Keep both centres inside the crop by a projected sphere radius."""
    for width, height, _ in VIEWS:
        view = camera(pose, width, height)
        pixels, depths = view.project(np.stack([point, foot]))
        if (depths <= view.near + radius).any():
            return False
        x, y, z = view.optical(point)
        d = z * z - radius * radius
        half = (
            view.intrinsics[0, 0] * radius * np.sqrt(np.square([x, y]) + d) / d
        )
        if small and width == VIEWS[0][0] and not 6 <= 2 * half[0] <= 14:
            return False
        if (pixels < half).any() or (pixels > [width, height] - half).any():
            return False
    return True


def _velocity(
    body: Body, geometry: Geometry, name: str, point: np.ndarray
) -> np.ndarray:
    """Velocity at the foot centre from trunk and intervening joint rates."""
    rig = geometry.rig
    row = catalog().poses[int(body.robot.pose_id)]
    root = body.links[rig.root_link]
    turn = root[:3, :3] @ row.root[:3, :3].T
    velocity = turn @ row.velocity[:3] + np.cross(
        root[:3, :3] @ row.velocity[3:], point - root[:3, 3]
    )
    indices = {child: i for i, child in enumerate(rig.parents)}
    while name != rig.root_link:
        i = indices[name]
        link = body.links[name]
        axis = link[:3, :3] @ rig.axes[i]
        velocity += np.cross(axis * row.rates[i], point - link[:3, 3])
        name = rig.parents[name]
    return velocity


def _overlap(
    pose: CameraPose, point: np.ndarray, radius: float, vertices: np.ndarray
) -> float:
    """Estimate the front foot silhouette on a 40-pixel ball disk."""
    view = camera(pose, *VIEWS[0][:2])
    x, y, z = view.optical(point)
    optical = view.optical(vertices)
    front = optical[(optical[:, 2] > 0) & (optical[:, 2] < z - 0.4 * radius)]
    if len(front) < 3:
        return 0.0
    local = (front[:, :2] * (z / front[:, 2:]) - [x, y]) / radius
    hull = cv2.convexHull(np.rint(local * 20 + 20).astype(np.int32))
    mask = np.zeros((41, 41), np.uint8)
    cv2.fillConvexPoly(mask, hull, 1)
    rows, cols = np.ogrid[-20:21, -20:21]
    return float(mask[rows**2 + cols**2 <= 400].mean())


@dataclass
class Contact:
    point: np.ndarray
    radius: float
    ankle: np.ndarray
    view: FootView
    foot: np.ndarray
    obstacles: np.ndarray
    legs: np.ndarray
    partial: np.ndarray | None

    def promising(self, pose: CameraPose, *, allow_clear: bool) -> bool:
        if allow_clear:
            return fits(pose, self.point, self.ankle, self.radius, small=True)
        return self.visible(pose)

    def visible(self, pose: CameraPose) -> bool:
        origin = np.asarray(pose.position)
        if not (
            fits(pose, self.point, self.ankle, self.radius, small=True)
            and clear(origin, self.point, self.obstacles)
            and clear(origin, self.ankle, self.legs)
        ):
            return False
        if self.partial is not None:
            overlap = _overlap(pose, self.point, self.radius, self.partial)
            return 0.12 <= overlap <= 0.34
        return clear(origin, self.point, self.foot)


def _strips(mesh: trimesh.Trimesh, world: np.ndarray) -> np.ndarray:
    """Tighten tilted leg bounds without dropping triangles at strip edges."""
    triangles = world[mesh.faces]
    axis = np.ptp(world, axis=0).argmax()
    order = np.argsort(triangles[:, :, axis].mean(1))
    return np.array(
        [
            [s.min((0, 1)), s.max((0, 1))]
            for s in np.array_split(triangles[order], min(8, len(order)))
        ]
    )


def contact(
    venue: Venue,
    bodies: list[Body],
    ball: Ball,
    geometry: Geometry,
    *,
    partial: bool,
) -> Contact | None:
    kicker = bodies[0]
    point = np.array(ball.position)
    links = kicker.links
    ankles = [name for name in links if name.lower().endswith("ankle_cross")]
    key = min(ankles, key=lambda n: np.linalg.norm(links[n][:3, 3] - point))
    ankle = links[key][:3, 3]
    if np.linalg.norm(point - ankle) > 0.35:
        return None
    side = key.lower().split("_")[0]
    name = side + "_foot_link"
    matrix = links[name]
    mesh = geometry.rig.meshes[name]
    vertices = mesh.vertices @ matrix[:3, :3].T + matrix[:3, 3]
    center = matrix[:3, :3] @ mesh.bounds.mean(0) + matrix[:3, 3]
    velocity = _velocity(kicker, geometry, name, center)
    target = FootView(
        kicker.robot.id,
        accepted=True,
        link=key,
        center_m=tuple(center.tolist()),
        velocity_mps=tuple(velocity.tolist()),
    )
    fixed = venue.blockers()
    other = [fixed, *(body.boxes for body in bodies[1:])]
    # The ankle itself lies inside its own shank, joint housing and drives.
    blockers = other.copy()
    for link, box in zip(geometry.names, kicker.boxes, strict=True):
        if link == name:
            continue
        boxes = box[None]
        if link.endswith(("_Shank", "_foot_link")):
            transform = links[link]
            part = geometry.rig.meshes[link]
            boxes = _strips(
                part, part.vertices @ transform[:3, :3].T + transform[:3, 3]
            )
        other.append(boxes)
        owner = geometry.rig.owners[link].lower()
        if not (
            owner.startswith(side)
            and owner.endswith(("shank", "ankle_cross", "foot_link"))
        ):
            blockers.append(boxes)
    return Contact(
        point,
        ball.radius,
        ankle,
        target,
        _strips(mesh, vertices),
        np.concatenate(other),
        np.concatenate(blockers),
        vertices if partial else None,
    )


def _measured_eye(
    venue: Venue, geometry: Geometry, observer: Body | None, pose: CameraPose
) -> CameraPose | None:
    capture = venue.capture
    if not capture:
        return pose
    x, y, z = pose.position
    xy = np.array([x, y])
    lift = (
        observer.ground(geometry.rig, capture.survey)
        if observer
        else venue.height_at(xy)
    )
    position = (x, y, z + lift)
    if capture.survey.supports(np.asarray(position)) and venue.floor.free(
        rectangle(-0.03, -0.03, 0.03, 0.03) + xy
    ):
        return replace(pose, position=position)
    return None


def observe(
    frame: Frame,
    seed: int,
    venue: Venue,
    bodies: list[Body],
    ball: Ball | None,
    team: str,
    shirt: str,
    geometry: Geometry,
) -> tuple[CameraPose, Body | None, FootView | None] | None:
    target = None
    if frame.target == "small_ball_near_feet" and ball:
        overlap = (
            frame.split == "train"
            and np.random.default_rng([seed, 714]).random() < 0.5
        )
        target = contact(venue, bodies, ball, geometry, partial=overlap)
        if target is None:
            return None
    partial = (
        np.array(target.view.center_m)
        if target and target.partial is not None
        else None
    )
    fallback = None
    for pose, enabled in options(
        frame, seed, venue, bodies, ball, partial=partial
    ):
        # Once we have a clear fallback, solve only better bearings.
        if target and not target.promising(pose, allow_clear=fallback is None):
            continue
        observer = None
        if enabled:
            pose, observer = attach(pose, frame.split, team, shirt, geometry)
        pose = _measured_eye(venue, geometry, observer, pose)
        if pose is None or (
            observer and not observer.clear(venue, bodies, ball)
        ):
            continue
        if target is None or target.visible(pose):
            return pose, observer, target.view if target else None
        if (
            fallback is None
            and partial is not None
            and replace(target, partial=None).visible(pose)
        ):
            fallback = pose, observer, target.view
    return fallback


@lru_cache(maxsize=64)
def _soles(path: str) -> np.ndarray:
    mesh = trimesh.load_mesh(path, skip_materials=True)
    return np.asarray(mesh.vertices[mesh.vertices[:, 2] < 0.12])


def sole_height(
    survey: Survey, asset: Asset, xy: np.ndarray, yaw: float
) -> float:
    points = _soles(str(asset.path))
    c, s = cos(yaw), sin(yaw)
    soles = points[:, :2] @ [[c, s], [-s, c]] + xy
    return float(np.max(survey.height_at(soles) - points[:, 2]))


def _people(
    people: tuple[Person, ...], clothes: dict[str, Asset]
) -> np.ndarray:
    boxes = []
    for person in people:
        bounds = clothes[person.asset_id].bounds
        polygon = footprint(bounds, person.position, person.yaw)
        boxes.append(
            [
                [*polygon.min(0), person.position[2] + bounds[0][2]],
                [*polygon.max(0), person.position[2] + bounds[1][2]],
            ]
        )
    return np.array(boxes).reshape(-1, 2, 3)


def shoes(
    scene: Scene,
    venue: Venue,
    bodies: list[Body],
    clothes: dict[str, Asset],
) -> Scene | None:
    """Place one standing visitor and a stationary ball beside a real sole."""
    ball = scene.ball
    if ball is None:
        raise ValueError(scene.frame.name)
    rng = np.random.default_rng([scene.camera.sensor_seed, 715])
    others = tuple(p for p in scene.people if p.id != "human_field_0")
    occupied = (
        {clothes[p.asset_id].measurements["person"] for p in others}
        if venue.capture
        else set()
    )
    choices = [
        a
        for a in clothes.values()
        if a.measurements["pose"] == "stand"
        and a.measurements["detail"] == "near"
        and a.measurements["footwear"] != "sock"
        and not a.measurements["stoppage_only"]
        and "crossing" in a.measurements["roles"]
        and (not occupied or a.measurements["person"] not in occupied)
    ]
    if not choices:
        return None
    asset = choices[int(rng.integers(len(choices)))]
    points = _soles(str(asset.path))
    goals = venue.blockers()
    boxes = np.concatenate(
        [goals, _people(others, clothes), *(b.boxes for b in bodies)]
    )
    view = camera(scene.camera, *VIEWS[0][:2])
    origin = view.pos
    # The observer head contains the lens and is excluded from both renders.
    blockers = boxes[
        ~((boxes[:, 0] <= origin) & (boxes[:, 1] >= origin)).all(1)
    ]
    limit = np.array([venue.field.length, venue.field.width]) / 2 - 0.15
    radius = ball.radius
    for _ in range(32):
        pixel = rng.uniform([0.1, 0.54], [0.9, 0.91]) * [
            view.width,
            view.height,
        ]
        ray = view.rays(pixel) @ view.world_to_camera[:3, :3]
        if ray[2] >= -0.02:
            continue
        pos = origin - ray * origin[2] / ray[2]
        forward = origin[:2] - pos[:2]
        distance = np.linalg.norm(forward)
        if not 1 <= distance <= 2.6:
            continue
        forward /= distance
        yaw = float(rng.uniform(-pi, pi))
        turn = np.array([[cos(yaw), sin(yaw)], [-sin(yaw), cos(yaw)]])
        soles = points[:, :2] @ turn + pos[:2]
        # A supporting line leaves both shoes on one side of the ball.
        direction = forward[::-1] * [-1, 1] * rng.choice(
            [-1, 1]
        ) + forward * rng.uniform(0.1, 0.65)
        direction /= np.linalg.norm(direction)
        i = int(np.argmax(soles @ direction))
        if venue.capture:
            pos[2] = sole_height(venue.capture.survey, asset, pos[:2], yaw)
        foot = np.array(
            [*soles[i], points[i, 2] + (pos[2] if venue.capture else 0)]
        )
        xy = soles[i] + direction * (radius + rng.uniform(0.015, 0.065))
        point = np.array([*xy, radius + venue.height_at(xy)])
        polygon = footprint(asset.bounds, pos, yaw)
        low = np.minimum(polygon.min(0), xy - radius)
        high = np.maximum(polygon.max(0), xy + radius)
        overlap = np.minimum(high, boxes[:, 1, :2]) - np.maximum(
            low, boxes[:, 0, :2]
        )
        if (
            (low < -limit).any()
            or (high > limit).any()
            or (overlap > -0.08).all(1).any()
            or not venue.floor.free(rectangle(*low, *high))
            or not fits(scene.camera, point, foot, radius, small=False)
            or not clear(origin, point, blockers)
            or not clear(origin, foot, blockers)
        ):
            continue
        person = Person(
            "human_field_0", asset.id, "crossing", tuple(pos.tolist()), yaw
        )
        pair = ShoePair(
            scene.frame.name,
            scene.frame.seed,
            person.id,
            asset.measurements["footwear"],
            tuple(foot.tolist()),
        )
        return replace(
            scene,
            people=(*others, person),
            shoe_pair=pair,
            ball=replace(
                ball, position=tuple(point.tolist()), velocity=(0.0, 0.0, 0.0)
            ),
        )
    return None
