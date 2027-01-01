"""Resolve a team's roles and kits, then place articulated players."""

from collections import defaultdict
from collections.abc import Sequence
from dataclasses import dataclass, replace
from functools import cache, cached_property
from itertools import combinations
from math import atan2, cos, pi, sin, tau
from typing import TYPE_CHECKING

import numpy as np
from scipy.spatial.transform import Rotation

from ..captures.survey import Survey
from ..clothing.equipment import COLORS, DESIGNS
from ..fields import FIELDS
from ..poses import Pose, read_catalog
from ..poses.visual import hull, support_normal, transform
from ..recipe import allocation_seed
from ..records import SPLITS, Ball, Frame, Robot, Split
from .hall.floor import rectangle
from .plays import Play, roles
from .schedule import pose_weights, rare_minimum
from .venue import Venue

if TYPE_CHECKING:
    from .rig import Rig


@dataclass(frozen=True)
class Player:
    team: str
    role: str
    model: str
    family: str


def _roster(frame: Frame) -> list[Player]:
    result = []
    for i, (team, role) in enumerate(roles(frame)):
        kind = frame.opponent if team == "b" else "K1"
        weights = pose_weights(role)
        if kind != "K1" and role != "substitute":
            weights = {"standing": 35, "walking": 62, "lying": 3}
        rng = np.random.default_rng(
            [frame.seed, i, 711 if kind == "K1" else 712]
        )
        family = rng.choice(
            list(weights),
            p=np.array(list(weights.values())) / sum(weights.values()),
        )
        result.append(Player(team, role, kind, str(family)))
    return result


def group(frame: Frame) -> tuple:
    return frame.allocation, frame.division, frame.split, frame.condition.layout


def assign(
    frames: Sequence[Frame], paired: set[str]
) -> dict[str, list[Player]]:
    """Spread each layout's reserves across scenes before using second slots."""
    teams = {f.name: _roster(f) for f in frames}
    groups = defaultdict(list)
    for frame in frames:
        groups[group(frame)].append(frame)
    for batch in groups.values():
        rng = np.random.default_rng([batch[0].seed, 712])
        slots = []
        for f in batch:
            players = teams[f.name]
            for rank, i in enumerate(rng.permutation(len(players))):
                slots.append((rank, f.name, int(i)))
        used = set()
        # Eligible sets are nested: outfield, then keepers, then substitutes.
        # Taking the most constrained first gives a feasible matching.
        for family in ("random", "falling", "getting_up", "lying"):
            # A shared order gives substitutes skipped by every other family
            # first refusal on lying. Keep scene rank, break ties afresh.
            rng.shuffle(slots)
            slots.sort(key=lambda slot: slot[0])
            eligible = [
                (name, i)
                for _, name, i in slots
                if family in pose_weights(teams[name][i].role)
            ]
            remaining = rare_minimum(
                sum(1 + (name in paired) for name, _ in eligible)
            )
            for name, i in eligible:
                if not remaining:
                    break
                player = teams[name][i]
                if player.model == "K1" and (name, i) not in used:
                    teams[name][i] = replace(player, family=family)
                    used.add((name, i))
                    remaining = max(0, remaining - 1 - (name in paired))
            if remaining:
                raise ValueError((family, remaining))
    return teams


@cache
def _kits(seed: int, field: int) -> list[tuple]:
    groups = [
        colors
        for colors in combinations(COLORS, 4)
        if all(
            np.linalg.norm(np.subtract(COLORS[a], COLORS[b])) >= 110
            for a, b in combinations(colors, 2)
        )
    ]
    kits = []
    unseen = set(COLORS)
    for i in range(8):
        rng = np.random.default_rng([seed, field, 401, i])
        colors = groups[int(rng.integers(len(groups)))]
        if unseen:
            colors = max(
                groups, key=lambda group: len(unseen.intersection(group))
            )
        unseen.difference_update(colors)
        order = rng.permutation(colors)
        kits.append(
            tuple(
                (
                    order[j * 2 : j * 2 + 2],
                    DESIGNS[(i * 2 + j) % len(DESIGNS)],
                    rng.permutation(np.arange(1, 23)).tolist(),
                )
                for j in range(2)
            )
        )
    return kits


