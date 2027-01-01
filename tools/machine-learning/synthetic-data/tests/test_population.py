"""Small physical draws exercise recapture without native rendering."""

import importlib
import json
import os
import shutil
import signal
import time
from dataclasses import replace
from multiprocessing import Process
from pathlib import Path
from unittest.mock import patch

import pytest
from robocup_synth import population, scene
from robocup_synth.inputs import Inputs
from robocup_synth.plan import Plan, checkpoint
from robocup_synth.recipe import Allocation
from robocup_synth.records import CameraPose, Frame, Scene, ShoePair
from robocup_synth.runner import run
from test_runner import backend as backend
from test_runner import interrupt, snapshot

INPUTS = Inputs(
    (Allocation("small", "stadium", 21, 3, ("match",)),), {}, "test"
)
SOURCE, PARTNER, OTHER, *_ = population.schedule(INPUTS)


def place(
    slots: tuple[Frame, ...], _inputs: Inputs, _cache: Path, *, workers: int
) -> tuple[Scene, ...]:
    assert workers == 1
    draws = []
    pair = ShoePair(SOURCE.name, SOURCE.seed, "person", "boot", (0, 0, 0))
    for f in slots:
        frame = (
            replace(f, split=SOURCE.split, condition=SOURCE.condition)
            if f == PARTNER
            else f
        )
        seed = SOURCE.seed if f == PARTNER else f.seed
        pose = CameraPose((0, 0, 1), (1, 0, 0, 0), seed, 0)
        shoe = pair if f in (SOURCE, PARTNER) else None
        draws.append(Scene(frame, pose, (), (), (), None, None, shoe_pair=shoe))
    return tuple(draws)


def redraw(
    group: tuple[Scene, ...], attempt: int, _inputs: Inputs, _cache: Path
) -> tuple[Scene, ...]:
    return tuple(
        replace(
            draw,
            frame=replace(draw.frame, seed=draw.frame.seed + 100 * attempt),
            camera=replace(
                draw.camera, sensor_seed=draw.camera.sensor_seed + attempt
            ),
        )
        for draw in group
    )


def generate(output: Path, start: int = 0, stop: int | None = None) -> None:
    with patch.multiple(
        scene, place=place, redraw=redraw, audit=lambda _: None
    ):
        run(
            output,
            INPUTS,
            backend="fake_renderer",
            start=start,
            stop=stop,
            planners=1,
        )


