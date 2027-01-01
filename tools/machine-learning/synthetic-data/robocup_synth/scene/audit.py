"""Verify the delivered actors, including copied and redrawn slots."""

from collections import Counter, defaultdict
from collections.abc import Sequence
from dataclasses import replace
from math import isclose

from ..fields import FIELDS, Field
from ..records import SPLITS, Frame, Robot, Scene
from .observer import measurements
from .plays import roles
from .robots import catalog, group, phases
from .schedule import RARE_POSES, pose_weights, rare_minimum, shoe_pairs


def negative(source: Scene, slot: Frame) -> Scene:
    frame = replace(
        source.frame,
        index=slot.index,
        seed=slot.seed,
        mode="no_ball",
        ball_asset=None,
    )
    return replace(source, frame=frame, ball=None)


def _robot(robot: Robot, frame: Frame, radius: float) -> None:
    expected = frame.opponent if robot.team == "b" else "K1"
    if robot.model != expected:
        raise ValueError((frame.name, robot.id, robot.model))
    row = int(robot.pose_id)
    if robot.model != "K1":
        if (
            robot.episode is not None
            or row not in phases(robot.family, frame.split)
            or (robot.role == "substitute" and robot.family == "walking")
        ):
            raise ValueError((frame.name, robot.id, robot.family))
        return
    pose = catalog().poses[row]
    if (
        row < 0
        or pose.episode != robot.episode
        or pose.split != frame.split
        or pose.family != robot.family
        or robot.family not in pose_weights(robot.role)
        or tuple(pose.joints.tolist()) != robot.joints
    ):
        raise ValueError((frame.name, robot.id, robot.pose_id))
    if robot.role == "kicker" and not isclose(
        pose.ball_radius, radius, abs_tol=1e-8
    ):
        raise ValueError((frame.name, pose.ball_radius))


def _observer(robot: Robot, frame: Frame) -> None:
    data = measurements()
    row = int(robot.pose_id.removesuffix("-mirror"))
    if (
        row < 0
        or robot.model != "K1"
        or robot.role != "observer"
        or data["block"][row] != robot.episode
        or SPLITS[data["split"][row]] != frame.split
    ):
        raise ValueError((frame.name, robot.pose_id))


def _scene(scene: Scene, radius: float) -> None:
    frame = scene.frame
    if (
        scene.ball.asset_id if scene.ball else None
    ) != frame.ball_asset or bool(scene.ball) != (
        frame.mode in ("positive", "no_robots")
    ):
        raise ValueError((frame.name, frame.ball_asset))
    if scene.ball and scene.ball.radius != radius:
        raise ValueError((frame.name, scene.ball.radius))
    if scene.observer:
        _observer(scene.observer, frame)
    if frame.target == "small_ball_near_feet":
        foot = scene.foot_view
        if not (
            foot
            and foot.accepted
            and foot.link
            and foot.robot_id == "robot_0"
            and foot.center_m
            and foot.velocity_mps
        ):
            raise ValueError((frame.name, frame.target))
    elif scene.foot_view:
        raise ValueError((frame.name, scene.foot_view))
    if (not scene.shoe_pair or scene.ball) and [
        (r.team, r.role) for r in scene.robots
    ] != list(roles(frame)):
        raise ValueError((frame.name, frame.template))
    for i, robot in enumerate(scene.robots):
        if robot.id != f"robot_{i}":
            raise ValueError((frame.name, robot.id))
        _robot(robot, frame, radius)


def _pair(siblings: list[Scene]) -> None:
    if len(siblings) != 2:
        raise ValueError([s.frame.name for s in siblings])
    source, partner = sorted(siblings, key=lambda s: s.ball is None)
    pair = source.shoe_pair
    if not (
        pair
        and source.ball
        and pair.source_id == source.frame.name
        and pair.source_seed == source.frame.seed
        and any(p.id == pair.person_id for p in source.people)
        and partner == negative(source, partner.frame)
    ):
        raise ValueError((source.frame.name, partner.frame.name))


def audit(
    scenes: Sequence[Scene], measured: dict[str, Field] | None = None
) -> None:
    """Check role, catalog split and per-layout quotas against final records."""
    names = set()
    counts = Counter()
    pairs = Counter()
    siblings = defaultdict(list)
    for scene in scenes:
        frame = scene.frame
        if frame.name in names:
            raise ValueError(frame.name)
        names.add(frame.name)
        field = (measured or {}).get(frame.allocation)
        if (field is not None) != (frame.condition.venue == "capture") or (
            field and frame.split != "train"
        ):
            raise ValueError(frame.name)
        _scene(scene, (field or FIELDS[frame.division]).ball_radius)
        layout = group(frame)
        counts[layout[:3]] += 1
        if scene.shoe_pair:
            siblings[scene.shoe_pair.source_id].append(scene)
            if scene.ball:
                pairs[layout[:3]] += 1
    _quotas(scenes)
    for group_scenes in siblings.values():
        _pair(group_scenes)
    for split, count in counts.items():
        if pairs[split] != shoe_pairs(count):
            raise ValueError((split, pairs[split], shoe_pairs(count)))


def _quotas(scenes: Sequence[Scene]) -> None:
    assigned = Counter()
    eligible = Counter()
    for scene in scenes:
        layout = group(scene.frame)
        for robot in scene.robots:
            weights = pose_weights(robot.role)
            if robot.model == "K1":
                assigned[layout, robot.family] += 1
            for family in RARE_POSES:
                if family in weights:
                    eligible[layout, family] += 1
    for key, count in eligible.items():
        if assigned[key] < rare_minimum(count):
            raise ValueError((key, assigned[key], rare_minimum(count)))
