"""Small deterministic backend for subprocess and publication tests."""

import errno
import json
import os
import signal
import subprocess
import sys
import time
from dataclasses import asdict
from pathlib import Path

import numpy as np
from robocup_synth.fields import FIELDS
from robocup_synth.plan import Batch, Plan, RejectedView, RetryFrame
from robocup_synth.population import read_scene
from robocup_synth.prepared import (
    Instance,
    Layout,
    PreparedScene,
    read_prepared,
    write_prepared,
)
from robocup_synth.records import VIEWS, Part
from robocup_synth.storage import content_key


def _event(stage: str, name: str) -> None:
    log = Path(os.environ["EVENTS"])
    with log.open("a") as stream:
        stream.write(f"{stage} {name} {os.getpid()}\n")
    if os.getenv("CRASH") == stage:
        # Simulate a compiler that escapes its caller's process group.
        helper = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(20)"],
            start_new_session=True,
        )
        with log.open("a") as stream:
            stream.write(f"compiler {name} {helper.pid}\n")
        os.kill(os.getpid(), signal.SIGKILL)
    if os.getenv(stage) == name:
        try:
            log.with_suffix(f".{stage}").touch(exist_ok=False)
        except FileExistsError:
            return
        os.kill(os.getpid(), int(os.getenv("SIGNAL", "9")))


def prepare(batch: Batch) -> None:
    if os.environ["CUDA_VISIBLE_DEVICES"] != "-1":
        raise RuntimeError
    scenes = [read_scene(path) for path in batch.records]
    for frame in batch.frames:
        _event("plan", frame.name)
    ground = Instance(Part("ground", "", "turf", "field", None), None, 0)
    layout = Layout(tuple(scenes), FIELDS[batch.frames[0].division], (ground,))
    active = np.ones((len(scenes), 1), bool)
    transforms = np.tile(np.eye(4), (*active.shape, 1, 1))
    write_prepared(
        batch, PreparedScene(layout, transforms, active, (np.eye(3)[None],))
    )


def render(batch: Batch, device: int) -> None:
    if not isinstance(device, int):
        raise TypeError(device)
    if os.getenv("CRASH"):
        (batch.scratch / "native.log").write_bytes(
            b"old\n" * 50 + b"last error"
        )
    _event(f"gpu-{device}", batch.frames[0].name)
    prepared = read_prepared(batch)
    for index, scene in enumerate(prepared.layout.scenes):
        frame = scene.frame
        for width, height, _ in VIEWS:
            mode = f"{width}x{height}"
            root = batch.output / frame.name / mode
            root.mkdir(parents=True)
            assembly = batch.assembly or batch.records
            instance = assembly.index(batch.records[index]) + 1
            data = content_key(scene.camera.sensor_seed, mode, instance)
            for name in ("rgb", "depth", "segments"):
                (root / f"{name}.png").write_text(data)
            (root / "record.json").write_text(
                json.dumps({"scene": asdict(scene), "instance": instance})
            )
            _fault(batch, frame.name, width)
        batch.seal(index)


def _fault(batch: Batch, name: str, width: int) -> None:
    if width == 1280 and os.getenv("UNUSABLE") == name:
        plan = Plan.load(batch.run)
        failures = sum(
            event["failed"] == name
            for history in plan.history.values()
            for event in history
        )
        if failures < int(os.environ["REJECTIONS"]):
            raise RejectedView(name, width, "black image")
    if width == 544:
        _event("render", name)
        if os.getenv("STALL"):
            time.sleep(20)
        if fault := os.getenv("NATIVE"):
            from robocup_synth.render.nyx import _native, diagnostics

            marker = batch.run / "attempted"
            if fault != "once" or not marker.exists():
                marker.touch()
                with diagnostics(batch.scratch), _native():
                    os.write(2, b"[ERROR] upload failed\n")
                    if fault == "oom":
                        os.write(2, b"VK_ERROR_OUT_OF_DEVICE_MEMORY\n")
        if os.getenv("REJECT"):
            raise RetryFrame(name)
        if os.getenv("FULL"):
            raise OSError(errno.ENOSPC, "full")
        time.sleep(0.005)


def shutdown() -> None:
    _event("shutdown", "done")
