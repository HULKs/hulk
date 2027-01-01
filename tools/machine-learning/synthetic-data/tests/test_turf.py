"""CPU checks for attached paint, tape and per-pose near pile."""

from dataclasses import replace
from pathlib import Path
from zipfile import ZipFile

import cv2
import numpy as np
import trimesh
from robocup_synth.assets import Asset
from robocup_synth.camera import Camera
from robocup_synth.carpet import Canvas, Carpet
from robocup_synth.fields import FIELDS, PAINT_HEIGHT, Field
from robocup_synth.records import Condition
from robocup_synth.render.turf import (
    _mask,
    _uncovered,
    blades,
    build,
    lay_tape,
    tape_mesh,
)
from robocup_synth.scene.field import markings, paint
from robocup_synth.staging import read_glb
from trimesh.visual import TextureVisuals

# Use a small pitch to keep material maps under one megapixel.
PITCH = Field(
    1.8,
    1.2,
    0.6,
    0.4,
    0.8,
    0.3,
    0.3,
    0,
    0.04,
    0.08,
    0.36,
    0.24,
    0.1,
    0.015,
    goal_area_length=0.2,
    border=0.2,
)
HALL = Condition(
    "convention-hall", 8, "ordinary", "k1_lush", "park", "spray", 0.6, 0
)


def _pile(folder: Path) -> Asset:
    name = "turf_clumped"
    path = folder / f"{name}.zip"
    yarn = np.random.default_rng(42).integers(50, 180, (256, 256, 3), np.uint8)
    with ZipFile(path, "w") as archive:
        for kind, pixels in {
            "Color": yarn,
            "Roughness": yarn[:, :, 0],
            "NormalGL": np.full_like(yarn, [255, 128, 128]),
        }.items():
            ok, data = cv2.imencode(".jpg", pixels)
            assert ok
            archive.writestr(f"{name}_{kind}.jpg", data.tobytes())
    return Asset(name, "turf", path, "fixture", "team", {"tile_meters": 1.0})


def _down(focal: float) -> Camera:
    k = np.array([[focal, 0, 32], [0, focal, 32], [0, 0, 1]])
    pose = np.diag([1.0, -1.0, -1.0, 1.0])
    pose[2, 3] = 2.5
    return Camera(64, 64, 0.03, 100, pose, k)