@pytest.fixture(autouse=True)
def setup(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("UNUSABLE", PARTNER.name)
    monkeypatch.setenv("REJECTIONS", "2")
    monkeypatch.setattr(scene, "audit", lambda _: None, raising=False)


def block_placement(output: Path, count: int) -> None:
    placement = importlib.import_module("robocup_synth.scene.place")
    markers = output / "frames"

    def stall(_batch: list) -> None:
        markers.mkdir(exist_ok=True)
        (markers / str(os.getpid())).touch()
        time.sleep(10)
        os._exit(1)

    teams = {f.name: [] for f in population.schedule(INPUTS)}
    with (
        patch.object(placement, "group", side_effect=lambda f: f.name),
        patch.object(placement, "_planner") as planner,
        patch.object(placement, "assign", return_value=teams),
    ):
        planner.return_value.layout.side_effect = stall
        run(
            output,
            INPUTS,
            backend="fake",
            planners=count,
        )


def test_kill_placement(tmp_path: Path) -> None:
    output = tmp_path / f"pool-{tmp_path.stat().st_ino}"
    interrupt(output, 2, signal.SIGKILL, 2, block_placement)
    assert not (output / "plan.json").exists()


def withdraw(output: Path, _count: int) -> None:
    # Die after a real sibling has been withdrawn, before the next removal.
    remove = shutil.rmtree

    def crash(path: Path) -> None:
        remove(path)
        if path.name == SOURCE.name and path.parent.name == "frames":
            os.kill(os.getpid(), signal.SIGKILL)

    with patch.object(shutil, "rmtree", crash):
        generate(output)


def test_paired_recovery(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "resume"
    with monkeypatch.context() as context:
        context.delenv("UNUSABLE")
        generate(output)
    shutil.rmtree(output / "frames" / PARTNER.name)
    interrupt(output, 1, signal.SIGKILL, 0, withdraw)
    assert Plan.load(output).pending == (SOURCE.name, PARTNER.name)
    generate(output)
    full = tmp_path / "reference"
    generate(full)

    assert snapshot(output) == snapshot(full)
    plan = Plan.load(output)
    first, second = plan.history[SOURCE.name]
    assert first["before"] == first["after"] == second["before"]
    assert second["width"] == 1280
    assert second["failed"] == PARTNER.name
    assert second["after"] != first["after"]
    source, partner, *_ = population.verify(output, INPUTS)
    assert source.camera == partner.camera
    assert source.frame.seed == SOURCE.seed + 100
    assert partner.frame.seed == PARTNER.seed + 100
    # Change one high-view identity and refresh its local hashes.
    directory = output / "frames" / PARTNER.name
    path = directory / "1280x1088/record.json"
    record = json.loads(path.read_bytes())
    record["scene"]["frame"]["seed"] += 1
    path.write_text(json.dumps(record))
    data = checkpoint(directory, partner.frame, plan.fingerprint)
    data["scene"] = plan.scenes[PARTNER.name]
    (directory / "checksums.json").write_text(json.dumps(data))
    with pytest.raises(ValueError, match="Unexpected scene"):
        population.verify(output, INPUTS)


def test_failure_limits(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "run"
    monkeypatch.setenv("REJECTIONS", "4")
    with pytest.raises(RuntimeError, match="Too many rejected"):
        generate(output)
    plan = Plan.load(output)
    assert len(plan.history[SOURCE.name]) == 3
    with patch.object(scene, "redraw", redraw):
        for _ in range(3):
            population.redraw(output, (SOURCE.name,), "black image")
    last = Plan.load(output).history[SOURCE.name][-1]
    assert last["after"][0][0] == SOURCE.seed + 100 * (1 + 2 + 3 + 4)
    with pytest.raises(RuntimeError, match="Too many rejected"):
        population.redraw(output, (OTHER.name,), "black image")


def test_recapture(tmp_path: Path) -> None:
    output = tmp_path
    with patch.object(scene, "place", place):
        population.open_plan(output, INPUTS, "fake", smoke=False, workers=1)
    population.redraw(output, (OTHER.name,), "black image")
    changed = Plan.load(output)
    event = changed.history[OTHER.name][0]
    assert event["before"][0][0] == event["after"][0][0]
    assert event["before"][0][1] != event["after"][0][1]


def test_smoke_and_inputs(tmp_path: Path) -> None:
    allocations = tuple(
        Allocation(
            str(i),
            "convention-hall" if i == 1 else "stadium",
            42 + 10 * i,
            3,
            ("match",),
        )
        for i in range(3)
    )
    inputs = replace(INPUTS, allocations=allocations)
    slots = population.schedule(inputs, smoke=True)
    assert [f.condition.venue for f in slots] == ["stadium", "convention-hall"]
    assert all(f.division == "small" for f in slots)
    assert population.fingerprint(inputs) != population.fingerprint(
        replace(inputs, digest="other")
    )
    with patch.object(scene, "place", place):
        draws = population.freeze(inputs, tmp_path, slots=slots)
    assert len(draws) == 2
    altered = replace(draws[0], frame=replace(slots[0], target="other"))
    with (
        patch.object(scene, "place", return_value=(altered, draws[1])),
        pytest.raises(ValueError, match="requested case"),
    ):
        population.freeze(inputs, tmp_path, slots=slots)
    scene_path = next((tmp_path / "scenes").iterdir())
    scene_path.write_bytes(scene_path.read_bytes() + b" ")
    with pytest.raises(ValueError, match="Damaged"):
        population.read_scene(scene_path)


def test_resume_binds_wardrobe(monkeypatch: pytest.MonkeyPatch) -> None:
    original = population.fingerprint(INPUTS)
    digest = population.digest
    monkeypatch.setattr(
        population,
        "digest",
        lambda path: "new" if path.name == "wardrobe.json" else digest(path),
    )
    assert population.fingerprint(INPUTS) != original


def test_reject_condition_shared_across_splits() -> None:
    first = replace(INPUTS.allocations[0], per_field=10)
    other = replace(first, name="other", seed=first.seed + 10**9)
    with pytest.raises(ValueError, match=r"seed.*small.*21.*other.*1000000021"):
        population.schedule(replace(INPUTS, allocations=(first, other)))


def test_replacement_reuses_renderer(tmp_path: Path) -> None:
    generate(tmp_path / "run")
    events = (tmp_path / "events").read_text().splitlines()
    owners = [e.split()[2] for e in events if e.startswith("gpu-")]
    assert len(owners) > 2 and len(set(owners)) == 1


def test_parallel_redraw(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "run"
    first = Process(target=generate, args=(output, 0, 1))
    first.start()
    monkeypatch.setenv("UNUSABLE", OTHER.name)
    generate(output, 1)
    first.join(15)
    assert first.exitcode == 0
    plan = Plan.load(output)
    assert plan.history.keys() == {SOURCE.name, OTHER.name}
    assert [len(events) for events in plan.history.values()] == [2, 2]
    population.verify(output, INPUTS)