def jerseys(
    frame: Frame, players: Sequence[Player]
) -> tuple[list[str], str, str]:
    field = list(FIELDS).index(frame.division)
    seed = allocation_seed(frame)
    # Each venue layout hosts several matches with different team kits.
    palette = _kits(seed, field)
    kits = palette[frame.index % len(palette)]
    worn = {"a": 0, "b": 0}
    result = []
    for player in players:
        colors, design, numbers = kits[int(player.team == "b")]
        keeper = player.role == "goalkeeper"
        if not keeper:
            worn[player.team] += 1
        number = numbers[0 if keeper else worn[player.team]]
        result.append(f"{colors[int(keeper)]}/{design}/{number}")
    rng = np.random.default_rng([frame.seed, 7112])
    index = int(rng.integers(2))
    colors, design, numbers = kits[index]
    color = colors[int(rng.random() < 1 / 6)]
    return (
        result,
        "ab"[index],
        f"{color}/{design}/{numbers[-1]}/{rng.integers(3)}",
    )


catalog = cache(read_catalog)


@cache
def pool(split: str, family: str, radius: float, speed: str) -> list[int]:
    """A kick is inseparable from the ball simulated at its own radius."""
    chosen = []
    for i, pose in enumerate(catalog().poses):
        if pose.split != split or pose.family != family:
            continue
        if abs(pose.ball_radius - radius) > 1e-8:
            continue
        if speed and pose.ankle_distance > 0.35:
            continue
        if speed == "foot" and pose.foot_speed < 1.5:
            continue
        if speed == "ball" and (
            pose.ball_velocity is None or np.linalg.norm(pose.ball_velocity) < 1
        ):
            continue
        chosen.append(i)
    if not chosen:
        raise ValueError((split, family, radius, speed))
    return chosen


def kick_speed(frame: Frame, seed: int) -> str:
    if frame.target != "small_ball_near_feet":
        return ""
    # Held-out splits have too few high-speed strikes for oversampling.
    if frame.split == "train":
        draw = np.random.default_rng([seed, 713]).random()
        if draw < 0.45:
            return "foot"
        if draw < 0.8:
            return "ball"
    return "close"


def _kick(pose: Pose, turn: np.ndarray, ball: Ball) -> tuple[np.ndarray, Ball]:
    if pose.ball_position is None or pose.ball_velocity is None:
        raise ValueError(pose.phase)
    xy = np.array(ball.position[:2]) - (turn @ pose.ball_position)[:2]
    velocity = turn @ pose.ball_velocity
    moving = np.linalg.norm(velocity) >= 0.05
    height = float(pose.ball_position[2]) if moving else ball.radius
    return xy, replace(
        ball,
        position=(
            *ball.position[:2],
            max(height, ball.radius) + (ball.position[2] - ball.radius),
        ),
        velocity=tuple(velocity.tolist()) if moving else (0.0, 0.0, 0.0),
    )


def _opponent(
    rig: "Rig", player: Player, phase: int
) -> tuple[np.ndarray, np.ndarray]:
    """Guard, scan and swing in the T1 and T2 joint frames."""
    t1 = player.model == "T1"
    walking = player.family == "walking"
    phase, split = divmod(phase, len(SPLITS))
    # Standing and lying share a stance. Use the same offset across families
    # so different sample counts cannot repeat joints across splits.
    offset = split / (len(SPLITS) * max(PHASES.values()))
    angle = tau * (phase / PHASES[player.family] + offset)
    bend = 0.13 + 0.05 * (1 - cos(angle))
    joints = {
        ("aahead_pitch_joint" if t1 else "head_pitch_joint"): 0.15
        + 0.12 * sin(2 * angle),
        ("aahead_yaw_joint" if t1 else "aa_head_yaw_joint"): 0.36 * sin(angle),
        "waist_yaw_joint": 0.085 * sin(angle),
    }
    for side, sign in (("left", -1), ("right", 1)):
        swing = 0.17 * sin(angle) * sign if walking else 0
        lift = 0.19 * max(0.0, sign * cos(angle)) if walking else 0.0
        joints.update(
            {
                f"{side}_shoulder_roll_joint": sign
                * (1.29 + 0.065 * cos(angle + sign)),
                f"{side}_shoulder_pitch_joint": 0.06 - 1.35 * swing,
                f"{side}_elbow_pitch_joint": -0.14
                - 0.08 * cos(2 * angle + sign),
                f"{side}_elbow_yaw_joint": sign * (-0.32 if t1 else 0.28),
                f"{side}_hip_pitch_joint": -bend + swing - lift / 2,
                f"{side}_knee_pitch_joint": 2 * bend + lift,
                f"{side}_ankle_pitch_joint": -bend - swing - lift / 2,
            }
        )
    base = np.eye(4)
    if player.family == "lying":
        base[:3, :3] = Rotation.from_euler(
            "xy", [(phase % 2) * pi / 2, pi / 2 if phase < 2 else -pi / 2]
        ).as_matrix()
    return base, np.array([joints.get(n, 0.0) for n in rig.names])


