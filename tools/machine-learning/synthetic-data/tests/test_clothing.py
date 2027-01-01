"""Check the material and geometry contracts with small, local assets."""

from collections import Counter
from pathlib import Path

import numpy as np
import pytest
import trimesh
from PIL import Image
from robocup_synth import gltf
from robocup_synth.assets import Asset
from robocup_synth.clothing.equipment import DESIGNS, jersey, match_ball
from robocup_synth.clothing.outfits import atlas, dress
from robocup_synth.clothing.wardrobe import wardrobe
from trimesh.visual import TextureVisuals
from trimesh.visual.material import PBRMaterial


def test_wardrobe_is_balanced_and_independent_of_directory_order() -> None:
    people = {
        f"person_{i:02}": "shorts" if i % 5 == 1 else "jogger"
        for i in range(26)
    }
    looks = wardrobe(people)
    assert looks == wardrobe(dict(reversed(people.items())))
    assert len(looks) == 104
    assert looks["person_00", 0]["top"] == {
        "color": "d8d5cb",
        "accent": "2c3a5a",
        "stripes": True,
        "word": "LAB",
    }
    colors = Counter(v["shoe_color"] for v in looks.values())
    assert 52 <= colors["dark"] <= 63
    assert 30 <= colors["light"] <= 38
    assert colors["socks"] == 3
    for look in looks.values():
        if look["shoe_style"] == "sock":
            assert look["trousers"] != "shorts"
            assert look["shoe"]["upper"] == look["sock"]["color"]


def test_atlas_wraps_without_sampling_another_garment() -> None:
    tile = np.random.default_rng(42).integers(
        256, size=(64, 64, 3), dtype=np.uint8
    )
    maps = {"hair": tile / 255, "top": np.zeros((128, 128, 3))}
    parts = atlas(maps)
    hair = parts["hair"]
    image = hair.image
    assert image is parts["top"].image
    assert hair.roughness < parts["top"].roughness
    x, y = np.array([-66, 0, 63, 193]), np.array([-18, 0, 63, 79])
    uv = np.column_stack(((x + 0.5) / 64, 1 - (y + 0.5) / 64))
    u, v = (uv * hair.scale + (0, hair.offset)).T
    row = ((1 - v) * image.height).astype(int)
    col = ((u % 1) * image.width).astype(int)
    np.testing.assert_array_equal(
        np.asarray(image)[row, col], tile[y % 64, x % 64]
    )


def _patch(z: float) -> trimesh.Trimesh:
    material = PBRMaterial(baseColorTexture=Image.new("RGB", (32, 32), "tan"))
    return trimesh.Trimesh(
        [[0, 0, z], [0.05, 0, z], [0, 0.2, z]],
        [[0, 1, 2]],
        visual=TextureVisuals(uv=[[0, 0], [1, 0], [0, 1]], material=material),
        process=False,
    )


def test_dress_uses_crowd_layers_and_bends_both_shoes(tmp_path: Path) -> None:
    def asset(name: str, meshes: dict) -> Asset:
        path = tmp_path / f"{name}.glb"
        trimesh.Scene(meshes).export(path)
        return Asset(name, "human", path, "fixture", "team", {})

    fit = {"frame": np.eye(4).tolist(), "bend": 0.6}
    pose = {
        "posture": "stand",
        "roles": ["spectator"],
        "stoppage_only": False,
        "shoes": {"L": fit, "R": fit},
        "neck": [[0, 0, 1.4], [0, 0, 1.5]],
        "detail": ["near", "far"],
        "supports": {},
    }
    body = {"top": "polo", "bottom": "jogger", "hair_color": "black"}
    person = asset(
        "person_00",
        {"stand.far.skin": _patch(1.55), "stand.near.skin": _patch(1.6)},
    )
    look = wardrobe({person.id: body["bottom"]})[person.id, 0]
    footwear = asset(
        "shoe_" + look["shoe_style"], {"near": _patch(0), "far": _patch(0)}
    )
    figures = list(dress(person, footwear, body, {"stand": pose}, look, 0))
    np.testing.assert_allclose(
        [r["gaze"] for r, _, _ in figures], np.radians([0, -30, 0, 30])
    )
    for row, scene, image in figures:
        _, left, right = (p.mesh for p in scene)
        assert row["triangles"] == 3
        assert row["bounds"][0][2] == 0
        assert row["bounds"][1][2] == pytest.approx(
            1.6 if row["detail"] == "near" else 1.55
        )
        assert np.max(right.vertices[:, 2]) > 0.03
        np.testing.assert_allclose(left.vertices, right.vertices * [-1, 1, 1])
        np.testing.assert_array_equal(left.faces, right.faces[:, ::-1])
        assert image.mode == "RGB"
    assert not np.array_equal(figures[1][0]["bounds"], figures[-1][0]["bounds"])


