"""Analytic projections of surveyed tape, uprights and recorded distractors."""

import json
from dataclasses import replace
from importlib import import_module
from pathlib import Path

import cv2
import numpy as np
import pytest
import yaml
from robocup_synth import population
from robocup_synth.assets import load_assets
from robocup_synth.camera import Camera
from robocup_synth.captures import marks, review
from robocup_synth.captures.venue import Ignore, Venue, load_venue
from robocup_synth.inputs import Inputs, cached_venue
from robocup_synth.labels import View, lines, paint, release, write_view
from robocup_synth.labels.field import HIDDEN, Landmarks
from robocup_synth.labels.geometry import edges, length
from robocup_synth.plan import checkpoint, verify_checkpoint
from robocup_synth.prepared import Layout, PreparedScene
from robocup_synth.recipe import Allocation, Captured
from robocup_synth.records import VIEWS, CameraPose, Part, Scene
from robocup_synth.scene import observer
from robocup_synth.scene.schedule import frames
from splat_fixture import index, write_pitch


@pytest.fixture
def venue(tmp_path: Path) -> Venue:
    write_pitch(tmp_path)
    return load_venue(load_assets(tmp_path)[0].__getitem__, "test")


def _view(x: float = 0, y: float = 0, size: int = 0) -> View:
    w, h, _ = VIEWS[size]
    matrix = np.diag([1.0, -1.0, -1.0, 1.0])
    matrix[:3, 3] = [-x, y, 1]
    k = np.array([[w, 0, w / 2], [0, w, h / 2], [0, 0, 1]])
    camera = Camera(w, h, 0.05, 100, matrix, k)
    return View(
        camera,
        np.full((h, w, 3), 60, np.uint8),
        np.full((h, w), 0.99, "f"),
        np.ones((h, w), np.uint16),
        {
            1: Part("ground", "", "turf", "field", None),
            2: Part("markings", "", "line_paint", "field", None),
            3: Part("post_1_1", "", "goal_post", "post_1_1", "post"),
        },
    )


def _decision(venue: Venue, view: View, name: str) -> dict:
    pitch = marks.pitch(venue)
    point = next(p for p in pitch.landmarks if p["id"] == name)
    return Landmarks(view, pitch).decide(point)


def test_torn_tape_and_missing_kickoff(venue: Venue) -> None:
    survey = venue.survey
    del survey.anchors["center"], survey.ribbons["center_0"]
    ribbon = survey.ribbons.pop("sideline_1")
    survey.ribbons["left"] = ribbon[:30]
    survey.ribbons["right"] = ribbon[40:]
    model = marks.pitch(venue)
    assert [p["id"] for p in model.landmarks] == list(survey.anchors)
    assert "center" not in model.supports
    assert not any(line["id"].startswith("penalty_1_") for line in model.lines)
    left, right = model.lines[-2:]
    for line, i, j in ((left, 0, 29), (right, 40, -1)):
        ends = edges(line, 0, np.array([0.0, 1.0]))
        np.testing.assert_allclose(ends.swapaxes(0, 1), ribbon[[i, j]])
        assert length(line) == pytest.approx(
            np.linalg.norm(ends[0, 1] - ends[0, 0])
        )


def test_sparse_ribbon_crosses_crop_between_stations(venue: Venue) -> None:
    ribbon = venue.survey.ribbons["center_line"][[0, -1]]
    line = {"kind": "ribbon", "edges": ribbon}
    camera = _view(y=1.5).camera
    t = lines._sample(line, 0, camera)
    uv, _ = camera.project(edges(line, 0, t).mean(axis=0))
    assert np.any((uv[:, 1] > 0) & (uv[:, 1] < camera.height))


def test_measured_halfway_and_final_rgb(venue: Venue) -> None:
    view = _view()
    venue.survey.ribbons["center_line"][:, :, 0] *= 2
    view.ids[:, 245:299] = 2
    view.ids[214:234, 237:307] = 2
    view.rgb[:, 245:299] = 220
    assert _decision(venue, view, "center")["supervision"] == "ignore"
    view.rgb[view.ids == 2] = 220
    assert _decision(venue, view, "center")["supervision"] == "positive"