PHASES = {"standing": 8, "walking": 24, "lying": 4}


def phases(family: str, split: Split) -> range:
    """Interleave three disjoint samples of the same full motion cycle."""
    step = len(SPLITS)
    return range(SPLITS.index(split), step * PHASES.get(family, 0), step)


@dataclass
class Body:
    robot: Robot
    links: dict[str, np.ndarray]
    boxes: np.ndarray
    low: np.ndarray
    high: np.ndarray

    def ground(self, rig: "Rig", survey: Survey) -> float:
        """Translate the whole pose until its lowest support touches relief."""
        # A link whose lower bound clears the highest turf cannot contribute.
        top = survey.heights.max()
        lift = -np.inf
        names = list(rig.meshes)
        for i in np.argsort(self.boxes[:, 0, 2]):
            if self.boxes[i, 0, 2] + lift >= top:
                break
            name = names[i]
            if (
                self.robot.model != "K1"
                and self.robot.family == "lying"
                and name.startswith("loom_")
            ):
                continue
            matrix = self.links[name]
            points = (
                rig.meshes[name].vertices @ matrix[:3, :3].T + matrix[:3, 3]
            )
            low = points[points[:, 2] + lift < top]
            if len(low):
                lift = max(
                    lift,
                    float(np.max(survey.height_at(low[:, :2]) - low[:, 2])),
                )
        x, y, z = self.robot.position
        self.robot = replace(self.robot, position=(x, y, z + lift))
        for link in self.links.values():
            link[2, 3] += lift
        self.boxes[:, :, 2] += lift
        self.low[2] += lift
        self.high[2] += lift
        return lift

    def touches(self, other: "Body") -> bool:
        if np.any(self.high <= other.low) or np.any(self.low >= other.high):
            return False
        overlap = np.minimum(
            self.boxes[:, None, 1], other.boxes[:, 1]
        ) - np.maximum(self.boxes[:, None, 0], other.boxes[:, 0])
        return bool((overlap > 0).all(axis=2).any())

    def clear(
        self, venue: Venue, others: Sequence["Body"], ball: Ball | None
    ) -> bool:
        if ball and self.robot.role != "kicker":
            closest = np.clip(ball.position, self.boxes[:, 0], self.boxes[:, 1])
            if np.any(
                np.linalg.norm(closest - ball.position, axis=1) < ball.radius
            ):
                return False
        if any(self.touches(other) for other in others):
            return False
        return venue.floor.free(rectangle(*self.low[:2], *self.high[:2]))


