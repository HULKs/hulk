"""Fit people to the venue once, then select groups and on-field visitors."""

from collections import defaultdict
from collections.abc import Callable, Iterator, Sequence
from copy import deepcopy
from dataclasses import dataclass
from functools import lru_cache
from math import atan2, copysign, cos, hypot, pi, radians, sin

import numpy as np
from numpy.random import Generator

from ..assets import Asset, Lookup
from ..camera import Camera
from ..captures.survey import Survey
from ..clothing.cast import CAST, SEAT
from ..clothing.wardrobe import wardrobe
from ..fields import FIELDS
from ..recipe import COMPANION_RATE, ON_FIELD_PEOPLE_RATE, Captured
from ..records import SPLITS, VIEWS, Ball, CameraPose, Frame, Person, Robot
from .feet import sole_height
from .hall.floor import GROUND, Floor, footprint, rectangle
from .hall.furniture import Side
from .hall.structure import OUT
from .schedule import CROWD_DENSITY
from .venue import Venue

# Probability of each event size and the share of groups attending it.
OCCUPANCY = {
    "convention-hall": ((0.46, 0.27, 0.16, 0.11), (0.0, 0.06, 0.22, 0.7)),
    "stadium": ((0.60, 0.25, 0.10, 0.05), (0.0, 0.04, 0.18, 0.5)),
    "sideline": ((0.14, 0.26, 0.26, 0.34), (0.0, 0.24, 0.52, 1.0)),
}
# Raised hands, phones and kneeling poses stand out in repeated groups.
WEIGHTS = {
    "film": 0.52,
    "clap": 0.25,
    "phone": 0.28,
    "folded": 0.33,
    "kneel": 0.21,
    "reach": 0.14,
    "crouch": 0.24,
}


def _toward(source: np.ndarray, target: np.ndarray) -> float:
    x, y = target[:2] - source[:2]
    return atan2(y, x) - pi / 2


def _turn(angle: float) -> float:
    return (angle + pi) % (2 * pi) - pi


@dataclass(frozen=True)
class Look:
    """One outfit and pose, including room for every head turn."""

    assets: list[Asset]
    bounds: np.ndarray

    @property
    def info(self) -> dict:
        return self.assets[0].measurements

    def gaze(self, direction: float, rng: Generator | None = None) -> Asset:
        if rng is not None:
            # At assigned places, sample the available head turns by attention.
            angles = np.array([a.measurements["gaze"] for a in self.assets])
            error = (angles - direction) / radians(35)
            weights = np.maximum(np.exp(-0.5 * error**2), 1e-10)
            return self.assets[
                rng.choice(len(weights), p=weights / weights.sum())
            ]
        return min(
            self.assets, key=lambda a: abs(a.measurements["gaze"] - direction)
        )


class Cast:
    def __init__(self, names: tuple[str, ...], lookup: Lookup) -> None:
        self.near: dict[str, list[Asset]] = defaultdict(list)
        grouped = defaultdict(list)
        for key in sorted(names):
            asset = lookup(key)
            m = asset.measurements
            if m["detail"] == "near":
                self.near[m["identity"]].append(asset)
            elif not m["stoppage_only"]:
                grouped[m["identity"], m["recipe"]].append(asset)
        self.far = []
        for assets in grouped.values():
            boxes = np.array([a.bounds for a in assets])
            bounds = np.stack((boxes[:, 0].min(0), boxes[:, 1].max(0)))
            self.far.append(Look(assets, bounds))

    def pool(
        self,
        role: str,
        posture: tuple[str, ...],
        limit: int | None,
        rng: Generator,
    ) -> list[Look]:
        looks = [
            look
            for look in self.far
            if role in look.info["roles"]
            and look.info["pose"] in posture
            and (
                look.info["pose"] != "sit"
                or abs(look.info["supports"]["seat_height"] - SEAT) <= 0.005
            )
            and not look.info["recipe"].startswith(("walk", "kick", "point"))
        ]
        if limit is None:
            return [looks[i] for i in rng.permutation(len(looks))]
        weights = [WEIGHTS.get(look.info["recipe"], 1) for look in looks]
        order = np.argsort(rng.exponential(1 / np.array(weights)))
        unique: dict[str, Look] = {}
        for i in order:
            look = looks[i]
            unique.setdefault(look.info["identity"], look)
        return list(unique.values())[:limit]


_cast = lru_cache(maxsize=2)(Cast)


