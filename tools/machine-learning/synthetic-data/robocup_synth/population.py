"""Freeze physical draws and journal replacements under the run lock."""

import json
import platform
import shutil
from collections import Counter, defaultdict
from collections.abc import Sequence
from dataclasses import asdict, replace
from importlib.metadata import PackageNotFoundError, version
from pathlib import Path

from pydantic import TypeAdapter

from . import MODELS, PROJECT, scene
from .inputs import Captures, Inputs
from .plan import Plan, verify_checkpoint
from .records import ROBOTS, VIEWS, Frame, Scene
from .scene.schedule import frames
from .storage import checksum, content_key, digest, ordered, publish

type Pairs = dict[str, tuple[str, ...]]

_SCENE = TypeAdapter(Scene)
_INPUTS = TypeAdapter(Inputs)


def runtime_sources() -> list[Path]:
    """Include model conversion and scene generation, skip offline tools."""
    package = PROJECT / "robocup_synth"
    return [
        path
        for path in package.rglob("*.py")
        if path != package / "poses/build.py"
        and not path.is_relative_to(package / "captures/fit")
        and (
            path.parent != package / "blender"
            or path.name in {"__init__.py", "links.py"}
        )
    ]


def fingerprint(inputs: Inputs) -> str:
    """Bind the code, model sources, measured tables and actual runtime."""
    files = [
        PROJECT / "uv.lock",
        MODELS / "uv.lock",
        MODELS.parent / "simulator/assets/k1_robot.xml",
        *MODELS.glob("src/robot_models/**/*.py"),
        *(
            MODELS / "robots" / name / f"{name}.blend"
            for name in map(str.lower, ROBOTS)
        ),
        *runtime_sources(),
        PROJECT / "robocup_synth/clothing/wardrobe.json",
        *PROJECT.glob("poses/*.npz"),
        *PROJECT.glob("poses/*.json"),
    ]
    versions = {}
    for package in (
        "gs-nyx",
        "torch",
        "moderngl",
        "opencv-python-headless",
        "numpy",
        "scipy",
        "trimesh",
        "pillow",
    ):
        try:
            versions[package] = version(package)
        except PackageNotFoundError:
            versions[package] = None
    return content_key(
        inputs.digest,
        VIEWS,
        platform.python_version(),
        versions,
        {str(p.relative_to(MODELS.parent)): digest(p) for p in files},
    )


def schedule(inputs: Inputs, *, smoke: bool = False) -> tuple[Frame, ...]:
    slots = []
    chosen = set()
    owners = {}
    for allocation in inputs.allocations:
        if smoke and allocation.venue in chosen:
            continue
        for frame in frames(allocation):
            key = frame.condition.seed
            split, first = owners.setdefault(key, (frame.split, allocation))
            if split != frame.split:
                message = (
                    f"Condition {key} shared by {split} and {frame.split}. "
                    f"Change the seed of {first.name} ({first.seed}) or "
                    f"{allocation.name} ({allocation.seed})"
                )
                raise ValueError(message)
            slots.append(frame)
            if smoke:
                chosen.add(allocation.venue)
                break
    return tuple(slots)


def identity(slots: Sequence[Frame]) -> str:
    return content_key([asdict(f) for f in slots])


def save_inputs(output: Path, inputs: Inputs) -> None:
    # Only private scratch contains the local paths to already checked assets.
    temp = output / ".work/inputs.tmp"
    temp.unlink(missing_ok=True)
    temp.write_bytes(_INPUTS.dump_json(inputs))
    temp.replace(output / ".work/inputs.json")


def read_inputs(output: Path) -> Inputs:
    return _INPUTS.validate_json((output / ".work/inputs.json").read_bytes())


def store(cache: Path, draw: Scene) -> str:
    data = _SCENE.dump_json(draw)
    key = checksum(data)
    with publish(cache / "scenes" / key) as file:
        file.write(data)
    return key


def read_scene(path: Path) -> Scene:
    data = path.read_bytes()
    if checksum(data) != path.name:
        message = f"Damaged scene: {path}"
        raise ValueError(message)
    return _SCENE.validate_json(data, strict=True)