class Geometry:
    """Transform local link boxes in one pass, without loading RGB textures."""

    def __init__(self, rig: "Rig") -> None:
        self.rig = rig
        self.names = list(rig.meshes)
        bounds = np.array([rig.meshes[n].bounds for n in self.names])
        self.centres = bounds.mean(1)
        self.radii = (bounds[:, 1] - bounds[:, 0]) / 2

    @cached_property
    def supports(self) -> dict[str, np.ndarray]:
        return {
            name: hull(np.asarray(mesh.vertices))
            for name, mesh in self.rig.meshes.items()
            if not name.startswith("loom_")
        }

    def _rest(
        self, robot: Robot, links: dict[str, np.ndarray], survey: Survey | None
    ) -> Robot:
        # Use the full support plane so unequal feet can tilt the body
        # across its width as well as along its length.
        points = np.vstack(
            [transform(links[n], v) for n, v in self.supports.items()]
        )
        points -= robot.position
        rotation = links[self.rig.root_link][:3, :3]
        # Tilting moves the contacts across the survey. Resample their
        # heights before the final exact clearance check in Body.ground.
        for _ in range(3 if survey is not None else 1):
            section = points.copy()
            if survey is not None:
                xy = points[:, :2] + robot.position[:2]
                section[:, 2] -= survey.height_at(xy)
            normal = support_normal(section)
            tilt = Rotation.align_vectors([0, 0, 1], normal)[0]
            rotation = tilt.as_matrix() @ rotation
            points = tilt.apply(points)
        turn = Rotation.from_matrix(rotation)
        return replace(
            robot, rotation=tuple(turn.as_quat(scalar_first=True).tolist())
        )

    def body(self, robot: Robot, venue: Venue | None = None) -> Body:
        links = self.rig.transforms(robot)
        if robot.model != "K1" and robot.family == "lying":
            survey = venue.capture.survey if venue and venue.capture else None
            robot = self._rest(robot, links, survey)
            links = self.rig.transforms(robot)
        frames = np.array([links[n] for n in self.names])
        # Ground the rigid links. Turf hides any cloth below a fallen torso.
        if robot.model != "K1":
            # Even yaw affects the last bits of height after FK. Caching by
            # pose alone makes the result depend on worker scheduling.
            low = min(
                (mesh.vertices @ links[n][2, :3]).min() + links[n][2, 3]
                for n, mesh in self.rig.meshes.items()
                if robot.family != "lying" or not n.startswith("loom_")
            )
            clearance = 0.001 if robot.family == "lying" else 0.002
            z = float(clearance - low)
            robot = replace(robot, position=(*robot.position[:2], z))
            frames[:, 2, 3] += z
            for link in links.values():
                link[2, 3] += z
        axes = frames[:, :3, :3]
        centres = frames[:, :3, 3] + np.einsum("ijk,ik->ij", axes, self.centres)
        radii = np.einsum("ijk,ik->ij", abs(axes), self.radii)
        low, high = centres - radii, centres + radii
        body = Body(
            robot, links, np.stack((low, high), axis=1), low.min(0), high.max(0)
        )
        if venue and venue.capture:
            body.ground(self.rig, venue.capture.survey)
        return body


def _contact(body: Body, rig: "Rig", ball: Ball, venue: Venue) -> Ball:
    """Resolve simulator contact against the visible foot, preserving speed."""
    phase = catalog().poses[int(body.robot.pose_id)].phase
    if phase not in ("strike", "windup"):
        return ball
    center = np.array(ball.position)
    offsets = []
    for name in ("left_foot_link", "right_foot_link"):
        frame = body.links[name]
        mesh = rig.meshes[name]
        point = (center - frame[:3, 3]) @ frame[:3, :3]
        # The largest gap at a simulated strike is under 10 mm.
        gap = np.linalg.norm(point - np.clip(point, *mesh.bounds))
        if gap <= ball.radius + 0.01:
            nearest, _, _ = mesh.nearest.on_surface([point])
            offsets.append(frame[:3, :3] @ (point - nearest[0]))
    if not offsets:
        return ball
    normal = min(offsets, key=np.linalg.norm)
    distance = np.linalg.norm(normal)
    if phase == "windup" and distance >= ball.radius:
        return ball
    # Leave half a millimetre for curvature and the floor constraint.
    center += normal * ((ball.radius + 0.0005) / distance - 1)
    center[2] = max(ball.radius + venue.height_at(center[:2]), center[2])
    return replace(ball, position=tuple(center.tolist()))


