"""Exercise the process boundary, range ownership and durable checkpoints."""

import json
import os
import signal
import time
from collections import Counter
from collections.abc import Callable
from dataclasses import replace
from multiprocessing import Process
from pathlib import Path
from unittest.mock import patch

import pytest
from robocup_synth import population, scene, worker
from robocup_synth.inputs import Inputs
from robocup_synth.recipe import Allocation
from robocup_synth.records import CameraPose, Frame, Scene
from robocup_synth.runner import locked, run

INPUTS = Inputs(
    (Allocation("stadium", "stadium", 610000000, 20, ("match",)),), {}, "test"
)
SLOTS = population.schedule(INPUTS)


def _place(
    slots: tuple[Frame, ...], *_: object, **_kwargs: object
) -> tuple[Scene, ...]:
    return tuple(
        Scene(
            f,
            CameraPose((0, 0, 1), (1, 0, 0, 0), f.seed, 0),
            (),
            (),
            (),
            None,
            None,
        )
        for f in slots
    )


def generate(output: Path, start: int = 0, stop: int | None = None) -> None:
    with patch.multiple(scene, place=_place, audit=lambda _: None):
        run(
            output,
            INPUTS,
            backend="fake_renderer",
            start=start,
            stop=stop,
            device=int(start > 0),
        )


