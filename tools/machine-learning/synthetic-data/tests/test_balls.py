from functools import partial
from pathlib import Path
from zipfile import ZipFile

import numpy as np
import pytest
import trimesh
from robocup_synth.assets import load_assets
from robocup_synth.blender.balls import prepare
from trimesh.exchange.gltf import export_glb, export_gltf

EXTRAS = {
    "title": "../Match | Ball",
    "author": "Test creator\n\n# [link](bad)",
    "source": "https://example.org/ball",
    "license": "CC-BY-4.0",
}


def credit(tree: dict, **edits: str) -> None:
    tree["asset"]["extras"] = EXTRAS | edits


def test_downloads(tmp_path: Path) -> None:
    mesh = trimesh.creation.icosphere(subdivisions=1, radius=5)
    mesh.apply_translation([1, 2, 3])
    source = tmp_path / "model.glb"
    zipped = tmp_path / "model.zip"
    output = tmp_path / "balls"

    source.write_bytes(export_glb(mesh, tree_postprocessor=credit))
    prepare(output, [source])
    assets, _ = load_assets(output)
    ball = assets["match_ball"]
    assert ball.kind == "ball" and ball.triangles == len(mesh.faces)
    unit = trimesh.load_mesh(ball.path)
    np.testing.assert_allclose(np.linalg.norm(unit.vertices, axis=1), 1)
    notice = (output / "CREDITS.md").read_text()
    for value in EXTRAS.values():
        assert "\n    " + " ".join(value.split()) + "\n" in notice
    with pytest.raises(FileExistsError):
        prepare(output, [source])
    with ZipFile(zipped, "w") as archive:
        files = export_gltf(mesh, tree_postprocessor=credit)
        for name, data in files.items():
            archive.writestr("folder/" + name, data)
    other = tmp_path / "other"
    prepare(other, [zipped])
    assert load_assets(other)[0]["match_ball"].sha256 == ball.sha256
    with ZipFile(zipped, "a") as archive:
        archive.writestr("../outside", b"")
    with pytest.raises(ValueError, match="Unsafe"):
        prepare(tmp_path / "unsafe", [zipped])


def test_rejected_downloads(tmp_path: Path) -> None:
    path = tmp_path / "model.glb"
    output = tmp_path / "balls"
    for edits, error in [
        ({"license": ""}, "Missing"),
        ({"license": "CC-BY-ND-4.0"}, "license"),
        ({"title": "Classic"}, "Duplicate"),
        ({}, "round"),
    ]:
        mesh = trimesh.creation.icosphere() if edits else trimesh.creation.box()
        write_credit = partial(credit, **edits)
        path.write_bytes(export_glb(mesh, tree_postprocessor=write_credit))
        with pytest.raises(ValueError, match=error):
            prepare(output, [path])
        assert not output.exists()