def test_displaced_cross_threshold() -> None:
    view = _view()
    view.camera.intrinsics[:2, :2] = np.eye(2) * 1000  # One pixel per mm.
    y, x = np.indices(view.ids.shape)
    paint = (abs(x - 272) < 20) | (abs(y - 224) < 20)
    for shift in (20, 25):
        view.rgb[:] = 60
        view.rgb[np.roll(paint, shift, axis=1)] = 220
        assert marks.displaced(view, [0, 0, 0], paint) == (shift == 25)


@pytest.mark.parametrize("size", [0, 1])
def test_close_tape_with_bright_fringe(size: int) -> None:
    view = _view(size=size)
    x = view.camera.width // 2
    view.ids[:, x - 23 : x + 24] = 2
    view.rgb[:, x - 24 : x + 25] = 220
    stripe = view.ids == 2
    assert not paint.recognizable(view.rgb, ~stripe, stripe)[:, x].any()
    np.testing.assert_array_equal(
        paint.recognizable(view.rgb, ~stripe, stripe, measured=True), stripe
    )
    view.rgb.fill(220)
    assert not paint.recognizable(
        view.rgb, ~stripe, stripe, measured=True
    ).any()


def test_junction_shift_and_occlusion(venue: Venue) -> None:
    _, xyz = venue.survey.anchors["halfway_1"]
    view = _view(*xyz[:2])
    view.ids[211:237] = 2
    view.ids[224:, 259:285] = 2
    view.rgb[view.ids == 2] = 220
    assert _decision(venue, view, "halfway_1")["keypoints"][0][-1] == 2
    view.rgb[:] = np.roll(view.rgb, 20, axis=1)
    assert _decision(venue, view, "halfway_1")["reason"] == "displaced_tape"
    view.rgb[:] = np.roll(view.rgb, -20, axis=1)
    # Enough of each arm survives for adaptive recovery, but a solid
    # occluder hides most of the stem beyond the crossing.
    view.ids[260:] = 3
    assert Landmarks(view, marks.pitch(venue)).ridge("halfway_1", adaptive=True)
    assert _decision(venue, view, "halfway_1")["reason"] == HIDDEN
    # Faint paint on a different arm triggers the adaptive retry.
    view.rgb[:, :238] = 60
    assert _decision(venue, view, "halfway_1")["reason"] == HIDDEN


def test_cropped_upright_uses_only_visible_shaft(venue: Venue) -> None:
    view = _view()
    view.ids[40:, 10:28] = 3
    post = _decision(venue, view, "post_1_1")
    assert post["supervision"] == "positive"
    assert post["bbox"] == [10, 40, 28, 448]
    assert post["keypoints"] == [[0, 0, 0]]
    view.ids[:420] = 1
    assert _decision(venue, view, "post_1_1")["supervision"] == "ignore"


def test_hidden_base_retains_partial_post(venue: Venue) -> None:
    _, xyz = venue.survey.anchors["post_1_1"]
    view = _view(*xyz[:2])
    view.ids[203:206, 262:266] = 3
    post = _decision(venue, view, "post_1_1")
    assert post["supervision"] == "positive"
    assert post["visible_bbox"] == [262, 203, 266, 206]
    assert post["keypoints"][0][-1] == 1


def test_sphere_margin_and_clipped_stride(venue: Venue) -> None:
    spheres = (
        Ignore(class_name="Ball", center=(0, 0, 0), radius=0.1),
        Ignore(class_name="Robot", center=(0.5, 0, 0), radius=0.001),
        Ignore(class_name="Ball", center=(0, 0, 2), radius=0.1),
    )
    venue = replace(
        venue, manifest=venue.manifest.model_copy(update={"ignore": spheres})
    )
    for size, (w, h, _) in enumerate(VIEWS):
        ball, robot = marks.ignores(venue, _view(size=size))
        assert ball["class"] == "Ball" and robot["class"] == "Robot"
        r = 0.1 + 1.5 / w
        delta = int(np.ceil(w * r / (1 - r)))
        assert ball["bbox"] == [
            w // 2 - delta,
            h // 2 - delta,
            w // 2 + delta,
            h // 2 + delta,
        ]
        assert robot["bbox"][0] == w - int(np.ceil(9 * w / 544))
        assert robot["bbox"][2] == w