@pytest.fixture(autouse=True)
def backend(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    monkeypatch.setenv("EVENTS", str(tmp_path / "events"))


def snapshot(root: Path) -> dict[Path, bytes]:
    return {
        path.relative_to(root): path.read_bytes()
        for path in root.rglob("*")
        if path.is_file()
    }


def events(stage: str) -> list[list[str]]:
    return [
        line.split()[1:]
        for line in Path(os.environ["EVENTS"]).read_text().splitlines()
        if line.startswith(stage + " ")
    ]


def wait_for(predicate: Callable[[], object]) -> None:
    deadline = time.monotonic() + 15
    while not predicate():
        assert time.monotonic() < deadline
        time.sleep(0.01)


def interrupt(
    output: Path,
    count: int,
    sig: signal.Signals,
    after: int,
    target: Callable[[Path, int], None],
) -> None:
    def run_target() -> None:
        try:
            target(output, count)
        except KeyboardInterrupt:
            raise SystemExit(130) from None

    parent = Process(target=run_target)
    parent.start()
    try:
        if after:
            wait_for(lambda: len(list((output / "frames").glob("*"))) >= after)
            assert parent.pid
            os.kill(parent.pid, sig)
        parent.join(15)
        assert parent.exitcode == (130 if sig == signal.SIGINT else -sig)
    finally:
        if parent.is_alive():
            parent.kill()
            parent.join()


def test_touching_ranges(tmp_path: Path) -> None:
    output = tmp_path / "run"
    first = Process(target=generate, args=(output, 0, 1))
    first.start()
    generate(output, 1)
    first.join(15)
    assert first.exitcode == 0
    assert events("gpu-0")[0][0] == SLOTS[0].name
    assert events("gpu-1")
    assert len(events("render")) == len(SLOTS)
    assert len(events("shutdown")) == 2
    second = next(f for f in SLOTS[1:] if f.group == SLOTS[0].group)
    record = output / "frames" / second.name / "544x448/record.json"
    assert json.loads(record.read_text())["instance"] == 2
    reference = tmp_path / "reference"
    generate(reference)
    assert snapshot(output) == snapshot(reference)
    generate(output, 0, 31)
    generate(output, 31)
    assert len(events("render")) == 2 * len(SLOTS)


@pytest.mark.parametrize("sig", [signal.SIGKILL, signal.SIGINT])
def test_interrupt_and_resume(tmp_path: Path, sig: signal.Signals) -> None:
    output = tmp_path / "run"
    interrupt(output, 0, sig, 3, generate)
    pids = {pid for stage in ("plan", "render") for _, pid in events(stage)}
    wait_for(lambda: all(not Path(f"/proc/{pid}").exists() for pid in pids))
    kept = snapshot(output / "frames")
    assert kept
    generate(output, 12)
    generate(output, 0, 12)
    assert snapshot(output / "frames").items() >= kept.items()
    assert len(list((output / "frames").iterdir())) == len(SLOTS)


def test_range_ownership_and_scratch_cleanup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "run"
    monkeypatch.setenv("STALL", "1")
    owner = Process(target=generate, args=(output, 0, 15))
    owner.start()
    try:
        wait_for(lambda: (tmp_path / "events").exists() and events("render"))
        scratch = output / ".work"
        active = next(scratch.glob("*/output/*/544x448/record.json"))
        monkeypatch.delenv("STALL")
        generate(output, 15, 16)
        assert active.is_file()
        with pytest.raises(RuntimeError, match="overlap"):
            generate(output, 14)
        with (
            pytest.raises(RuntimeError, match="Another command"),
            locked(output),
        ):
            pytest.fail("release while rendering")
    finally:
        owner.kill()
        owner.join()

    # Simulate a disk still full after reclaiming the killed command's files.
    with patch("shutil.disk_usage") as usage:
        usage.return_value.free = 0
        with pytest.raises(RuntimeError, match="free disk space"):
            generate(output)
        assert not scratch.exists()
        usage.assert_called_once()


@pytest.mark.parametrize("fault", ["CRASH", "REJECT", "STALL"])
def test_retry_limit(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, fault: str
) -> None:
    monkeypatch.setenv(fault, "render")
    if fault == "STALL":
        monkeypatch.setattr(worker, "BATCH_TIMEOUT", 0.3)
    with pytest.raises(RuntimeError, match="three times") as error:
        generate(tmp_path / "run", stop=1)
    assert len({pid for _, pid in events("render")}) == 3
    if fault == "CRASH":
        assert "last error" in str(error.value)
        assert len(events("compiler")) == 3
        assert all(
            not Path(f"/proc/{pid}").exists() for _, pid in events("compiler")
        )
    if fault == "STALL":
        assert "timed out" in str(error.value)


def test_worker_disk_error(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capfd: pytest.CaptureFixture,
) -> None:
    output = tmp_path / "run"
    monkeypatch.setenv("FULL", "1")
    with pytest.raises(OSError, match="Disk or quota full"):
        generate(output)
    stderr = capfd.readouterr().err
    assert "fake_renderer.py" in stderr and "in _fault" in stderr
    assert not list((output / "frames").iterdir())


def test_resume_checks_inputs_and_artifacts(tmp_path: Path) -> None:
    output = tmp_path / "run"
    generate(output)
    original = snapshot(output)
    with pytest.raises(ValueError, match="unchanged"):
        run(output, replace(INPUTS, digest="other"), backend="fake_renderer")
    image = next(output.rglob("rgb.png"))
    image.write_bytes(b"corrupt")
    with pytest.raises(ValueError, match="Damaged"):
        generate(output)
    image.parents[1].rename(tmp_path / "quarantine")
    generate(output)
    assert snapshot(output) == original


def test_foreign_output(tmp_path: Path) -> None:
    output = tmp_path / "other"
    scratch = output / ".work"
    scratch.mkdir(parents=True)
    file = scratch / "unrelated"
    file.write_text("keep")
    with pytest.raises(ValueError, match="Missing plan"):
        generate(output)
    (output / "plan.json").write_text("{}")
    with pytest.raises(ValueError, match="checksum"):
        generate(output)
    assert file.read_text() == "keep"


def test_mid_batch_loss(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    first, second, *_ = [f for f in SLOTS if f.group == SLOTS[0].group]
    monkeypatch.setenv("plan", first.name)
    monkeypatch.setenv("render", second.name)
    output = tmp_path / "run"
    generate(output)
    attempts = Counter(name for name, _ in events("render"))
    assert attempts[first.name] == 1
    assert attempts[second.name] == 2
    generate(tmp_path / "reference")
    assert snapshot(output) == snapshot(tmp_path / "reference")


@pytest.mark.parametrize("fault", ["once", "always", "oom"])
def test_native_recovery(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, fault: str
) -> None:
    output = tmp_path / "run"
    monkeypatch.setenv("NATIVE", fault)
    if fault == "once":
        generate(output, stop=1)
    else:
        reason = (
            "VK_ERROR_OUT_OF_DEVICE_MEMORY"
            if fault == "oom"
            else "upload failed"
        )
        with pytest.raises(RuntimeError, match=reason):
            generate(output, stop=1)
    assert (
        len({pid for _, pid in events("render")})
        == {"once": 2, "always": 3, "oom": 1}[fault]
    )
