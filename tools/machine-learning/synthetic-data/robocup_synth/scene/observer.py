"""K1 left eye and body. CameraPose stores the raw optical frame."""

import json
from collections.abc import Iterator
from dataclasses import dataclass, replace
from functools import cache
from math import asin, atan2, cos, pi, radians, sin

import numpy as np
import trimesh
from scipy.sparse import csr_matrix
from scipy.spatial.transform import Rotation

from .. import gltf
from ..camera import Camera
from ..fields import Field
from ..poses import DATA
from ..records import SPLITS, Ball, CameraPose, Frame, Robot
from .field import markings
from .plays import inward, unit
from .robots import Body, Geometry
from .schedule import RARE_POSES
from .venue import Venue


@cache
def _calibration(width: int, height: int) -> tuple[np.ndarray, np.ndarray]:
    modes = json.loads((DATA / "x5.json").read_bytes())["modes"]
    for mode in modes.values():
        if (width, height) == (mode["width"], mode["height"]):
            matrix = np.array(mode["left_p"]).reshape(3, 4)[:, :3]
            # OpenCV numbers pixel centres from zero, labels use image edges.
            matrix[:2, 2] += 0.5
            matrix.flags.writeable = False
            return matrix, np.array(mode["left_r"]).reshape(3, 3)
    raise ValueError((width, height))


def camera(pose: CameraPose, width: int, height: int) -> Camera:
    """Rectify the left lens without moving its optical centre."""
    intrinsics, rectification = _calibration(width, height)
    raw = Rotation.from_quat(pose.rotation, scalar_first=True).as_matrix()
    transform = np.eye(4)
    transform[:3, :3] = rectification @ raw.T
    transform[:3, 3] = -transform[:3, :3] @ pose.position
    return Camera(width, height, 0.03, 100, transform, intrinsics)


@cache
def _samples() -> np.ndarray:
    with np.load(DATA / "camera.npz") as data:
        return data["poses"].astype(float)


def motion(index: int) -> tuple[float, float]:
    """Pitch and yaw rates in rad/s. Background cameras have no head."""
    if index == -1:
        return 0.0, 0.0
    pitch, yaw = _samples()[index, 3:5]
    return float(pitch), float(yaw)


def shell(mesh: trimesh.Trimesh) -> gltf.Primitive:
    """Keep the back of the head for shadows, clear of the lens at X=60 mm."""
    hull = trimesh.convex.convex_hull(
        mesh.vertices[mesh.vertices[:, 0] < 0.045]
    )
    return gltf.Primitive(
        hull,
        {
            "name": "observer head shell",
            "doubleSided": True,
            "pbrMetallicRoughness": {
                "baseColorFactor": [25 / 255, 26 / 255, 30 / 255, 1],
                "metallicFactor": 0,
                "roughnessFactor": 0.7,
            },
        },
    )


def drape(part: gltf.Primitive, cut: int) -> gltf.Primitive:
    """Loosen the chest between the straps, preserving the printed UV seams."""
    mesh = part.mesh
    slack = (0.008, 0.016, 0.026)[cut]
    vertices = np.asarray(mesh.vertices).copy()
    x, y, z = vertices.T
    across = np.clip(1 - (y / 0.1) ** 4, 0, 1)
    fall = np.exp(-(((z - 0.14) / 0.09) ** 2)) * across
    # Superpose broad and narrow folds. Shift their peaks for each cut.
    phase = 210 * slack
    ripple = (
        0.22 * np.sin(37 * y + 11 * z + phase)
        + 0.16 * np.sin(83 * y - 24 * z + 2.3 * phase)
        + 0.09 * np.sin(171 * y + 47 * z + 4.1 * phase)
    )
    x += (
        slack
        * fall
        * (
            np.clip(x / 0.05, 0, 1) * (1.25 + ripple)
            - 0.3 * np.clip(-x / 0.05, 0, 1)
        )
    )
    packed, faces = trimesh.remesh.subdivide(
        np.column_stack(
            (
                vertices,
                part.coordinates(),
                *([part.tangent] if part.tangent is not None else []),
            )
        ),
        mesh.faces,
    )
    # Smooth the shared positions, keeping separate texture coordinates.
    points = packed[:, :3]
    _, index = np.unique(points.round(6), axis=0, return_inverse=True)
    index = index.ravel()
    positions = np.empty((index.max() + 1, 3))
    positions[index] = points
    a, b = index[faces].ravel(), index[np.roll(faces, -1, axis=1)].ravel()
    adjacent = csr_matrix((np.ones(len(a)), (a, b)))
    adjacent = adjacent + adjacent.T
    degree = np.asarray(adjacent.sum(axis=1))
    # Taubin smoothing keeps the loose surface from shrinking into the torso.
    for _ in range(8):
        for step in (0.5, -0.52):
            positions += step * (adjacent @ positions / degree - positions)
    mesh = trimesh.Trimesh(positions[index], faces, process=False)
    tangent = None
    if part.tangent is not None:
        tangent = packed[:, 5:]
        tangent[:, :3] /= np.maximum(
            np.linalg.norm(tangent[:, :3], axis=1, keepdims=True), 1e-8
        )
        tangent[:, 3] = np.where(tangent[:, 3] < 0, -1.0, 1.0)
    return gltf.Primitive(mesh, part.material, packed[:, 3:5], tangent)


