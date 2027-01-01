"""The production handoff consumes frozen records and closes early exits."""

import sys
from collections.abc import Generator
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock, patch

import numpy as np
import pytest
from robocup_synth import backend, labels, population, scene
from robocup_synth.fields import FIELDS
from robocup_synth.plan import Batch, RejectedView, RetryFrame
from robocup_synth.prepared import (
    Instance,
    Layout,
    PreparedScene,
    read_prepared,
)
from robocup_synth.records import VIEWS, Part
from test_population import INPUTS, OTHER, place


def test_backend(tmp_path: Path) -> None:
    (draw,) = place((OTHER,), INPUTS, tmp_path, workers=1)
    frame = draw.frame
    key = population.store(tmp_path / "cache", draw)
    root = tmp_path / ".work/job"
    (root / "scratch").mkdir(parents=True)
    population.save_inputs(tmp_path, INPUTS)
    batch = Batch(
        (frame,),
        root / "scratch",
        root / "output",
        (tmp_path / "cache/scenes" / key,),
        population.fingerprint(INPUTS),
    )
    part = Instance(Part("ground", "", "turf", "field", None), None, 0)
    layout = Layout((draw,), FIELDS["small"], (part,))
    prepared = PreparedScene(
        layout, np.eye(4)[None, None], np.ones((1, 1), bool), (np.eye(3)[None],)
    )
    with patch.object(
        scene, "assemble", create=True, return_value=prepared
    ) as assemble:
        backend.prepare(batch)
        assemble.assert_called_once_with(
            (draw,), INPUTS, tmp_path / "cache", scratch=batch.scratch
        )
        # A committed predecessor still determines the pending frame's IDs.
        first = replace(draw, frame=replace(frame, index=42))
        first_key = population.store(tmp_path / "cache", first)
        assemble.return_value = PreparedScene(
            Layout(
                (first, draw), layout.field, (part, replace(part, raster=1))
            ),
            np.tile(np.eye(4), (2, 2, 1, 1)),
            np.eye(2, dtype=bool),
            prepared.triangles * 2,
        )
        cache = tmp_path / "cache/scenes"
        partial = replace(batch, assembly=(cache / first_key, cache / key))
        backend.prepare(partial)
        assemble.assert_called_with(
            (first, draw), INPUTS, tmp_path / "cache", scratch=batch.scratch
        )
        assert read_prepared(partial).active.tolist() == [[False, True]]
        assemble.return_value = prepared
        backend.prepare(batch)
    with pytest.raises(ValueError, match="changed"):
        backend.initialize(tmp_path, "wrong", None)

    closed = []
    profiles = list(VIEWS)

    def capture(data: PreparedScene, device: int) -> Generator[tuple]:
        assert data.layout == layout
        assert device == 0
        try:
            for width, height, _ in profiles:
                camera = SimpleNamespace(width=width, height=height)
                yield 0, SimpleNamespace(camera=camera), {}
        finally:
            closed.append(True)

    render = SimpleNamespace(
        capture=capture, check_device=Mock(), shutdown=Mock()
    )
    with (
        patch.dict(sys.modules, {"robocup_synth.render": render}),
        patch.object(labels, "write_view", create=True) as write,
        patch.object(Batch, "seal") as seal,
    ):
        backend.render(batch, 0)
        seal.assert_called_once_with(0)
        assert write.call_count == 2
        assert write.call_args.args[0] == batch.output / frame.name
        profiles.pop()
        with pytest.raises(ValueError, match="missing view"):
            backend.render(batch, 0)
        write.side_effect = RejectedView(frame.name, 544, "black")
        with pytest.raises(RejectedView, match="black"):
            backend.render(batch, 0)
        marker = batch.output / frame.name / "checksums.json"
        marker.parent.mkdir(parents=True)
        marker.touch()
        write.side_effect = RetryFrame("unknown binding")
        with pytest.raises(RetryFrame):
            backend.render(batch, 0)
        assert not marker.exists()
        backend.shutdown()
        render.check_device.assert_called_once_with(0)
        render.shutdown.assert_called_once_with()
        assert len(closed) == 4
