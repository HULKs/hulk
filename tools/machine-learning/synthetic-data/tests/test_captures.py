"""One artificial pitch with a sloping floor and an obstructed sideline."""

from dataclasses import replace
from pathlib import Path
from shutil import copytree

import numpy as np
import pytest
import yaml
from robocup_synth.assets import load_assets
from robocup_synth.captures.venue import Venue, load_venue
from robocup_synth.labels.write import ground_height
from robocup_synth.plan import Batch
from robocup_synth.prepared import read_prepared, write_prepared
from robocup_synth.recipe import Allocation, Captured
from robocup_synth.records import CameraPose, Part, Scene
from robocup_synth.scene.assemble import Draws
from robocup_synth.scene.hall.floor import rectangle
from robocup_synth.scene.schedule import frames
from robocup_synth.scene.venue import Venue as LayoutVenue
from splat_fixture import FIELD, PILLAR, height, index, write_pitch


def _load(root: Path) -> Venue:
    assets, _ = load_assets(root)
    return load_venue(assets.__getitem__, "test")


@pytest.fixture
def pitch(tmp_path: Path) -> Path:
    root = tmp_path / "pitch"
    write_pitch(root)
    return root


def test_camera_selects_one_calibrated_volume(pitch: Path) -> None:
    venue = _load(pitch)
    west = np.array([-3, 0, 2])
    assert venue.volume("day", west).file == "west.ply"
    assert venue.volume("night", west).file == "main.ply"
    assert venue.volume("day", np.array([-2, 0, 2])).file == "main.ply"
    with pytest.raises(ValueError, match="coverage"):
        venue.volume("day", np.array([-2, 0, 2.01]))
    matrix = venue.manifest.source_to_field.matrix()
    np.testing.assert_allclose(matrix @ [0, 4, 2, 1], [1, 2, 1, 1])