# Head X forward, Y left, Z up. Optical X right, Y down, Z forward.
OPTICAL = np.array([[0, 0, 1], [-1, 0, 0], [0, -1, 0]])
CANT = radians(0.2125811028)
MOUNT = np.eye(4)
MOUNT[:3, :3] = Rotation.from_euler("y", CANT).as_matrix() @ OPTICAL
# The left lens is 35 mm from the stereo midpoint.
MOUNT[:3, 3] = [0.05987, 0.035, 0.09277]


@cache
def measurements() -> dict[str, np.ndarray]:
    with np.load(DATA / "observer.npz") as data:
        return {key: data[key] for key in data.files}


def _recorded(
    split: str, seed: int, pitch: float, height: float
) -> tuple[int, bool, np.ndarray, np.ndarray]:
    """Match knee bend to eye height within one split of the recordings."""
    data = measurements()
    rng = np.random.default_rng([seed, 7111])
    walking = bool(rng.random() < 0.5)
    mirror = bool(rng.random() < 0.5)
    rows = np.flatnonzero(
        (data["split"] == SPLITS.index(split)) & (data["walking"] == walking)
    )
    roll, tilt, root = data["torso"][rows].T
    # Neck pivot relative to the trunk in metres.
    neck = root - 0.0056 * np.sin(tilt) + 0.2479 * np.cos(tilt) * np.cos(roll)
    eye = neck + cos(pitch) * MOUNT[2, 3] - sin(pitch) * MOUNT[0, 3]
    error = abs(eye - height)
    count = min(len(rows), max(20, int((error < 0.005).sum())))
    row = int(rows[np.argsort(error)[rng.integers(count)]])
    joints = data["joints"][row].astype(float)
    roll, tilt = data["torso"][row, :2].astype(float)
    if mirror:
        roll = -roll
        # Swap arms (4 joints) and legs (6), reverse yaw and roll.
        joints = np.concatenate(
            (joints[4:8], joints[:4], joints[14:], joints[8:14])
        )
        joints[[1, 3, 5, 7, 9, 10, 13, 15, 16, 19]] *= -1
    torso = Rotation.from_euler("xy", [roll, tilt]).as_matrix()
    return row, mirror, joints, torso


def _head(
    torso: np.ndarray, yaw: float, pitch: float, limits: np.ndarray
) -> tuple[float, float]:
    """Nearest feasible sightline in yaw followed by pitch.

    For fixed yaw the best pitch follows from projecting into the head's
    sagittal plane, including when yaw has already reached its stop.
    """
    target = np.array(
        [cos(pitch) * cos(yaw), cos(pitch) * sin(yaw), -sin(pitch)]
    )
    x, y, z = torso.T @ target
    pan = float(np.clip(atan2(y, x), *limits[0]))
    tilt = atan2(-z, cos(pan) * x + sin(pan) * y) - CANT
    return pan, float(np.clip(tilt, *limits[1]))