@dataclass(frozen=True)
class Place:
    role: str
    side: int
    position: np.ndarray
    yaw: float
    looks: list[Look]
    group: int = -1
    bench: bool = False


def _offsets(slot: dict) -> Iterator[np.ndarray]:
    p = np.array(slot["position"])
    yield p
    if slot["posture"] == "stand":
        yaw = slot["yaw"]
        for d in (0.1, 0.2, 0.3, 0.4):
            for x in (0, 0.3, -0.3, 0.6, -0.6):
                yield p + np.array(
                    [
                        x * cos(yaw) + d * sin(yaw),
                        x * sin(yaw) - d * cos(yaw),
                        0,
                    ]
                )


def _chairs(
    slots: list, cast: Cast, floor: Floor, rng: Generator
) -> Iterator[Place]:
    used = set()
    for slot in slots:
        role, yaw = slot["role"], slot["yaw"]
        looks = cast.pool(role, (slot["posture"],), None, rng)
        looks.sort(key=lambda look: look.info["person"] in used)
        ignore = (slot.get("seat_id"), slot.get("table_id"))
        best = None
        for pos in _offsets(slot):
            choices: dict[str, Look] = {}
            for look in looks:
                person = look.info["person"]
                if person not in choices and floor.free(
                    footprint(look.bounds, pos, yaw), 0.015, ignore=ignore
                ):
                    choices[person] = look
                    if len(choices) == 3:
                        break
            if choices and (best is None or len(choices) > len(best.looks)):
                best = Place(
                    role, slot["side"], pos, yaw, list(choices.values())
                )
            if len(choices) == 3:
                break
        if best is not None:
            used.update(look.info["person"] for look in best.looks)
            floor.take(_envelope(best.looks, best.position, yaw))
            yield best


def _envelope(looks: list[Look], pos: np.ndarray, yaw: float) -> np.ndarray:
    boxes = np.array([look.bounds for look in looks])
    return footprint([boxes[:, 0].min(0), boxes[:, 1].max(0)], pos, yaw)


def _group(
    side: Side,
    lo: float,
    hi: float,
    rng: Generator,
    *,
    sideline: bool,
    low: bool,
) -> Iterator[tuple[np.ndarray, float]]:
    """Friends walk in together. Some turn toward each other to talk."""
    size = rng.choice([1, 2, 3, 4, 5], p=[0.30, 0.32, 0.20, 0.11, 0.07])
    depth = 0.3 + abs(rng.normal(0, 0.22))
    if rng.random() < (0.8 if sideline else 0.35):
        depth = rng.uniform(0.3, 3.4 if sideline else 1.3)
    start = rng.uniform(lo, hi)
    spots = [
        np.array(
            [*side.at(x, depth + 0.45 * low + rng.normal(0, 0.23)), GROUND]
        )
        for x in start + np.cumsum(rng.uniform(0.56, 1.10, size))
        if x < hi
    ]
    if not spots:
        return
    middle = np.mean(spots, 0)
    talk = len(spots) > 1 and rng.random() < 0.41
    for pos in spots:
        glance = rng.normal(0, 0.22)
        yaw = (
            side.yaw
            + 0.5 * _turn(_toward(pos, np.zeros(2)) - side.yaw)
            + glance
        )
        if talk:
            yaw += 0.82 * _turn(_toward(pos, middle) - yaw)
        elif abs(glance) > 0.4:
            yaw += copysign(1.75, yaw - side.yaw)
        yield pos, float(yaw)