def test_paint_and_pile_share_uvs_and_ownership(tmp_path: Path) -> None:
    pile = _pile(tmp_path)
    lookup = {pile.id: pile}.__getitem__
    paths = build(PITCH, HALL, lookup, tmp_path)
    assert paths == build(PITCH, HALL, lookup, tmp_path)
    floor, lines = (trimesh.load_mesh(p, process=False) for p in paths)
    np.testing.assert_allclose(floor.vertices[:, 2], 0)
    np.testing.assert_allclose(lines.triangles, paint(PITCH), atol=1e-7)
    assert read_glb(paths[0])[0]["images"] == read_glb(paths[1])[0]["images"]
    color = cv2.imread(str(paths[0].parent / "color.png"))
    assert color is not None
    h, w = color.shape[:2]
    assert (
        color[h // 2 - 60 : h // 2 + 60, w // 2].mean()
        > color[h // 2 - 60 : h // 2 + 60, w // 2 + w // 8].mean() + 40
    )
    cameras = (_down(70), _down(140))
    patches = blades(PITCH, HALL, lookup, tmp_path, cameras)
    assert patches == blades(PITCH, HALL, lookup, tmp_path, cameras)
    assert patches.keys() == {"turf", "markings"}
    for kind, path in patches.items():
        # Flattening a scene recomputes normals, hiding the yarn lighting.
        [mesh] = trimesh.load_scene(path, process=False).geometry.values()
        assert isinstance(mesh, trimesh.Trimesh)
        assert np.all(mesh.vertices[:, 2] >= 0)
        assert 0.001 < mesh.vertices[:, 2].max() < 0.02
        assert np.all(mesh.vertex_normals[:, 2] > 0)
        assert len(mesh.faces) % 6 == 0
        if kind == "turf":
            assert 3500 < len(mesh.faces) // 6 < 8500
        # The tips on white strokes sample a brighter part of the shared atlas.

        assert isinstance(mesh.visual, TextureVisuals)
        uv = mesh.visual.uv.reshape(-1, 10, 2)
        assert np.all(uv == uv[:, :1])
        x, y = (uv[:, 0] * [w, h]).astype(int).T
        green = color[h - 1 - y, x, 1]
        assert (np.median(green) > 115) == (kind == "markings")
    empty = replace(cameras[0], world_to_camera=np.eye(4))
    assert blades(PITCH, HALL, lookup, tmp_path, (empty,)) == {}


def test_tape_replaces_painted_pile_and_lifts_at_joints(tmp_path: Path) -> None:
    pile = _pile(tmp_path)
    lookup = {pile.id: pile}.__getitem__
    taped = replace(HALL, paint="tape")
    ground, markings = build(PITCH, taped, lookup, tmp_path)
    assert read_glb(ground)[0]["images"] != read_glb(markings)[0]["images"]
    assert blades(PITCH, taped, lookup, tmp_path, (_down(70),)).keys() == {
        "turf"
    }
    # Probe the actual adhesive including corners displaced beyond the axes.
    surface = trimesh.load_mesh(markings, process=False)
    probes = surface.triangles[:, 0] * 0.99 + surface.triangles_center * 0.01
    assert not _uncovered(markings.parent, probes[:, :2], probes[:, None]).any()
    mesh = tape_mesh(FIELDS["medium"], 3, 0.5, 1.0).mesh
    assert mesh.vertices[:, 2].min() == PAINT_HEIGHT
    assert mesh.vertices[:, 2].max() > PAINT_HEIGHT + 0.002
    assert np.all(mesh.face_normals[:, 2] > 0)


def test_direct_sun_drives_drier_finish_with_same_tufts() -> None:
    dark = Carpet.sample(HALL, sunlit=False)
    sun = Carpet.sample(HALL, sunlit=True)
    assert dark.blade == sun.blade and dark.heading == sun.heading
    assert sun.depth == dark.depth / 4
    assert sun.roughness >= max(1.15, dark.roughness)


def test_blades_resume_after_only_color_was_published(tmp_path: Path) -> None:
    pile = _pile(tmp_path)
    lookup = {pile.id: pile}.__getitem__
    paths = build(PITCH, HALL, lookup, tmp_path)
    finish = paths[0].parent / "finish.png"
    for path in (*paths, finish, paths[0].parent / "normal.png"):
        path.unlink()
    patches = blades(PITCH, HALL, lookup, tmp_path, (_down(70),))
    assert patches
    for path in patches.values():
        for image in read_glb(path)[0]["images"]:
            assert (path.parent / image["uri"]).is_file()


def test_fractional_coverage_on_off_center_stripe() -> None:
    canvas = Canvas(np.array([[-0.5, -0.5], [0.5, 0.5]]), (256, 256), 1)
    xy = np.array([[-0.3, 0.175], [0.3, 0.175], [0.3, 0.225], [-0.3, 0.225]])
    mask = _mask(xy[[[0, 1, 2], [0, 2, 3]]], canvas)[:, 128] / 255
    assert np.any((mask > 0) & (mask < 1))
    assert abs(np.average(canvas.y, weights=mask) - 0.2) < 0.0005
    assert abs(mask.sum() / 256 - 0.05) < 0.001


def test_taped_circle_edges_follow_the_laid_strips() -> None:
    from robocup_synth.labels.geometry import edges

    field = FIELDS["medium"]
    _, lines = markings(field)
    lay_tape(field, 3, lines)
    circle = next(line for line in lines if line["id"] == "center_circle")
    actual = edges(circle, field.line_width, np.linspace(0, 1, 721))
    assert np.ptp(actual[..., 2]) > 0.0005
    assert np.linalg.norm(np.diff(actual, axis=1), axis=2).max() < 0.04
    for side in range(2):
        stations = np.concatenate(circle["ribbons"])[:, side]
        np.testing.assert_allclose(actual[side, [0, -1]], stations[[0, -1]])