def _ground(robot: Robot, geometry: Geometry) -> tuple[Robot, float]:
    """Share sagittal flexion across both legs without tipping the feet."""
    rig = geometry.rig
    initial = np.asarray(robot.joints)
    change = np.zeros_like(initial)
    change[[10, 13, 14, 16, 19, 20]] = [-1, 2, -1, -1, 2, -1]

    def test(bend: float) -> tuple[Robot, float]:
        joints = np.clip(initial + bend * change, *rig.limits.T)
        sample = replace(robot, joints=tuple(joints.tolist()))
        links = rig.links(sample)
        low = min(
            float(
                (rig.meshes[n].vertices @ links[n][2, :3]).min()
                + links[n][2, 3]
            )
            for n in ("left_foot_link", "right_foot_link")
        )
        return sample, low

    best, height = test(0)
    if abs(height) > 0.008:
        lo, hi = -0.6, 0.8
        for _ in range(10):
            mid = (lo + hi) / 2
            candidate, z = test(mid)
            if abs(z) < abs(height):
                best, height = candidate, z
            if z < 0:
                lo = mid
            else:
                hi = mid
    # At full extension a residual height error must move eye and body together.
    x, y, z = best.position
    return replace(best, position=(x, y, z - height)), height


def attach(
    pose: CameraPose,
    split: str,
    team: str,
    jersey: str,
    geometry: Geometry,
) -> tuple[CameraPose, Body]:
    """Resolve the trunk from the lens mount so roll and azimuth stay exact."""
    height, pitch, _, _, _, yaw, _ = _samples()[pose.motion_index]
    row, mirror, joints, torso = _recorded(
        split, pose.sensor_seed, pitch, height
    )
    rig = geometry.rig
    pan, tilt = _head(torso, yaw, pitch, rig.limits)
    data = measurements()
    robot = Robot(
        "observer",
        "K1",
        team,
        "observer",
        "walking" if data["walking"][row] else "standing",
        f"{row}{'-mirror' if mirror else ''}",
        int(data["block"][row]),
        (0.0, 0.0, 0.0),
        (1.0, 0.0, 0.0, 0.0),
        (pan, tilt, *joints.tolist()),
        jersey,
    )
    world = np.eye(4)
    world[:3, :3] = Rotation.from_quat(
        pose.rotation, scalar_first=True
    ).as_matrix()
    world[:3, 3] = pose.position
    root = world @ np.linalg.inv(rig.links(robot)["Head_2"] @ MOUNT)
    rotation = Rotation.from_matrix(root[:3, :3])
    robot = replace(
        robot,
        position=tuple(root[:3, 3].tolist()),
        rotation=tuple(rotation.as_quat(scalar_first=True).tolist()),
    )
    grounded, correction = _ground(robot, geometry)
    x, y, z = pose.position
    return replace(pose, position=(x, y, z - correction)), geometry.body(
        grounded
    )


# Off-axis angles (degrees) of tracked balls in rectified images, 5% quantiles.
YAW = (
    0,
    1.2,
    2.7,
    4.3,
    6.3,
    7.9,
    8.6,
    10.6,
    12.8,
    15.5,
    19,
    21.3,
    24.7,
    25.6,
    28.6,
    31.4,
    34.7,
    38.3,
    42.1,
    47.5,
    54.1,
)
PITCH = (
    -44.9,
    -35.1,
    -23.9,
    -12.4,
    -6.5,
    -2.9,
    0.5,
    2,
    3.4,
    5.4,
    7.6,
    10,
    11.7,
    14,
    15.8,
    16.8,
    19.6,
    22.8,
    27.6,
    34.8,
    45.6,
)


@dataclass(frozen=True)
class Sight:
    seed: int
    index: int
    height: float
    pitch: float
    roll: float
    body: bool

    def pose(self, xy: np.ndarray, yaw: float) -> CameraPose:
        # The recorded roll is the tilt of optical X, not Euler twist.
        twist = asin(float(np.clip(sin(self.roll) / cos(self.pitch), -1, 1)))
        axes = Rotation.from_euler("ZYX", [yaw, self.pitch, twist]).as_matrix()
        rotation = Rotation.from_matrix(axes @ OPTICAL)
        return CameraPose(
            (*xy.tolist(), self.height),
            tuple(rotation.as_quat(scalar_first=True).tolist()),
            self.seed,
            self.index,
        )