def test_survey_drives_geometry(pitch: Path) -> None:
    venue = _load(pitch)
    s = venue.survey
    xy = np.array([[0.5, -0.5], [5, 0]])
    np.testing.assert_allclose(s.height_at(xy), height(xy))
    assert s.height_at(np.array([50, 0])) == height(xy[1])
    vertices = s.ground(FIELD.length, FIELD.width, FIELD.border).vertices
    np.testing.assert_array_equal(vertices[len(vertices) // 2], [0, 0, 0.01])
    np.testing.assert_allclose(
        venue.halfway_edges()[:, 0, 0], -FIELD.line_width / 2
    )
    paint = s.paint()
    a, b, c = paint.vertices[paint.faces].transpose(1, 0, 2)
    assert np.all(np.cross(b - a, c - a)[:, 2] > 0)
    np.testing.assert_array_equal(s.anchors["center"][1], [0, 0, 0.01])
    splat = venue.splats["main.ply"]
    rows = splat.rows()
    assert rows.shape == (splat.count, 14) and 4000 < splat.count < 8000
    assert not rows.flags.writeable
    matrix = venue.manifest.source_to_field.matrix()
    xyz = rows[:100, :3] @ matrix[:3, :3].T + matrix[:3, 3]
    np.testing.assert_allclose(xyz[:, 2], height(xyz[:, :2]), atol=1e-8)


def test_asset_identity_and_layout(pitch: Path) -> None:
    (pitch / "main.ply").write_bytes(b"damaged")
    with pytest.raises(ValueError, match="Checksum"):
        _load(pitch)
    write_pitch(pitch)
    path = pitch / "west.ply"
    path.write_bytes(path.read_bytes()[:-4])
    index(pitch, yaml.safe_load((pitch / "venue.yaml").read_text()))
    with pytest.raises(ValueError, match="payload"):
        _load(pitch)


def test_rejects_nonfinite_gaussian_even_when_hash_matches(pitch: Path) -> None:
    path = pitch / "main.ply"
    path.write_bytes(path.read_bytes()[:-4] + np.float32(np.nan).tobytes())
    index(pitch, yaml.safe_load((pitch / "venue.yaml").read_text()))
    with pytest.raises(ValueError, match="Non-finite"):
        _load(pitch)


def test_rejects_broken_solid(pitch: Path) -> None:
    path = pitch / "survey.npz"
    with np.load(path) as data:
        arrays = dict(data)
    arrays["faces.pillar"][0, 0] = len(arrays["vertices.pillar"])
    np.savez(path, allow_pickle=False, **arrays)
    index(pitch, yaml.safe_load((pitch / "venue.yaml").read_text()))
    with pytest.raises(ValueError, match="triangles"):
        _load(pitch)


def test_only_named_doubtful_stretches_are_loaded(pitch: Path) -> None:
    path = pitch / "survey.npz"
    with np.load(path) as data:
        arrays = dict(data)
    manifest = yaml.safe_load((pitch / "venue.yaml").read_text())
    west = manifest["appearances"]["day"]["volumes"][0]
    west["doubts"] = ["corner"]
    index(pitch, manifest)
    with pytest.raises(ValueError, match="Unmatched"):
        _load(pitch)
    points = arrays["line.sideline_1"][:2].mean(axis=1)
    for value, error in (
        (points[:1], "two centreline points"),
        (points[None], "Invalid survey array"),
        (points * np.nan, "Invalid survey array"),
        (points, None),
    ):
        arrays["doubt.corner"] = value
        np.savez(path, allow_pickle=False, **arrays)
        index(pitch, manifest)
        if error:
            with pytest.raises(ValueError, match=error):
                _load(pitch)
    venue = _load(pitch)
    np.testing.assert_array_equal(venue.survey.doubts["corner"], points)
    assert venue.volume("day", np.array([-3, 0, 1])).doubts == ("corner",)
    assert not venue.volume("night", np.array([-3, 0, 1])).doubts
    del west["doubts"]
    index(pitch, manifest)
    with pytest.raises(ValueError, match="Unmatched"):
        _load(pitch)
    arrays["unknown.corner"] = arrays.pop("doubt.corner")
    np.savez(path, allow_pickle=False, **arrays)
    index(pitch, manifest)
    with pytest.raises(ValueError, match="Unexpected survey arrays"):
        _load(pitch)
    west["unknown"] = ["corner"]
    with pytest.raises(ValueError, match="Extra inputs"):
        index(pitch, manifest)


def test_rejects_ambiguous_volume_order(pitch: Path) -> None:
    manifest = yaml.safe_load((pitch / "venue.yaml").read_text())
    manifest["appearances"]["day"]["volumes"].reverse()
    with pytest.raises(ValueError, match="default volume"):
        index(pitch, manifest)


def test_measurements_survive_worker_handoff(pitch: Path) -> None:
    assets, _ = load_assets(pitch)
    capture = load_venue(assets.__getitem__, "test")
    venue = LayoutVenue.measured(capture, assets.__getitem__)
    assert venue.field == FIELD
    assert not venue.floor.free(rectangle(-0.02, -0.02, 0.02, 0.02) + PILLAR)
    assert venue.floor.free(rectangle(-0.02, -0.02, 0.02, 0.02))
    for end in (-1, 1):
        low, high = venue.goal_bounds(end)
        assert low[0] < end * FIELD.length / 2 < high[0]
    assert venue.height_at(np.zeros(2)) == 0.01
    site = Captured("test", "day", "small")
    frame = next(frames(Allocation("test", site, 10, 4, ("ball",))))
    pose = CameraPose((-2, 0, 1), (1, 0, 0, 0), 11, -1)
    scene = Scene(frame, pose, (), (), (), None, None)
    scratch = pitch / "scratch"
    scratch.mkdir()
    batch = Batch((frame,), scratch, pitch / "output")
    draws = Draws((scene,), pitch, scratch)
    part = Part("pillar", "", "border_object", "environment", None)
    draws.proxy(part, capture.survey.solids["pillar"])
    lighting = {"lights": capture.survey.lamps.tolist()}
    prepared = draws.finish(venue, lighting, appearance="day")
    write_prepared(batch, prepared)
    read = read_prepared(batch)
    assert read.layout.capture == capture.select("day", pose.position)
    assert read.layout.lighting == lighting
    assert read.layout.instances[0].mesh is None
    np.testing.assert_array_equal(read.triangles[0], prepared.triangles[0])
    west = replace(scene, camera=replace(pose, position=(-3, 0, 1)))
    with pytest.raises(ValueError, match="cross capture volumes"):
        Draws((scene, west), pitch, scratch).finish(
            venue, lighting, appearance="day"
        )
    held_out = replace(frame, split="test")
    layout = replace(prepared.layout, scenes=(replace(scene, frame=held_out),))
    with pytest.raises(ValueError, match="training"):
        write_prepared(
            replace(batch, frames=(held_out,)), replace(prepared, layout=layout)
        )


def test_portable_calibration_identity(pitch: Path) -> None:
    root = copytree(pitch, pitch.parent / "copy")
    _, key = load_assets(pitch)
    assets, moved = load_assets(root)
    assert moved == key
    assert isinstance(
        load_venue(assets.__getitem__, "test").manifest.field, type(FIELD)
    )
    data = yaml.safe_load((root / "venue.yaml").read_text())
    data["appearances"]["night"]["flux"] *= 2
    index(root, data)
    assert load_assets(root)[1] != key
    del assets["test/west.ply"]
    with pytest.raises(KeyError):
        load_venue(assets.__getitem__, "test")


def test_ground_height_at_shoe_midpoint(pitch: Path) -> None:
    links = {
        "trunk": [0, 0, 0.6, 1, 0, 0, 0],
        "right_ankle_roll_link": [0.2, -0.1, 0.04, 1, 0, 0, 0],
        "left_ankle_roll_link": [0, 0.1, 0.02, 1, 0, 0, 0],
    }
    xy = np.array([0.1 + (0.113 - 0.092) / 2, 0.0])
    actual = ground_height(_load(pitch).survey, "T1", links)
    assert actual == pytest.approx(height(xy))
