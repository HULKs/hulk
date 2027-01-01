"""Join CPU assembly, paired native capture and label writing."""

from contextlib import closing
from dataclasses import replace
from functools import cache
from pathlib import Path

from . import labels, scene
from .inputs import Inputs, cached_venue
from .plan import Batch, RetryFrame
from .population import fingerprint, read_inputs, read_scene
from .prepared import read_prepared, write_prepared
from .records import VIEWS
from .storage import digest


@cache
def initialize(output: Path, stamp: str, device: int | None) -> Inputs:
    inputs = read_inputs(output)
    if fingerprint(inputs) != stamp:
        message = "Worker inputs have changed since planning"
        raise ValueError(message)
    for asset in inputs.assets.values():
        if digest(asset.path) != asset.sha256:
            raise ValueError(asset.id)
    if device is not None:
        from .render import check_device

        check_device(device)
    return inputs


def prepare(batch: Batch) -> None:
    draws = tuple(
        read_scene(record) for record in batch.assembly or batch.records
    )
    inputs = initialize(batch.run, batch.fingerprint, None)
    prepared = scene.assemble(
        draws, inputs, batch.run / "cache", scratch=batch.scratch
    )
    if batch.assembly:
        # Keep all instance IDs, but capture only the unpublished rows.
        rows = [batch.assembly.index(path) for path in batch.records]
        layout = replace(
            prepared.layout,
            scenes=tuple(prepared.layout.scenes[i] for i in rows),
        )
        prepared = replace(
            prepared,
            layout=layout,
            active=prepared.active[rows],
            transforms=prepared.transforms[rows],
        )
    write_prepared(batch, prepared)


def render(batch: Batch, device: int) -> None:
    from .render.nyx import diagnostics

    with diagnostics(batch.scratch):
        try:
            _render(batch, device)
        except RetryFrame:
            # A native warning can invalidate even the already rendered pairs.
            for frame in batch.frames:
                (batch.output / frame.name / "checksums.json").unlink(
                    missing_ok=True
                )
            raise


def _render(batch: Batch, device: int) -> None:
    from .captures.light import release
    from .render import capture

    prepared = read_prepared(batch)
    lookup = initialize(batch.run, batch.fingerprint, device).assets.__getitem__
    missing = {
        (i, width, height)
        for i in range(len(batch.frames))
        for width, height, _ in VIEWS
    }
    if selection := prepared.layout.capture:
        from .captures.light import developer, lights

        venue = cached_venue(lookup, selection.field_id)
        layout = replace(prepared.layout, lighting=lights(venue, selection))
        prepared = replace(prepared, layout=layout)
        develop = developer(
            prepared, venue, f"cuda:{device}", batch.run / "cache"
        )
        stream = capture(prepared, device, develop=develop)
    else:
        release()
        stream = capture(prepared, device)
    with closing(stream) as views:
        for index, view, exposure in views:
            missing.remove((index, view.camera.width, view.camera.height))
            root = batch.output / batch.frames[index].name
            labels.write_view(root, prepared, index, view, exposure, lookup)
            if not any(i == index for i, _, _ in missing):
                batch.seal(index)
    if missing:
        index, width, _ = min(missing)
        raise ValueError((batch.frames[index].name, width, "missing view"))


def shutdown() -> None:
    from .captures.light import release
    from .render import shutdown as close_runtime

    release()
    close_runtime()