def test_doubtful_stretch_requires_resolved_tape(venue: Venue) -> None:
    venue.survey.doubts["middle"] = np.array([[0, -0.2, 0.01], [0, 0.2, 0.01]])
    day = venue.manifest.appearances["day"]
    west, main = day.volumes
    main = main.model_copy(update={"doubts": ("middle",)})
    venue.manifest.appearances["day"] = day.model_copy(
        update={"volumes": (west, main)}
    )
    pose = CameraPose((0, 0, 1), (0, 1, 0, 0), 42, -1)
    assert review.avoid(venue, "day", pose)
    assert not review.avoid(venue, "night", pose)
    assert not review.avoid(venue, "day", replace(pose, position=(2, 0, 1)))
    # The trace sits within 25 mm, halfway between successive ribbon samples.
    trace = np.array([[0.024, 0.9125, 0.016], [0.024, 1.1125, 0.018]])
    venue.survey.doubts["middle"] = trace
    above = replace(pose, position=(0, 1, 1))
    assert review.avoid(venue, "day", above)
    trace[:, 0] = 0.026
    assert not review.avoid(venue, "day", above)
    trace[:, 0] = 0
    ribbon = venue.survey.ribbons["center_line"]
    ribbon[:, :, 0] *= 0.01
    assert not review.avoid(venue, "day", above)


def test_extra_arm_needs_an_alternative_class(venue: Venue) -> None:
    survey = venue.survey
    tip = survey.ribbons["center_line"][-1]
    survey.ribbons["extension"] = np.stack((tip, np.add(tip, [0, 0.3, 0])))
    with pytest.raises(ValueError, match=r"halfway_1.*XSpot"):
        marks.check_crossings(survey.anchors, survey.ribbons, {})
    marks.check_crossings(
        survey.anchors, survey.ribbons, {"halfway_1": "XSpot"}
    )


def _break_sideline(root: Path, manifest: dict) -> None:
    with np.load(root / "survey.npz") as archive:
        survey = dict(archive)
    line = survey.pop("line.sideline_1")
    mid = len(line) // 2
    survey["line.left"] = line[: mid + 1]
    survey["line.right"] = line[mid + 8 :]
    np.savez(root / "survey.npz", **survey)
    index(root, manifest)
    with pytest.raises(ValueError, match=r"halfway_1.*LSpot"):
        load_venue(load_assets(root)[0].__getitem__, "test")
    manifest["ignore_crossings"] = {"halfway_1": "LSpot"}


def _check_alternatives(objects: dict, base: Path, frame_name: str) -> None:
    pair = [
        a for a in objects["objects"] if a.get("reason") == "incomplete_marking"
    ]
    assert {a["class"] for a in pair} == {"LSpot", "TSpot"}
    assert all(a["supervision"] == "ignore" for a in pair)
    assert pair[0]["id"] != pair[1]["id"]
    assert pair[0]["bbox"] == pair[1]["bbox"]
    path = base / f"yolo/ignore/train/{frame_name}.txt"
    rows = [line.split(maxsplit=1) for line in path.read_text().splitlines()]
    assert {k for k, _ in rows} == {"2", "5"}
    assert rows[0][1] == rows[1][1]