def _material(mesh: trimesh.Trimesh) -> PBRMaterial:
    assert isinstance(mesh.visual, TextureVisuals)
    assert isinstance(mesh.visual.material, PBRMaterial)
    return mesh.visual.material


@pytest.mark.parametrize("design", DESIGNS)
def test_jersey_number_changes_both_panels_but_keeps_folds(
    tmp_path: Path, design: str
) -> None:
    cut = tmp_path / "bib.glb"
    patch = _patch(0)
    _material(patch).normalTexture = Image.new("RGB", (4, 4), (128, 128, 255))
    patch.export(cut)
    a, b = (jersey(cut, "yellow", design, n) for n in (1, 99))
    assert a.material["normalTexture"] == b.material["normalTexture"]
    changes = np.asarray(a.color()) != np.asarray(b.color())
    assert changes[:, :512].any() and changes[:, 512:].any()


def test_wear_changes_print_and_roughness_only(tmp_path: Path) -> None:
    path = tmp_path / "ball.glb"
    _patch(0).export(path)
    [a], [b] = (match_ball(path, wear, 73) for wear in (0, 0.2))
    np.testing.assert_array_equal(a.mesh.vertices, b.mesh.vertices)
    np.testing.assert_array_equal(a.mesh.faces, b.mesh.faces)
    assert b.pbr["roughnessFactor"] == pytest.approx(
        a.pbr["roughnessFactor"] + 0.2
    )
    assert not np.array_equal(np.asarray(a.color()), np.asarray(b.color()))


@pytest.mark.parametrize(("base", "expected"), [(0.55, 0.70), (1.0, 0.95)])
def test_wear_preserves_panel_finish(
    tmp_path: Path, base: float, expected: float
) -> None:
    path = tmp_path / "panel.glb"
    mesh = _patch(0)
    material = _material(mesh)
    material.metallicRoughnessTexture = Image.new("RGB", (4, 4), (255, 145, 0))
    material.roughnessFactor = base
    mesh.export(path)
    [worn] = match_ball(path, 0.15, 31)
    assert worn.pbr["roughnessFactor"] == pytest.approx(expected)
    [source] = gltf.parts(path).values()
    assert (
        worn.pbr["metallicRoughnessTexture"]
        == source.pbr["metallicRoughnessTexture"]
    )


def test_pose_files_share_atlas_and_keep_uvs(tmp_path: Path) -> None:
    from robocup_synth.render.clothes import _figure
    from robocup_synth.staging import read_glb

    atlas = tmp_path / "far.png"
    for i in range(2):
        mesh = _patch(i)
        _material(mesh).roughnessFactor = 0.9
        path = tmp_path / f"gaze-{i}.glb"
        source = tmp_path / "source.glb"
        mesh.export(source)
        [part] = gltf.parts(source).values()
        _figure(path, [part], atlas, part.color())
        tree, _ = read_glb(path)
        assert tree["images"] == [{"uri": "far.png"}]
        loaded = trimesh.load_mesh(path, process=False)
        assert isinstance(loaded.visual, TextureVisuals)
        assert isinstance(mesh.visual, TextureVisuals)
        np.testing.assert_array_equal(loaded.visual.uv, mesh.visual.uv)
        assert _material(loaded).roughnessFactor == 0.9
        assert _material(loaded).baseColorTexture.getpixel((1, 1)) == (
            210,
            180,
            140,
        )


def test_equipment_cache_separates_wear_and_print(tmp_path: Path) -> None:
    from dataclasses import replace

    from robocup_synth.records import Condition
    from robocup_synth.render.clothes import ball, bib

    path = tmp_path / "ball.glb"
    _patch(0).export(path)
    asset = Asset("classic", "ball", path, "fixture", "team", {})
    day = Condition("stadium", 2, "ordinary", "", "", "spray", 0, 0)
    clean = ball(asset, day, tmp_path)
    assert clean == ball(asset, replace(day, fade=1), tmp_path)
    assert clean != ball(asset, replace(day, ball_wear=0.1), tmp_path)
    matte = ball(asset, replace(day, venue="capture"), tmp_path)
    [panel] = gltf.parts(matte).values()
    assert matte != clean and panel.pbr["roughnessFactor"] == 1.0
    cut = asset
    one, two = (bib(cut, "cyan", "band", n, tmp_path) for n in (1, 2))
    assert one.read_bytes() != two.read_bytes()
