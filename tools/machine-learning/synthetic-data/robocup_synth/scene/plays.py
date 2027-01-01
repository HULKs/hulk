"""Tactical anchors in metres. Only the kicker can move the ball vertically."""

from collections.abc import Iterator
from dataclasses import dataclass
from math import atan2, cos, pi, sin

import numpy as np
from scipy.spatial.transform import Rotation

from ..fields import Field
from ..records import Ball, Frame
from .venue import Venue


def roles(frame: Frame) -> Iterator[tuple[str, str]]:
    """Fill the first two positions, then balance teams and add keepers."""
    if frame.mode in ("background", "no_robots"):
        return
    kick = frame.template in ("pass", "shot", "restart")
    yield "a", "kicker" if kick else "carrier"
    second = "a" if frame.template == "pass" else "b"
    yield (
        second,
        {
            "pass": "receiver",
            "shot": "goalkeeper",
            "contest": "challenger",
        }.get(frame.template, "defender"),
    )
    a, b = 1 + (second == "a"), int(second == "b")
    keepers = {"b"} if frame.template == "shot" else set()
    for _ in range(2, frame.team_size * 2):
        team = "a" if a < b else "b"
        a += team == "a"
        b += team == "b"
        if team in keepers:
            yield team, "support" if team == "a" else "defender"
        else:
            keepers.add(team)
            yield team, "goalkeeper"
    if frame.condition.venue != "capture" and np.random.default_rng(
        [frame.seed, 710]
    ).integers(2):
        yield "b", "substitute"


def unit(angle: float) -> np.ndarray:
    return np.array([cos(angle), sin(angle)])


def inward(frame: Frame, xy: np.ndarray) -> np.ndarray:
    if frame.target == "goal_mouth":
        return np.array([-np.sign(xy[0]), 0])
    return np.array([0, -np.sign(xy[1])])


@dataclass(frozen=True)
class Play:
    frame: Frame
    field: Field
    anchor: np.ndarray
    target: np.ndarray
    ball: Ball | None
    loose: bool

    @property
    def heading(self) -> float:
        dx, dy = self.target - self.anchor
        return atan2(dy, dx)

    def position(
        self, team: str, role: str, rng: np.random.Generator
    ) -> np.ndarray:
        f, frame, xy = self.field, self.frame, self.anchor
        sign = frame.direction
        if role == "goalkeeper":
            distance = 0.45 if frame.template == "shot" and team == "b" else 0.5
            return np.array(
                [
                    (sign if team == "b" else -sign)
                    * (f.length / 2 - distance),
                    np.clip(
                        xy[1] * 0.25, -f.goal_width * 0.3, f.goal_width * 0.3
                    ),
                ]
            )
        if role == "receiver":
            return self.target.copy()
        if role == "challenger":
            return (
                xy
                + unit(self.heading) * 0.7
                + unit(self.heading + pi / 2) * 0.25
            )
        if role == "carrier":
            if frame.target:
                normal = inward(frame, xy)
                tangent = np.array([-normal[1], normal[0]])
                return xy + 1.15 * normal + rng.choice([-0.68, 0.68]) * tangent
            if self.loose:
                return xy + rng.uniform(1, 4) * unit(rng.uniform(-pi, pi))
            return xy - unit(self.heading) * 0.65
        if role == "defender":
            return xy + np.array(
                [
                    sign * rng.uniform(0.9, f.length * 0.3),
                    rng.uniform(-0.35, 0.35) * f.width,
                ]
            )
        if role == "substitute":
            return np.array(
                [
                    rng.uniform(-0.45, 0.45) * f.length,
                    rng.choice([-1, 1]) * (f.width / 2 + rng.uniform(0.6, 1)),
                ]
            )
        return rng.uniform(-1, 1, 2) * [f.length * 0.42, f.width * 0.4]


def _ball(frame: Frame, seed: int, xy: np.ndarray, venue: Venue) -> Ball | None:
    if frame.ball_asset is None:
        return None
    f = venue.field
    position = xy.copy()
    velocity = np.zeros(2)
    goal = np.random.default_rng([seed, 312])
    if frame.target == "goal_mouth" and goal.random() < 0.15:
        # Keep the tactical anchor in front of goal when the ball rolls in.
        if venue.goal:
            room = venue.goal.measurements["ball"]
            depth, half = room["x"], room["y"]
        else:
            # Leave one diameter of the frame for bowed side and rear rails.
            inset = f.ball_radius + f.post_diameter
            depth, half = f.goal_depth - inset, f.goal_width / 2 - inset
        x = (
            depth
            if goal.random() < 0.5
            else goal.uniform(min(0.2, depth), depth)
        )
        position[0] = np.sign(xy[0]) * ((f.length - f.line_width) / 2 + x)
        position[1] = goal.uniform(-1, 1) * half
    elif frame.template in ("open_play", "contest"):
        rng = np.random.default_rng([seed, 108])
        if rng.random() < 0.3:
            velocity = rng.uniform(0.2, 1.5) * unit(rng.uniform(-pi, pi))
    turn = Rotation.random(random_state=np.random.default_rng([seed, 104]))
    return Ball(
        frame.ball_asset,
        (*position.tolist(), f.ball_radius + venue.height_at(position)),
        tuple(turn.as_quat(scalar_first=True).tolist()),
        f.ball_radius,
        (*velocity.tolist(), 0.0),
    )


def play(frame: Frame, venue: Venue, seed: int) -> Play:
    f = venue.field
    rng = np.random.default_rng([seed, 102])
    direction = frame.direction
    xy = rng.uniform(-1, 1, 2) * [0.30 * f.length, 0.32 * f.width]
    if frame.target == "goal_mouth":
        xy[0] = -direction * (f.length / 2 - rng.uniform(0.25, 0.78))
        xy[1] = rng.choice([-1, 1]) * f.goal_width * rng.uniform(0.28, 0.48)
    elif frame.target == "sideline":
        xy[1] = rng.choice([-1, 1]) * (f.width / 2 - rng.uniform(0.04, 0.52))
    if frame.template == "shot":
        xy[0] = direction * rng.uniform(0.1, 0.32) * f.length
        target = np.array(
            [direction * f.length / 2, rng.uniform(-0.3, 0.3) * f.goal_width]
        )
    else:
        limit = np.array([f.length, f.width]) / 2 - 0.7
        move = [direction * f.length * 0.25, rng.uniform(-0.18, 0.18) * f.width]
        target = np.clip(xy + move, -limit, limit)
    loose = (
        frame.template == "open_play"
        and np.random.default_rng([seed, 111]).random() < 0.5
    )
    return Play(frame, f, xy, target, _ball(frame, seed, xy, venue), loose)