def sample(seed: int, target_pitch: float | None) -> Sight:
    rng = np.random.default_rng([seed, 205])
    table = _samples()
    if target_pitch is None:
        index = int(rng.integers(len(table)))
    else:
        choices = rng.integers(len(table), size=24)
        index = int(choices[np.argmin(abs(table[choices, 1] - target_pitch))])
    if rng.random() < 0.02:
        # Rare falls have no upright body measurement.
        return Sight(
            seed,
            index,
            float(rng.uniform(0.25, 0.8)),
            radians(rng.uniform(-20, 80)),
            radians(rng.choice([-1, 1]) * rng.uniform(10, 60)),
            body=False,
        )
    height, pitch, roll = table[index, :3].tolist()
    return Sight(seed, index, height, pitch, roll, body=True)


def _background(frame: Frame, f: Field, seed: int) -> CameraPose:
    rng = np.random.default_rng([seed, 7105])
    x, y = rng.uniform(-1, 1, 2).tolist()
    z = float(0.45 + 0.5 * rng.beta(8, 2))
    targets = [
        # Captures survey the pitch but have no ceiling proxy for labels.
        (0, 0, 0 if frame.condition.venue == "capture" else 4),
        (f.length, 0, 0.5),
        (-f.length, 0, 0.5),
        (0, f.width, 0.4),
        (0, -f.width, 0.4),
        (1, 0, 0),
    ]
    index = frame.index % len(targets)
    forward = np.subtract(targets[index], (x, y, z))
    forward /= np.linalg.norm(forward)
    right = np.cross(forward, [0, 0, 1] if index else [0, 1, 0])
    right /= np.linalg.norm(right)
    axes = np.column_stack((right, np.cross(forward, right), forward))
    q = Rotation.from_matrix(axes).as_quat(scalar_first=True)
    return CameraPose((x, y, z), tuple(q.tolist()), seed, -1)


def _focus(
    frame: Frame, seed: int, venue: Venue, bodies: list[Body], ball: Ball | None
) -> tuple[np.ndarray, bool]:
    if ball and (
        frame.close_play
        or frame.target
        or np.random.default_rng([seed, 207]).random() < 0.75
    ):
        return np.array(ball.position), True
    if frame.index % 2 and bodies:
        return np.array([*bodies[0].robot.position[:2], 0.0]), False
    if venue.capture:
        anchors = tuple(venue.capture.survey.anchors.values())
        return anchors[frame.index % len(anchors)][1].copy(), False
    landmarks, _ = markings(venue.field)
    return np.array(
        landmarks[frame.index % len(landmarks)]["position"], dtype=float
    ), False


def _initial(
    frame: Frame,
    seed: int,
    field: Field,
    focus: np.ndarray,
    *,
    tracking: bool,
    approach: np.ndarray | None,
) -> tuple[np.ndarray, float, Sight]:
    rng = np.random.default_rng([seed, 201])
    distance = rng.uniform(1, 5)
    angle = rng.uniform(-pi, pi)
    if tracking:
        draw = np.random.default_rng([seed, 206])
        distance = np.clip(draw.lognormal(np.log(1.6), 0.55), 0.4, 8)
    intent = np.random.default_rng([seed, 7104])
    edge = False
    if intent.random() < 0.25:
        edge = intent.random() < 0.35
        if not edge:
            distance = intent.uniform(5, max(6, field.length * 0.8))
    limit = np.array([field.length, field.width]) / 2 + 0.4
    xy = approach
    if xy is None:
        xy = np.clip(focus[:2] + distance * unit(angle), -limit, limit)
    target = focus[:2].copy()
    if edge and not (frame.target or frame.close_play):
        target += unit(angle - pi / 2) * distance * 1.1
    dx, dy = target - xy
    yaw = atan2(dy, dx)
    pitch = None
    if tracking:
        draw = np.random.default_rng([seed, 210])
        levels = np.arange(21)
        yaw -= radians(
            draw.choice([-1, 1]) * np.interp(draw.uniform(0, 20), levels, YAW)
        )
        down = radians(np.interp(draw.uniform(0, 20), levels, PITCH))
        if (
            frame.close_play
            and np.random.default_rng([seed, 211]).random() < 0.42
        ):
            down = radians(39)
        pitch = (
            atan2(0.85 - focus[2], max(0.05, np.linalg.norm(focus[:2] - xy)))
            - down
        )
    return xy, yaw, sample(seed, pitch)


