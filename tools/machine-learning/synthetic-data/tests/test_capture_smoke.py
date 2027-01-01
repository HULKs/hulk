"""A complete generated-pitch pair with a synthetic Nyx colour buffer."""

import json
from contextlib import nullcontext
from importlib import import_module
from pathlib import Path
from unittest.mock import Mock

import cv2
import numpy as np
import pytest
from robocup_synth import backend, labels, population, render
from robocup_synth.captures import light
from robocup_synth.inputs import resolve_inputs
from robocup_synth.plan import Batch, checkpoint
from robocup_synth.records import VIEWS
from robocup_synth.render import device
from robocup_synth.scene.place import Planner
from robocup_synth.scene.robots import Geometry
from splat_fixture import write_pitch
from test_actors import geometry as geometry
from test_raster import software


def _render(batch: Batch, monkeypatch: pytest.MonkeyPatch) -> None:
    runtime = Mock()
    runtime.load.return_value = nullcontext(runtime)

    def color(j: int) -> np.ndarray:
        prepared, cameras = runtime.load.call_args.args
        assert prepared.layout.lighting["lights"][0]["intensity"] == 20
        c = cameras[j]
        return np.full((c.height, c.width, 3), [55, 115, 60], np.uint8)

    runtime.render.side_effect = color
    monkeypatch.setattr(device, "runtime", lambda _: runtime)
    monkeypatch.setattr(render, "check_device", lambda _: None)
    cloud = light._cloud
    monkeypatch.setattr(
        light, "_cloud", lambda selection, _: cloud(selection, "cpu")
    )
    try:
        backend.render(batch, 0)
    finally:
        light.release()


@software
def test_captured_pair(
    tmp_path: Path, geometry: Geometry, monkeypatch: pytest.MonkeyPatch
) -> None:
    pytest.importorskip("torch")
    monkeypatch.setenv("GLCONTEXT_DEVICE_INDEX", "0")
    pitch = tmp_path / "pitch"
    write_pitch(pitch)
    (pitch / "CREDITS.md").write_text("Generated pitch")
    # This draw sees a ball from a fallen camera.
    recipe = tmp_path / "recipe.yaml"
    recipe.write_text(
        "- name: sample\n"
        "  venue: {field_id: test, appearance: day, "
        "division: small, people: 0}\n"
        "  seed: 2117\n  per_field: 1\n  balls: [classic]\n"
    )
    inputs = resolve_inputs(recipe, [pitch])
    planner = Planner(
        inputs.assets.__getitem__, {"K1": geometry}, {}, inputs.captures
    )
    placement = import_module("robocup_synth.scene.place")
    monkeypatch.setattr(placement, "_planner", lambda *_: planner)
    plan, _ = population.open_plan(
        tmp_path, inputs, backend.__name__, smoke=True, workers=1
    )
    population.save_inputs(tmp_path, inputs)
    (frame,) = plan.frames
    key = plan.scenes[frame.name]
    job = tmp_path / ".work/job"
    batch = Batch(
        plan.frames,
        job / "scratch",
        job / "output",
        (tmp_path / "cache/scenes" / key,),
        plan.fingerprint,
    )
    batch.scratch.mkdir(parents=True)
    backend.prepare(batch)
    _render(batch, monkeypatch)
    batch.output.rename(tmp_path / "frames")
    folder = tmp_path / "frames" / frame.name
    marker = checkpoint(folder, frame, plan.fingerprint)
    (folder / "checksums.json").write_text(json.dumps(dict(marker, scene=key)))
    dataset = tmp_path / "dataset"
    labels.release(tmp_path, dataset, inputs)
    labels.validate(dataset)
    exposures = []
    for w, h, _ in VIEWS:
        base = dataset / f"{w}x{h}"
        row = json.loads((base / "manifest.jsonl").read_text())
        exposures.append(row["exposure"])
        assert "ply" not in json.dumps(row["exposure"])
        assert row["split"] == "train" and row["venue"] == "capture"
        assert any(b["id"] == "ball" for b in row["boxes"])
        ids = cv2.imread(str(base / row["segments"]), cv2.IMREAD_UNCHANGED)
        assert ids is not None and ids.shape == (h, w)
        owners = {row["segment_table"][str(i)][1] for i in np.unique(ids)}
        assert {"field", "environment", "ball"} <= owners
    low, high = exposures
    assert low["meter"] == high["meter"]
    rng = np.random.default_rng([frame.seed, 7105])
    assert low["meter"]["exposure"] == rng.uniform(0.8, 1.15)
    assert low["meter"]["balance"] == rng.uniform(0.93, 1.07, 3).tolist()
    # The shared blur scales with width, the added lens spread with its root.
    scale = 1280 / 544
    shared_variance = low["optics"]["blur_sigma_px"] ** 2 - 0.38**2
    assert high["optics"]["blur_sigma_px"] ** 2 == pytest.approx(
        shared_variance * scale**2 + 0.38**2 * scale
    )