def _volumes(draws: Sequence[Scene], captures: Captures) -> dict[str, str]:
    keys = {}
    for draw in draws:
        frame = draw.frame
        if frame.allocation in captures:
            spec, venue = captures[frame.allocation]
            selection = venue.select(spec.appearance, draw.camera.position)
            keys[frame.name] = content_key(
                selection.field_id,
                selection.appearance,
                selection.volume.model_dump(),
            )
    return keys


def _audit(
    draws: Sequence[Scene], captures: Captures, plan: Plan | None = None
) -> None:
    if not captures:
        scene.audit(draws)
        return
    fields = {
        name: venue.manifest.field for name, (_, venue) in captures.items()
    }
    scene.audit(draws, fields)
    if plan and plan.volumes != _volumes(draws, captures):
        message = "Capture volumes do not match frozen cameras"
        raise ValueError(message)


def freeze(
    inputs: Inputs,
    cache: Path,
    *,
    slots: tuple[Frame, ...] | None = None,
    workers: int = 1,
    keys: dict[str, str] | None = None,
) -> tuple[Scene, ...]:
    if slots is None:
        slots = schedule(inputs)
    draws = scene.place(slots, inputs, cache, workers=workers)
    _check_slots(slots, draws)
    _audit(draws, inputs.captures)
    if keys is None:
        keys = {}
    for draw in draws:
        keys[draw.frame.name] = store(cache, draw)
    return draws


def _check_slots(slots: Sequence[Frame], draws: Sequence[Scene]) -> None:
    def category(frame: Frame) -> tuple:
        return (
            frame.name,
            frame.split,
            frame.condition.venue,
            frame.mode,
            frame.target,
            frame.ball_asset,
        )

    for frame, draw in zip(slots, draws, strict=True):
        if category(frame) != category(draw.frame):
            message = f"Changed slot, split or requested case: {frame.name}"
            raise ValueError(message)


def open_plan(
    output: Path, inputs: Inputs, backend: str, *, smoke: bool, workers: int
) -> tuple[Plan, Pairs]:
    stamp = fingerprint(inputs)
    cache = output / "cache"
    slots = schedule(inputs, smoke=smoke)
    key = identity(slots)
    if (output / "plan.json").exists():
        plan = Plan.load(output)
        if (plan.backend, plan.fingerprint, plan.schedule) != (
            backend,
            stamp,
            key,
        ):
            message = "Resume requires an unchanged plan and inputs"
            raise ValueError(message)
        draws = load_draws(output, plan)
        _check_slots(slots, draws)
        _audit(draws, inputs.captures, plan)
        if plan.pending:
            _withdraw(output, plan)
    else:
        keys = {}
        draws = freeze(inputs, cache, slots=slots, workers=workers, keys=keys)
        plan = Plan(
            backend,
            stamp,
            key,
            tuple(d.frame for d in draws),
            keys,
            volumes=_volumes(draws, inputs.captures),
        )
        plan.save(output)
    return plan, siblings(draws)


def load_draws(output: Path, plan: Plan) -> tuple[Scene, ...]:
    draws = tuple(
        read_scene(output / "cache/scenes" / plan.scenes[f.name])
        for f in plan.frames
    )
    if tuple(d.frame for d in draws) != plan.frames or len(draws) != len(
        plan.scenes
    ):
        message = "Scene index does not match the plan"
        raise ValueError(message)
    return draws


def siblings(draws: Sequence[Scene]) -> Pairs:
    pairs = defaultdict(list)
    for draw in draws:
        if pair := draw.shoe_pair:
            pairs[pair.source_id].append(draw.frame)
    result = {}
    for source, members in pairs.items():
        names = [f.name for f in members]
        if (
            len(members) != 2
            or source not in names
            or members[0].group != members[1].group
        ):
            message = f"Missing shoe sibling: {source}"
            raise ValueError(message)
        group = tuple(sorted(names, key=lambda name: name != source))
        result.update(dict.fromkeys(names, group))
    return result


def _withdraw(output: Path, plan: Plan) -> None:
    for name in plan.pending:
        path = output / "frames" / name
        if path.exists():
            shutil.rmtree(path)
    plan.pending = ()
    plan.save(output)


