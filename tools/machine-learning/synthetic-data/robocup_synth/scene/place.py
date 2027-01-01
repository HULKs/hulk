"""Plan whole layouts in parallel. Each slot draws from its own streams."""

import ctypes
import os
import signal
from collections import defaultdict
from collections.abc import Sequence
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass, field, replace
from pathlib import Path

import numpy as np

from ..assets import Asset, Lookup
from ..inputs import Captures, Inputs
from ..records import ROBOTS, Frame, Scene
from ..render.clothes import clothes
from .audit import negative
from .feet import observe, shoes
from .people import populate
from .plays import play
from .rig import model
from .robots import Geometry, Player, assign, group, players
from .schedule import shoe_matches
from .venue import Venue, build


def _pairs(slots: Sequence[Frame]) -> dict[str, Frame]:
    """Reserve negatives before assigning poses so copies count in quotas."""
    splits = defaultdict(list)
    for frame in slots:
        splits[frame.allocation, frame.division, frame.split].append(frame)
    return {
        name: slot
        for batch in splits.values()
        for name, slot in shoe_matches(batch).items()
    }


@dataclass
class Draw:
    frame: Frame
    roster: list[Player]
    partner: Frame | None
    attempt: int = 0


@dataclass
class Planner:
    lookup: Lookup
    models: dict[str, Geometry]
    clothes: dict[str, Asset]
    captures: Captures = field(default_factory=dict)

    def scene(self, draw: Draw, venue: Venue) -> Scene:
        frame = draw.frame
        for retry in range(32):
            seed = frame.seed
            if retry or draw.attempt:
                rng = np.random.default_rng([seed, 7150, draw.attempt, retry])
                seed = int(rng.integers(2**32))
            situation = play(frame, venue, seed)
            cast = players(situation, venue, seed, draw.roster, self.models)
            if not cast:
                continue
            bodies, ball, team, shirt = cast
            camera = observe(
                frame, seed, venue, bodies, ball, team, shirt, self.models["K1"]
            )
            if camera is None:
                continue
            pose, observer, foot = camera
            if venue.capture and venue.spec and venue.capture.survey.doubts:
                from ..captures.review import avoid

                if avoid(venue.capture, venue.spec.appearance, pose):
                    continue
            robots = tuple(b.robot for b in bodies)
            people = populate(
                venue,
                frame,
                pose,
                (*robots, observer.robot)
                if venue.capture and observer
                else robots,
                ball,
                self.clothes,
                np.random.default_rng([seed, 7140]),
            )
            scene = Scene(
                frame,
                pose,
                robots,
                people,
                venue.props,
                ball,
                observer.robot if observer else None,
                venue.neighbours,
                foot_view=foot,
            )
            if draw.partner is None:
                return scene
            if observer:
                bodies.append(observer)
            pair = shoes(scene, venue, bodies, self.clothes)
            if pair:
                return pair
        message = f"Placement exhausted for {frame.name}"
        raise ValueError(message)

    def layout(self, draws: list[Draw]) -> list[Scene]:
        venues = {}
        scenes = []
        for draw in draws:
            condition = draw.frame.condition
            if condition not in venues:
                venues[condition] = build(
                    draw.frame,
                    self.lookup,
                    self.captures.get(draw.frame.allocation),
                )
            result = self.scene(draw, venues[condition])
            scenes.append(result)
            if draw.partner:
                scenes.append(negative(result, draw.partner))
        return scenes


def _planner(inputs: Inputs, cache: Path) -> Planner:
    lookup = inputs.assets.__getitem__
    models = {name: Geometry(model(name, lookup)) for name in ROBOTS}
    return Planner(lookup, models, clothes(lookup, cache), inputs.captures)


_worker: Planner


def _initialize(inputs: Inputs, cache: Path, parent: int) -> None:
    global _worker
    # Forked planners must release both locks on coordinator death.
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(1, signal.SIGKILL, 0, 0, 0):  # PR_SET_PDEATHSIG
        raise OSError(ctypes.get_errno(), "Cannot supervise placement")
    if os.getppid() != parent:
        os._exit(1)
    _worker = _planner(inputs, cache)


def _layout(draws: list[Draw]) -> list[Scene]:
    return _worker.layout(draws)


def place(
    slots: Sequence[Frame], inputs: Inputs, cache: Path, *, workers: int = 1
) -> tuple[Scene, ...]:
    pairs = _pairs(slots)
    reserved = {partner.name for partner in pairs.values()}
    originals = [
        replace(f, template="quiet") if f.name in pairs else f
        for f in slots
        if f.name not in reserved
    ]
    teams = assign(originals, set(pairs))
    groups = defaultdict(list)
    for frame in originals:
        partner = pairs.get(frame.name)
        groups[group(frame)].append(Draw(frame, teams[frame.name], partner))
    batches = sorted(groups.values(), key=len, reverse=True)
    by_name = {}
    planner = _planner(inputs, cache)
    if workers == 1 or len(batches) < 2:
        for batch in batches:
            by_name.update((s.frame.name, s) for s in planner.layout(batch))
    else:
        # Keep the entire layout on one worker to reuse its furniture and cast.
        with ProcessPoolExecutor(
            max_workers=min(len(batches), workers),
            initializer=_initialize,
            initargs=(inputs, cache, os.getpid()),
        ) as pool:
            for scenes in pool.map(_layout, batches):
                by_name.update((s.frame.name, s) for s in scenes)
    return tuple(by_name[frame.name] for frame in slots)


def redraw(
    group: tuple[Scene, ...], attempt: int, inputs: Inputs, cache: Path
) -> tuple[Scene, ...]:
    if len(group) == 1 and group[0].shoe_pair is None:
        source = group[0]
        partner = None
    elif (
        len(group) == 2
        and group[0].shoe_pair
        and group[0].shoe_pair == group[1].shoe_pair
    ):
        source, other = sorted(group, key=lambda s: s.ball is None)
        partner = other.frame
    else:
        raise ValueError(tuple(s.frame.name for s in group))
    players = [Player(r.team, r.role, r.model, r.family) for r in source.robots]
    draw = Draw(source.frame, players, partner, attempt)
    scenes = _planner(inputs, cache).layout([draw])
    placed = {s.frame.name: s for s in scenes}
    return tuple(placed[s.frame.name] for s in group)
