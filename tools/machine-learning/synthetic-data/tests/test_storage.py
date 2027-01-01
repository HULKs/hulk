"""Asset integrity, immutable cache races and the planner handoff."""

from argparse import ArgumentParser
from dataclasses import replace
from pathlib import Path

import numpy as np
import pytest
from robocup_synth.assets import load_assets
from robocup_synth.fields import FIELDS
from robocup_synth.inputs import add_inputs, resolve_inputs
from robocup_synth.plan import Batch
from robocup_synth.prepared import (
    Instance,
    Layout,
    PreparedScene,
    read_prepared,
    write_prepared,
)
from robocup_synth.recipe import Allocation
from robocup_synth.records import CameraPose, Part, Scene
from robocup_synth.scene.schedule import frames
from robocup_synth.storage import content_key, digest, ordered, publish


def test_asset_identity_and_paths(tmp_path: Path) -> None:
    header = "id kind file sha256 credit measurements"
    mesh = tmp_path / "chair.glb"
    mesh.write_bytes(b"abc")
    value = digest(mesh)
    assert (
        value
        == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    )
    row = f'chair prop chair.glb {value} team {{"triangles":2}}'
    path = tmp_path / "manifest.tsv"
    valid = f"{header}\n{row}\n".replace(" ", "\t")
    path.write_text(valid)
    assets, _ = load_assets(tmp_path)
    chair = assets["chair"]
    assert (
        chair.path == mesh and chair.triangles == 2 and chair.credit == "team"
    )
    for text in (
        valid + row.replace(" ", "\t"),
        valid.replace("chair.glb", "../chair.glb"),
    ):
        path.write_text(text)
        with pytest.raises(ValueError):
            load_assets(tmp_path)
    path.write_text(valid)
    mesh.write_bytes(b"other")
    with pytest.raises(ValueError, match="Checksum"):
        load_assets(tmp_path)


def test_atomic_cache_publication(tmp_path: Path) -> None:
    key = content_key("bib", {"color": "blue", "number": 1})
    assert key == content_key("bib", {"number": 1, "color": "blue"})
    assert key != content_key("bib", {"number": 2, "color": "blue"})
    path = tmp_path / key
    with pytest.raises(InterruptedError), publish(path) as output:
        output.write(b"partial")
        raise InterruptedError
    assert not list(tmp_path.iterdir())
    with publish(path) as delayed:
        delayed.write(b"done")
        assert not path.exists()
        with publish(path) as first:
            first.write(b"done")
        assert path.read_bytes() == b"done"
    with pytest.raises(ValueError, match="Conflicting"), publish(path) as other:
        other.write(b"different")
    assert path.read_bytes() == b"done"
    assert list(tmp_path.iterdir()) == [path]


def test_shared_rasters_survive_both_views(tmp_path: Path) -> None:
    frame = next(frames(Allocation("stadium", "stadium", 1, 1, ("match",))))
    batch = Batch((frame,), tmp_path, tmp_path / "output")
    camera = CameraPose((0, 0, 1), (1, 0, 0, 0), 17, 0)
    scene = Scene(frame, camera, (), (), (), None, None)
    mesh = tmp_path / "seat.glb"
    mesh.write_bytes(b"opaque")
    parts = tuple(
        Instance(
            Part(f"seat/{i}", "", "border_object", f"chair_{i}", None), mesh, 0
        )
        for i in range(2)
    )
    layout = Layout((scene,), FIELDS["small"], parts)
    transforms = np.tile(np.eye(4), (1, 2, 1, 1))
    transforms[0, 1, 0, 3] = 2
    stage = PreparedScene(
        layout, transforms, np.array([[True, False]]), (np.eye(3)[None],)
    )
    write_prepared(batch, stage)
    transforms[:] = 0
    restored = read_prepared(batch)
    assert restored.layout == layout
    assert restored.transforms[0, 1, 0, 3] == 2
    assert not restored.active[0, 1]
    assert len(restored.triangles) == 1
    assert not restored.triangles[0].flags.writeable
    assert not restored.transforms.flags.writeable
    assert isinstance(restored.triangles[0], np.memmap)
    assert isinstance(restored.transforms, np.memmap)
    del restored
    assert not any(
        fd.resolve().parent == tmp_path
        for fd in Path("/proc/self/fd").iterdir()
    )
    with pytest.raises(ValueError, match="assigned"):
        read_prepared(replace(batch, frames=(replace(frame, seed=8),)))
    other = replace(frame, split="train")
    changed = replace(layout, scenes=(scene, replace(scene, frame=other)))
    with pytest.raises(ValueError, match="appearance"):
        write_prepared(
            replace(batch, frames=(frame, other)),
            replace(stage, layout=changed),
        )
    np.save(tmp_path / "active.npy", np.ones((2, 1), bool))
    with pytest.raises(ValueError, match="activity"):
        read_prepared(batch)


def test_extra_asset_directories_bind_inputs(tmp_path: Path) -> None:
    def write(folder: Path, name: str, data: bytes) -> None:
        folder.mkdir(exist_ok=True)
        path = folder / "ball.glb"
        path.write_bytes(data)
        header = "id kind file sha256 credit measurements"
        row = f"{name} ball ball.glb {digest(path)} team {{}}"
        (folder / "manifest.tsv").write_text(
            f"{header}\n{row}\n".replace(" ", "\t")
        )

    base = tmp_path / "base"
    extra = tmp_path / "extra"
    write(base, "match", b"white")
    write(extra, "training", b"black")
    path = tmp_path / "recipe.yaml"
    path.write_text(
        "- {name: test, venue: stadium, per_field: 10, seed: 1, "
        "balls: [training]}"
    )
    parser = ArgumentParser()
    add_inputs(parser)
    args = parser.parse_args(["--recipe", str(path), "--asset-dir", str(extra)])
    with pytest.raises(ValueError, match="Missing ball"):
        resolve_inputs(path, [], shipped=base)
    initial = resolve_inputs(args.recipe, args.asset_dir, shipped=base)
    assert initial.assets["training"].path == extra / "ball.glb"
    moved = extra.rename(tmp_path / "moved")
    assert initial.digest == resolve_inputs(path, [moved], shipped=base).digest
    write(extra, "alternate", b"white")
    args = parser.parse_args(
        ["--asset-dir", str(moved), "--asset-dir", str(extra)]
    )
    combined = resolve_inputs(path, args.asset_dir, shipped=base)
    assert combined.digest != initial.digest
    assert set(combined.assets) == {"match", "training", "alternate"}
    write(extra, "training", b"blue")
    assert initial.digest != resolve_inputs(path, [extra], shipped=base).digest
    with pytest.raises(ValueError, match="Duplicate asset"):
        resolve_inputs(path, [moved, extra], shipped=base)


def _inherited(path: Path) -> bool:
    return any(
        fd.exists() and fd.samefile(path)
        for fd in Path("/proc/self/fd").iterdir()
    )


def test_parallel_export_does_not_inherit_the_open_manifest(
    tmp_path: Path,
) -> None:
    manifest = tmp_path / "manifest.jsonl"
    with manifest.open("w"):
        assert not any(ordered(_inherited, [manifest], 2))