def _approaches(
    frame: Frame,
    seed: int,
    focus: np.ndarray,
    field: Field,
    roots: np.ndarray,
) -> Iterator[np.ndarray]:
    limit = np.array([field.length, field.width]) / 2 + 0.4
    rng = np.random.default_rng([seed, 209])
    if frame.close_play:
        angles = rng.uniform(-pi, pi, 64)
        distances = rng.uniform(0.18, 0.78, 64)
    elif frame.target == "small_ball_near_feet":
        angles = rng.uniform(-pi, pi, 64)
        # Scale the range with diameter, even during airborne kicks.
        distances = rng.uniform(36, 46, 64) * field.ball_radius
    else:
        dx, dy = inward(frame, focus)
        angles = atan2(dy, dx) + rng.uniform(-pi / 3, pi / 3, 64)
        distances = rng.uniform(2.2, 3.7, 64)
    positions = focus[:2] + distances[:, None] * np.column_stack(
        (np.cos(angles), np.sin(angles))
    )
    for xy in positions:
        if np.all(abs(xy) <= limit) and not _blocked(xy, roots):
            yield xy


def _blocked(xy: np.ndarray, roots: np.ndarray) -> bool:
    return bool((np.linalg.norm(roots - xy, axis=1) <= 0.65).any())


def options(
    frame: Frame,
    seed: int,
    venue: Venue,
    bodies: list[Body],
    ball: Ball | None,
    *,
    partial: np.ndarray | None = None,
) -> Iterator[tuple[CameraPose, bool]]:
    """Move a blocked eye without resampling the measurement or the play."""
    field = venue.field
    if frame.mode == "background":
        yield _background(frame, field, seed), False
        return
    roots = np.array([b.robot.position[:2] for b in bodies]).reshape(-1, 2)
    focus, tracking = _focus(frame, seed, venue, bodies, ball)
    approaches = _approaches(frame, seed, focus, field, roots)
    approach = None
    if frame.close_play or frame.target:
        approach = next(approaches, None)
        if approach is None:
            return
    first, heading, sight = _initial(
        frame, seed, field, focus, tracking=tracking, approach=approach
    )
    rare = [b for b in bodies if b.robot.family in RARE_POSES]
    if (
        rare
        and not frame.target
        and np.random.default_rng([seed, 208]).random() < 0.1
    ):
        target = rare[seed % len(rare)]
        dx, dy = (target.low[:2] + target.high[:2]) / 2 - first
        heading = atan2(dy, dx)
    limit = np.array([field.length, field.width]) / 2
    for xy, yaw in _bearings(
        frame, seed, field, first, heading, approaches, focus, partial, roots
    ):
        if not _blocked(xy, roots) and (abs(xy) <= limit + 0.4).all():
            yield sight.pose(xy, yaw), sight.body


def _bearings(
    frame: Frame,
    seed: int,
    field: Field,
    first: np.ndarray,
    heading: float,
    approaches: Iterator[np.ndarray],
    focus: np.ndarray,
    partial: np.ndarray | None,
    roots: np.ndarray,
) -> Iterator[tuple[np.ndarray, float]]:
    """Bias partial views towards the foot, but keep trying both flanks."""
    limit = np.array([field.length, field.width]) / 2
    rng = np.random.default_rng([seed, 202])
    if not frame.target and not frame.close_play:
        # Clear roots first, then move locally for body collisions.
        for _ in range(32):
            if not _blocked(first, roots):
                break
            first = rng.uniform(-limit, limit)
        rng = np.random.default_rng([seed, 7113])
    yield first, heading
    for attempt in range(1, 32):
        yaw = heading
        if frame.target == "small_ball_near_feet":
            angle = rng.uniform(-pi, pi)
            if partial is not None and attempt % 3:
                dx, dy = partial[:2] - focus[:2]
                angle = atan2(dy, dx) + rng.uniform(-1.1, 1.1)
            xy = focus[:2] + field.ball_radius * rng.uniform(35, 55) * unit(
                angle
            )
            dx, dy = focus[:2] + rng.uniform(-0.45, 0.45, 2) - xy
            yaw = atan2(dy, dx)
        elif frame.close_play or frame.target:
            candidate = next(approaches, None)
            if candidate is None:
                return
            xy = candidate
            dx, dy = focus[:2] - xy
            yaw = atan2(dy, dx)
        elif attempt < 16:
            xy = np.clip(first + rng.uniform(-1.5, 1.5, 2), -limit, limit)
        else:
            xy = rng.uniform(-limit, limit)
        yield xy, yaw