def _reserve(plan: Plan, names: tuple[str, ...], failed: str) -> int:
    venues = {
        f.name: ("capture", f.allocation)
        if f.condition.venue == "capture"
        else f.condition.venue
        for f in plan.frames
    }
    counts = Counter(venues.values())
    failures = {
        event["failed"] for events in plan.history.values() for event in events
    }
    failures.add(failed)
    venue = venues[failed]
    limit = max(2, counts[venue] // 100)
    retries = Counter(e["failed"] for e in plan.history.get(names[0], ()))
    if (
        retries[failed] >= 3
        or sum(venues[name] == venue for name in failures) > limit
    ):
        message = f"Too many rejected images in {venue}: {failed}"
        raise RuntimeError(message)
    # Each member gets a recapture. Number physical draws across the pair.
    return retries.total() - len(retries) + 1 if retries[failed] else 0


def redraw(
    output: Path, names: tuple[str, ...], reason: str, *, width: int = 544
) -> Plan:
    """The failing slot comes first. Journal both members before removal."""
    plan = Plan.load(output)
    draws = load_draws(output, plan)
    by_name = {d.frame.name: d for d in draws}
    failed = names[0]
    group = siblings(draws).get(failed, (failed,))
    if set(names) - set(group) or plan.pending:
        raise ValueError(names)
    attempt = _reserve(plan, group, failed)
    original = tuple(by_name[name] for name in group)
    cache = output / "cache"
    inputs = read_inputs(output) if attempt or plan.volumes else None
    if attempt and inputs:
        changed = scene.redraw(original, attempt, inputs, cache)
        _check_slots([d.frame for d in original], changed)
        if siblings(changed) != siblings(original):
            message = f"Changed shoe partners: {group}"
            raise ValueError(message)
    else:
        # Keep the camera and sensor draw identical for a counterfactual pair.
        changed = original
        if len(group) == 1:
            (draw,) = original
            seed = int(content_key(draw.frame.seed, "recapture")[:8], 16)
            changed = (
                replace(draw, camera=replace(draw.camera, sensor_seed=seed)),
            )
    by_name.update(zip(group, changed, strict=True))
    captures = inputs.captures if inputs else {}
    _audit(tuple(by_name.values()), captures)
    previous_volume = plan.volumes.get(failed)
    plan.volumes.update(_volumes(changed, captures))
    plan.frames = tuple(d.frame for d in by_name.values())
    for draw in changed:
        plan.scenes[draw.frame.name] = store(cache, draw)
    plan.history.setdefault(group[0], []).append(
        {
            "failed": failed,
            "before_volume": previous_volume,
            "width": width,
            "reason": reason,
            "before": [[d.frame.seed, d.camera.sensor_seed] for d in original],
            "after": [[d.frame.seed, d.camera.sensor_seed] for d in changed],
            "names": group,
        }
    )
    plan.pending = group
    plan.save(output)
    _withdraw(output, plan)
    return plan


def _verify_pair(job: tuple[Path, Scene, str, str]) -> None:
    root, draw, stamp, key = job
    directory = root / draw.frame.name
    verify_checkpoint(directory, draw.frame, stamp, key)
    for width, height, _ in VIEWS:
        record = json.loads(
            (directory / f"{width}x{height}/record.json").read_bytes()
        )
        if _SCENE.validate_python(record["scene"]) != draw:
            message = f"Unexpected scene in {directory} at {width}"
            raise ValueError(message)


def verify(
    output: Path, inputs: Inputs, *, workers: int = 1
) -> tuple[Scene, ...]:
    """Read both delivered views and re-audit the final population in order."""
    plan = Plan.load(output)
    slots = schedule(inputs)
    if (
        plan.pending
        or plan.schedule != identity(slots)
        or plan.fingerprint != fingerprint(inputs)
    ):
        message = "Incomplete run or changed inputs"
        raise ValueError(message)
    draws = load_draws(output, plan)
    _check_slots(slots, draws)
    root = output / "frames"
    if root.is_symlink() or {p.name for p in root.iterdir()} != set(
        plan.scenes
    ):
        message = "Unexpected or missing frame directories"
        raise ValueError(message)
    jobs = (
        (root, d, plan.fingerprint, plan.scenes[d.frame.name]) for d in draws
    )
    for _ in ordered(_verify_pair, jobs, workers):
        pass
    siblings(draws)
    _audit(draws, inputs.captures, plan)
    return draws