def _candidate(
    geometry: Geometry,
    player: Player,
    index: int,
    jersey: str,
    xy: np.ndarray,
    yaw: float,
    ball: Ball | None,
    row: int,
) -> tuple[Robot, Ball | None]:
    turn = Rotation.from_euler("z", yaw).as_matrix()
    episode = None
    if player.model == "K1":
        pose = catalog().poses[row]
        base, joints, episode = pose.root, pose.joints, pose.episode
        if player.role == "kicker":
            if ball is None:
                raise ValueError(player.role)
            xy, ball = _kick(pose, turn, ball)
    else:
        base, joints = _opponent(geometry.rig, player, row)
    rotation = Rotation.from_matrix(turn @ base[:3, :3])
    return Robot(
        f"robot_{index}",
        player.model,
        player.team,
        player.role,
        player.family,
        str(row),
        episode,
        (*xy.tolist(), float(base[2, 3])),
        tuple(rotation.as_quat(scalar_first=True).tolist()),
        tuple(joints.tolist()),
        jersey,
    ), ball


def _position(
    play: Play,
    player: Player,
    rng: np.random.Generator,
    first: np.ndarray,
    attempt: int,
) -> np.ndarray:
    role = player.role
    if not attempt or role == "kicker":
        return first
    if role == "substitute" or (role == "carrier" and play.loose):
        return play.position(player.team, role, rng)
    f = play.field
    if attempt < 16 and role not in ("support", "defender"):
        return first + rng.uniform(-0.5, 0.5, 2)
    xy = rng.uniform(-1, 1, 2) * [0.42 * f.length, 0.4 * f.width]
    if role == "defender":
        sign = play.frame.direction
        low = max(-0.35 * f.length, sign * play.anchor[0] - 0.5)
        xy[0] = sign * rng.uniform(low, 0.42 * f.length)
    return xy


def _clear(play: Play, robot: Robot, accepted: list[Body]) -> bool:
    xy = np.array(robot.position[:2])
    if robot.role == "substitute":
        gap = 1.1
    else:
        f = play.field
        if (abs(xy) > np.array([f.length, f.width]) / 2 - 0.32).any():
            return False
        spread = robot.role in ("support", "defender")
        gap = 0.85 if spread else 0.72
        clearance = 0.6 if spread else 0.42
        if play.frame.template == "restart" and robot.team == "b":
            clearance = 1.0
        if (
            robot.role != "kicker"
            and np.linalg.norm(xy - play.anchor) < clearance
        ):
            return False
    return all(
        np.linalg.norm(xy - b.robot.position[:2]) >= gap for b in accepted
    )


def players(
    play: Play,
    venue: Venue,
    seed: int,
    roster: list[Player],
    models: dict[str, Geometry],
) -> tuple[list[Body], Ball | None, str, str] | None:
    """Fix the kick first. Failed candidates never move accepted actors."""
    shirts, team, shirt = jerseys(play.frame, roster)
    accepted = []
    ball = play.ball
    limit = np.array([play.field.length, play.field.width]) / 2
    for i, player in enumerate(roster):
        rng = np.random.default_rng([seed, i, 712])
        geometry = models[player.model]
        kick = player.role == "kicker"
        if player.model == "K1":
            rows = pool(
                play.frame.split,
                player.family,
                play.field.ball_radius if kick else 0.0,
                kick_speed(play.frame, seed) if kick else "",
            )
        else:
            rows = phases(player.family, play.frame.split)
        first = (
            play.anchor
            if kick
            else play.position(player.team, player.role, rng)
        )
        for attempt in range(32):
            xy = _position(play, player, rng, first, attempt)
            look = np.zeros(2) if player.role == "substitute" else play.anchor
            dx, dy = look - xy
            yaw = play.heading if kick else atan2(dy, dx)
            if kick and attempt:
                yaw += rng.uniform(-pi, pi)
            row = rows[int(rng.integers(len(rows)))]
            robot, proposed = _candidate(
                geometry, player, i, shirts[i], xy, yaw, ball, row
            )
            if not _clear(play, robot, accepted):
                continue
            body = geometry.body(robot, venue)
            if player.role != "substitute" and (
                (body.low[:2] < -limit).any() or (body.high[:2] > limit).any()
            ):
                continue
            if body.clear(venue, accepted, proposed):
                accepted.append(body)
                ball = proposed
                if kick and ball:
                    ball = _contact(body, geometry.rig, ball, venue)
                break
        else:
            return None
    if ball and venue.capture and not venue.ball_clear(ball):
        return None
    return accepted, ball, team, shirt