def _fit(
    looks: list[Look],
    floor: Floor,
    pos: np.ndarray,
    yaw: float,
    rng: Generator,
    *,
    bench: bool = False,
) -> list[Look]:
    """Try three widely spaced outfits. Stop early at blocked locations."""
    if not looks:
        return []
    start = int(rng.integers(len(looks)))
    step = max(1, len(looks) // 3)
    choices = []
    for i in range(min(len(looks), 3 if bench else 6)):
        look = looks[(start + i * step + i // 3) % len(looks)]
        if floor.free(
            footprint(look.bounds, pos, yaw), seat=pos if bench else None
        ):
            choices.append(look)
            if len(choices) == 3:
                break
        elif i == 1 and not choices and not bench:
            break
    if choices:
        floor.take(_envelope(choices, pos, yaw))
    return choices


def _bands(
    division: str, spaces: list
) -> Iterator[tuple[Side, float, float, bool]]:
    extent = FIELDS[division].extent
    for name, (_, v) in OUT.items():
        half, depth = extent if v else extent[::-1]
        yield Side(name, half, depth + 0.7), -half - 1, half + 1, True
    for space in spaces:
        if space["kind"] == "standing":
            name = space["side"]
            depth = min(np.array(space["polygon"]) @ OUT[name])
            lo, hi = space["along"]
            yield Side(name, (hi - lo) / 2, depth), lo, hi, False


def _stands(
    spaces: list, looks: list[Look], floor: Floor, rng: Generator, group: int
) -> Iterator[Place]:
    for stand in spaces:
        if stand["kind"] != "stand":
            continue
        facing = stand["facing"]
        center = np.mean(stand["seats"], axis=0)
        taken = []
        for seat in rng.permutation(stand["seats"]):
            if any(np.linalg.norm(seat[:2] - p[:2]) < 0.85 for p in taken):
                continue
            pos = seat - [0, 0, SEAT]
            turn = float(rng.normal(0, 0.06))
            yaw = facing + turn
            x = (seat - center) @ [cos(facing), sin(facing), 0]
            fits = []
            for look in looks:
                box = footprint(look.bounds, [x, 0], turn)
                # Inside the rails and behind the next plank (75 cm pitch).
                if abs(box[:, 0]).max() >= 1.95:
                    continue
                if seat[2] > SEAT and box[:, 1].max() >= 0.60:
                    continue
                fits.append(look)
            choices = _fit(fits, floor, pos, yaw, rng, bench=True)
            if choices:
                i = list(OUT).index(stand["side"])
                yield Place(
                    "crowd",
                    i,
                    pos,
                    yaw,
                    choices,
                    group + len(taken) // 3,
                    bench=True,
                )
                taken.append(pos)
        group += len(taken) // 3 + 1


@lru_cache(maxsize=96)
def _places(get: Callable, cast: Cast) -> list[Place]:
    """Cache by perimeter and cast, independently of camera and condition."""
    division = get("field")
    rng = np.random.default_rng(
        [
            get("seed"),
            401,
            list(FIELDS).index(division),
            get("variant"),
            SPLITS.index(get("split")),
        ]
    )
    floor = deepcopy(get("floor"))
    x, y = FIELDS[division].extent
    floor.take(rectangle(-x, -y, x, y))
    places = list(_chairs(get("seats"), cast, floor, rng))
    spaces = get("hall")["free_space"]
    posture = ("stand", "low") if rng.random() < 0.6 else ("stand",)
    helpers = cast.pool("handler", posture, 26, rng)
    upright = [look for look in helpers if look.info["pose"] == "stand"]
    fans = cast.pool("spectator", ("stand",), 48, rng)
    seated = cast.pool("ground", ("low", "sit"), 12, rng)
    group = 0
    for side, lo, hi, sideline in _bands(division, spaces):
        i = list(OUT).index(side.name)
        role = "sideline" if sideline else "crowd"
        for _ in range(int((hi - lo) * (2.8 if sideline else 5))):
            group += 1
            low = not sideline and rng.random() < 0.12
            pool = seated if low else fans
            if sideline:
                pool = upright if upright and rng.random() < 0.75 else helpers
            for pos, yaw in _group(
                side, lo, hi, rng, sideline=sideline, low=low
            ):
                if choices := _fit(pool, floor, pos, yaw, rng):
                    places.append(Place(role, i, pos, yaw, choices, group))
    benches = cast.pool("spectator", ("sit",), 16, rng)
    places.extend(_stands(spaces, benches, floor, rng, group + 1))
    return places


def _in_view(camera: Camera, pos: np.ndarray) -> bool:
    """Keep partially visible spectators, including their outstretched arms."""
    body = pos + np.array([[0, 0, z] for z in (0.0, 0.9, 1.8)])
    x, _, z = camera.optical(body).T
    focal, _, cx = camera.intrinsics[0]
    wide = max(cx, camera.width - cx) / focal
    return bool(((z > 0.2) & (abs(x) < z * wide + 0.6)).any())


def _different(place: Place, used: list, choice: float) -> Look | None:
    """Prefer a different pose and leave three metres between doubles."""

    def distance(look: Look) -> tuple[float, float]:
        same, pose = 30.0, 3.0
        for other, pos in used:
            if (
                other["identity"] == look.info["identity"]
                or other["recipe"] == look.info["recipe"]
            ):
                d = hypot(*(place.position[:2] - pos[:2]))
                if other["identity"] == look.info["identity"]:
                    same = min(same, d)
                if other["recipe"] == look.info["recipe"]:
                    pose = min(pose, d)
        return same + pose, same

    i = int(choice * len(place.looks))
    best = max(place.looks[i:] + place.looks[:i], key=distance)
    return best if distance(best)[1] > 3 else None


def _visible(camera: Camera, place: Place, ball: Ball | None) -> bool:
    pos = place.position
    nearest = 1.9 if place.role == "sideline" else 0.9
    if np.linalg.norm(camera.pos[:2] - pos[:2]) < nearest:
        return False
    if ball and np.linalg.norm(ball.position[:2] - pos[:2]) < 1.5:
        return False
    return _in_view(camera, pos)


def _audience(
    places: list[Place],
    frame: Frame,
    camera: Camera,
    ball: Ball | None,
    floor: Floor,
    rng: Generator,
) -> Iterator[Person]:
    """Attendance belongs to the event. Occlusion and gaze follow the frame."""
    shared = np.random.default_rng([frame.condition.seed, 405])
    levels = {}
    for role, venue in (
        ("crowd", frame.condition.venue),
        ("sideline", "sideline"),
    ):
        weights, shares = OCCUPANCY[venue]
        levels[role] = shared.choice(shares, p=weights)
    sides = shared.uniform(0.45, 1.25, 4)
    groups = shared.random(max((p.group for p in places), default=-1) + 1)
    target = np.array(ball.position) if ball else np.zeros(3)
    used = []
    for i, place in enumerate(places):
        pos, yaw, role = place.position, place.yaw, place.role
        absent, choice, glance = shared.random(3)
        if place.group < 0:
            if rng.random() >= CROWD_DENSITY:
                continue
            look = place.looks[int(choice * len(place.looks))]
            direction = _turn(_toward(pos, target) - yaw)
            asset = look.gaze(direction, rng)
        else:
            level = levels[role]
            if place.bench and level:
                level = max(0.18, level)
            if (
                absent < 0.12
                or groups[place.group] >= level * sides[place.side]
            ):
                continue
            look = _different(place, used, choice)
            if look is None:
                continue
            used.append((look.info, pos))
            if not _visible(camera, place, ball):
                continue
            direction = _turn(_toward(pos, np.zeros(3)) - yaw) + (
                glance - 0.5
            ) * radians(50)
            asset = look.gaze(direction)
        box = footprint(asset.bounds, pos, yaw)
        if floor.free(box):
            floor.take(box)
            yield Person(f"human_{i}", asset.id, role, tuple(pos.tolist()), yaw)


def _reserve_robot(floor: Floor, robot: Robot, lookup: Lookup) -> None:
    """Project the articulated link bounds, even for fallen players."""
    from .rig import model

    rig = model(robot.model, lookup)
    for link, matrix in rig.links(robot).items():
        if link not in rig.meshes:
            continue
        low, high = rig.meshes[link].bounds
        linear = matrix[:2, :3]
        center = linear @ ((low + high) / 2) + matrix[:2, 3]
        half = abs(linear) @ ((high - low) / 2)
        floor.take(rectangle(*(center - half), *(center + half)))


def _actors(
    venue: Venue,
    frame: Frame,
    camera: Camera,
    robots: Sequence[Robot],
    ball: Ball | None,
) -> Floor:
    if venue.capture:
        floor = deepcopy(venue.floor)
    else:
        # Spectator slots already clear furniture. Goals can project into play.
        floor = Floor([*venue.floor.low, *venue.floor.high], 0)
        for end in (-1, 1):
            low, high = venue.goal_bounds(end)
            floor.take(rectangle(*low[:2], *high[:2]))
    for robot in robots:
        _reserve_robot(floor, robot, venue.lookup)
    origin = camera.pos[:2]
    floor.take(rectangle(-0.3, -0.3, 0.3, 0.3) + origin)
    if ball:
        margin = ball.radius + 0.10
        floor.take(
            rectangle(-margin, -margin, margin, margin) + ball.position[:2]
        )
        if frame.target == "small_ball_near_feet":
            # The requested ankle is beside the ball. Protect its sight line.
            delta = ball.position[:2] - origin
            length = np.linalg.norm(delta)
            if length > 0:
                normal = delta[::-1] * [-1, 1] * 0.40 / length
                floor.take(
                    origin
                    + np.array(
                        [-normal, delta - normal, delta + normal, normal]
                    )
                )
    return floor


def _walk(
    camera: Camera, kind: str, extent: np.ndarray, rng: Generator
) -> np.ndarray | None:
    if kind != "legs" and rng.random() >= 0.9:
        return rng.uniform(-extent, extent)
    u = rng.uniform(0.06, 0.94)
    if rng.random() < 0.3:
        u = rng.integers(2) + rng.uniform(-0.05, 0.05)
    pixel = np.array([u * camera.width, 0.6 * camera.height])
    ray = (camera.rays(pixel) @ camera.world_to_camera[:3, :3])[:2]
    norm = np.linalg.norm(ray)
    if norm < 1e-6:
        return None
    distance = (
        rng.uniform(0.55, 2.2) if kind == "legs" else rng.uniform(1.2, 5.2)
    )
    xy = camera.pos[:2] + ray * distance / norm
    if kind == "legs":
        uv, z = camera.project(np.array([[*xy, 0.25], [*xy, 1.3]]))
        visible = (
            z[0] > 0 and -0.05 * camera.width < uv[0, 0] < 1.05 * camera.width
        )
        if not (
            visible
            and 0 < uv[0, 1] < camera.height
            and (z[1] <= 0 or uv[1, 1] < 0.02 * camera.height)
        ):
            return None
    return xy


def _beside(ball: Ball, bounds: list, yaw: float, rng: Generator) -> np.ndarray:
    """Rest a shoe close to the ball without intersecting the sphere."""
    low, high = np.array(bounds)[:, :2]
    side = np.array([rng.choice([-1, 1]), 0.0])
    if rng.random() < 0.5:
        side = np.array([0.0, 1.0])
    gap = ball.radius + rng.uniform(0.19, 0.36)
    point = (low + high) / 2 + side * (abs(side) @ ((high - low) / 2) + gap)
    point += side[::-1] * rng.uniform(-0.12, 0.12)
    c, s = cos(yaw), sin(yaw)
    return ball.position[:2] - point @ [[c, s], [-s, c]]


@dataclass
class Play:
    camera: Camera
    robots: Sequence[Robot]
    ball: Ball | None
    extent: np.ndarray
    floor: Floor
    rng: Generator
    survey: Survey | None = None

    def propose(
        self, kind: str, asset: Asset
    ) -> tuple[np.ndarray | None, float]:
        rng = self.rng
        yaw = float(rng.uniform(-pi, pi))
        if kind == "ball":
            if not self.ball:
                return None, yaw
            return _beside(self.ball, asset.bounds, yaw, rng), yaw
        if kind == "robot":
            fallen = [
                r for r in self.robots if r.family in ("falling", "lying")
            ]
            options = fallen if fallen and rng.random() < 0.8 else self.robots
            if not options:
                return None, yaw
            robot = options[int(rng.integers(len(options)))]
            target = np.array(robot.position[:2])
            distance, jitter = rng.uniform(0.55, 1.5), 0.15
        elif kind == "official" and self.ball:
            target = np.array(self.ball.position[:2])
            distance, jitter = rng.uniform(1.5, 3.2), 0.25
        elif self.survey and kind == "roam" and rng.random() < 0.65:
            x, y = self.extent
            xy = np.array(
                [
                    rng.uniform(-x, x),
                    rng.choice([-1, 1]) * (y - rng.uniform(0.35, 0.85)),
                ]
            )
            return xy, _toward(xy, np.zeros(2))
        else:
            return _walk(self.camera, kind, self.extent, rng), yaw
        xy = target + distance * np.array([cos(yaw), sin(yaw)])
        return xy, float(_toward(xy, target) + rng.normal(0, jitter))

    def enter(
        self, kind: str, assets: list[Asset], seen: set[str], index: int
    ) -> Person | None:
        camera_clearance = 1.15 if self.survey else 0.55
        # Keep the last tries for a walk elsewhere on a crowded pitch.
        for attempt in range(100):
            if attempt == 70:
                kind = "roam"
            role = {"robot": "handler", "official": "referee"}.get(
                kind, "crossing"
            )
            poses = [
                a
                for a in assets
                if role in a.measurements["roles"]
                and (a.measurements["pose"] == "low") == (kind == "robot")
                and not (
                    kind == "official" and a.measurements["recipe"] == "kick"
                )
            ]
            if not poses:
                kind = "legs" if kind != "legs" else "roam"
                continue
            fresh = [a for a in poses if a.measurements["recipe"] not in seen]
            choices = fresh or poses
            asset = choices[self.rng.integers(len(choices))]
            xy, yaw = self.propose(kind, asset)
            if (
                xy is None
                or np.linalg.norm(xy - self.camera.pos[:2]) < camera_clearance
            ):
                continue
            if attempt < 70 and not self.visible(xy):
                continue
            polygon = footprint(asset.bounds, xy, yaw)
            if (abs(polygon) > self.extent).any() or not self.floor.free(
                polygon, 0.08
            ):
                continue
            self.floor.take(polygon)
            seen.add(asset.measurements["recipe"])
            z = sole_height(self.survey, asset, xy, yaw) if self.survey else 0.0
            return Person(
                f"human_field_{index}",
                asset.id,
                role,
                (float(xy[0]), float(xy[1]), z),
                yaw,
            )
        return None

    def visible(self, xy: np.ndarray) -> bool:
        uv, z = self.camera.project(
            np.array([[*xy, h] for h in (0.1, 0.5, 0.9, 1.3)])
        )
        inside = (uv > 0) & (uv < [self.camera.width, self.camera.height])
        return bool(((z > 0) & inside.all(1)).any())


@lru_cache(maxsize=1)
def _dark_tops() -> set[str]:
    looks = wardrobe({name: body["bottom"] for name, body in CAST.items()})
    return {
        f"{name}_o{outfit}"
        for (name, outfit), look in looks.items()
        if np.dot(
            list(bytes.fromhex(look["top"]["color"])), [0.299, 0.587, 0.114]
        )
        < 72
    }


def _visitors(
    frame: Frame, cast: Cast, play: Play, spec: Captured | None = None
) -> Iterator[Person]:
    rng = play.rng
    if rng.random() >= (spec.people if spec else ON_FIELD_PEOPLE_RATE):
        return
    shared = np.random.default_rng([frame.condition.seed, 406])
    by_person = defaultdict(list)
    for identity, assets in cast.near.items():
        by_person[assets[0].measurements["person"]].append(identity)
    people = shared.permutation(sorted(by_person))
    if spec and shared.random() < spec.socks:
        socked = {
            key
            for key, assets in cast.near.items()
            if assets[0].measurements["footwear"] == "sock"
        }
        for person, outfits in by_person.items():
            by_person[person] = sorted(socked.intersection(outfits)) or outfits
        people = sorted(
            people, key=lambda p: not socked.intersection(by_person[p])
        )
    companion = spec.companion if spec else COMPANION_RATE
    seen = set()
    for i, person in enumerate(people[: 1 + int(rng.random() < companion)]):
        outfits = by_person[person]
        if spec and shared.random() < spec.dark_tops:
            outfits = sorted(_dark_tops().intersection(outfits)) or outfits
        identity = shared.choice(outfits)
        assets = [
            a
            for a in cast.near[identity]
            if frame.template == "restart"
            or not a.measurements["stoppage_only"]
        ]
        kind = str(
            rng.choice(
                ["legs", "ball", "robot", "official", "roam"],
                p=[0.40, 0.02, 0.12, 0.12, 0.34],
            )
        )
        if frame.close_play and not seen:
            kind = "ball"
            assets = [
                a
                for a in assets
                if a.measurements["footwear"] != "sock"
                and not a.measurements["stoppage_only"]
            ] or assets
        visitor = play.enter(kind, assets, seen, i)
        if visitor:
            yield visitor


def populate(
    venue: Venue,
    frame: Frame,
    camera: CameraPose,
    robots: Sequence[Robot],
    ball: Ball | None,
    clothes: dict[str, Asset],
    rng: Generator,
) -> tuple[Person, ...]:
    """Draw the crowd after the observer and any requested foot are fixed."""
    from .observer import camera as rectify

    cast = _cast(tuple(clothes), clothes.__getitem__)
    view = rectify(camera, *VIEWS[0][:2])
    floor = _actors(venue, frame, view, robots, ball)
    f = venue.field
    if venue.capture:
        extent = np.array([f.length / 2 - 0.35, f.width / 2 - 0.05])
        play = Play(
            view, robots, ball, extent, floor, rng, venue.capture.survey
        )
        return tuple(_visitors(frame, cast, play, venue.spec))
    places = _places(venue.layout.__getitem__, cast)
    audience = list(_audience(places, frame, view, ball, floor, rng))
    extent = (
        np.array([f.length / 2 - f.post_diameter, f.width / 2 + f.border])
        - 0.05
    )
    play = Play(view, robots, ball, extent, floor, rng)
    return (*audience, *_visitors(frame, cast, play))