@pytest.mark.parametrize("broken", [False, True])
def test_writer_releases_only_targets(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, broken: bool
) -> None:
    root = tmp_path / "private"
    # A locally indexed survey can live under the shipped library.
    module = import_module("robocup_synth.labels.release")
    monkeypatch.setattr(module, "SHIPPED", tmp_path)
    write_pitch(root)
    manifest = yaml.safe_load((root / "venue.yaml").read_text())
    if broken:
        _break_sideline(root, manifest)
    manifest["field"]["mark_shape"] = "disc"
    manifest["ignore"] = [
        {"class_name": "Ball", "center": [0.3, 0.3, 0.05], "radius": 0.1}
    ]
    index(root, manifest)
    assets, digest = load_assets(root)
    spec = Captured("test", "day", "small")
    allocation = Allocation("sample", spec, 1, 3, ("classic",))
    inputs = Inputs((allocation,), assets, digest)
    _, venue = inputs.captures["sample"]
    assert cached_venue(assets.__getitem__, "test") is venue
    # Change just one post and lean it so its bounding box is too wide.
    vertices = venue.survey.solids["post_1_1"].vertices
    vertices[:, :2] = (
        vertices.mean(0)[:2]
        + np.sign(vertices[:, :2] - vertices.mean(0)[:2]) * 0.0425
    )
    vertices[:, 2] = np.where(vertices[:, 2] > 1, 1.58, 0.02)
    vertices[:, 0] += 0.03 * vertices[:, 2]
    frame = next(frames(allocation))
    y = venue.survey.anchors["halfway_1"][1][1] if broken else 0
    pose = CameraPose((0, y, 1), (0, 1, 0, 0), 42, -1)
    scene = Scene(frame, pose, (), (), (), None, None)
    layout = Layout(
        (scene,),
        venue.manifest.field,
        (),
        capture=venue.select("day", pose.position),
    )
    prepared = PreparedScene(
        layout, np.empty((1, 0, 4, 4)), np.empty((1, 0), bool), ()
    )
    folder = tmp_path / "frames" / frame.name
    exposure = {"focal_544": 216, "ball_blur": 0, "foot_blur": 0}
    surface = venue.survey.paint()
    for i, (w, h, _) in enumerate(VIEWS):
        camera = observer.camera(pose, w, h)
        view = replace(_view(size=i), camera=camera)
        if broken:
            view.depth.fill(1 - venue.survey.anchors["halfway_1"][1][2])
        uv, _ = camera.project(surface.vertices)
        for tri in uv[surface.faces]:
            cv2.fillConvexPoly(view.ids, tri.astype("i"), 2)
        view.rgb[view.ids == 2] = 220
        write_view(folder, prepared, 0, view, exposure, assets.__getitem__)
    (folder / "checksums.json").write_text(
        json.dumps(checkpoint(folder, frame, digest))
    )
    monkeypatch.setattr(population, "verify", lambda *_, **_kw: (scene,))
    destination = tmp_path / "export"
    (root / "CREDITS.md").write_text("Example survey credit")
    release(tmp_path, destination, inputs)
    for w, h, _ in VIEWS:
        base = destination / f"{w}x{h}"
        row = json.loads((base / "manifest.jsonl").read_text())
        assert len(row["field_features"]["ideal"]) == len(venue.survey.anchors)
        posts = {p["id"]: p for p in row["objects"]["goal_posts"]}
        assert posts["post_1_1"]["diameter"] == pytest.approx(0.085)
        assert posts["post_1_1"]["height"] == pytest.approx(1.56)
        assert posts["post_-1_1"]["diameter"] == pytest.approx(0.1)
        model = row["field_model"]
        assert model["dimensions"]["mark_shape"] == "disc"
        assert "dimensions" in model["nominal_fields"]
        assert model["mark_shape"] == "cross"
        assert {m["id"]: m["shape"] for m in model["marks"]} == {
            "penalty_-1": "cross",
            "penalty_1": "cross",
            "center": "strip",
        }
        assert '"edges"' not in json.dumps(model)
        lines = (
            base / "yolo/field_lines/polylines/train" / (frame.name + ".json")
        )
        assert '"edges"' not in lines.read_text()
        assert any(
            p["geometry_kind"] == "ribbon"
            for p in json.loads(lines.read_text())["polylines"]
        )
        objects = json.loads((base / row["targets"]["objects"]).read_text())
        if broken:
            _check_alternatives(objects, base, frame.name)
            continue
        (ball,) = [a for a in objects["objects"] if a["class"] == "Ball"]
        assert ball["supervision"] == "ignore" and ball["instance_id"] == 0
        assert (
            (base / f"yolo/ignore/train/{frame.name}.txt")
            .read_text()
            .startswith("0 ")
        )
        assert not json.loads((base / "assets.json").read_text())
        assert "Example survey credit" in (base / "CREDITS.md").read_text()
    (folder / "1280x1088/record.json").write_text("{}")
    with pytest.raises(ValueError, match="Damaged checkpoint"):
        verify_checkpoint(folder, frame, digest)


def test_dense_survey_arm(venue: Venue) -> None:
    model = marks.pitch(venue)
    view = _view(size=1)
    view.ids[512:576, 640:] = 2
    view.ids[:544, 608:672] = 2
    paint = view.ids == 2
    view.rgb[paint] = 220
    pairs = np.zeros((65536, 2, 3))
    pairs[:, :, 0] = np.linspace(0, 0.4, len(pairs))[:, None]
    pairs[:, :, 1] = [-0.025, 0.025]
    lines = [
        {"kind": "ribbon", "edges": pairs},
        {"kind": "ribbon", "edges": pairs[:, :, [1, 0, 2]]},
    ]
    point = {"position": [0, 0, 0], "class_name": "LSpot"}
    model.lines[:] = lines
    assert marks.continuous(view, ~paint, paint, model, point)
