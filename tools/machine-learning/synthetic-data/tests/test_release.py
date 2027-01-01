"""Portable supervision derived from sharp evidence."""

import json
from pathlib import Path

import cv2
import numpy as np
import pytest
import trimesh
import yaml
from robocup_synth import population
from robocup_synth.assets import Asset
from robocup_synth.camera import Camera
from robocup_synth.fields import FIELDS
from robocup_synth.inputs import Inputs
from robocup_synth.labels import View, lines, release, targets, validate
from robocup_synth.labels.release import _notices
from robocup_synth.labels.robots import ground_point
from robocup_synth.labels.validate import (
    _decisions,
    _isolation,
    _siblings,
    checksums,
)
from robocup_synth.labels.write import check_image, write_view
from robocup_synth.plan import RejectedView, checkpoint
from robocup_synth.prepared import Instance, Layout, PreparedScene
from robocup_synth.recipe import Allocation
from robocup_synth.records import VIEWS, Ball, CameraPose, Part, Scene
from robocup_synth.scene import field, observer
from robocup_synth.scene.schedule import frames


def test_stroke_split_at_the_net_and_padded_only_when_supported() -> None:
    table: dict = {
        "1": ["turf", "field", None],
        "2": ["line_paint", "field", None],
        "3": ["goal_net", "nets", None],
        "4": ["robot", "r", "Trunk"],
        "5": ["robot", "r", "Trunk"],
        "6": ["line_paint", "neighbour_0/field", None],
    }
    parts = {int(i): Part("", "", *v) for i, v in table.items()}
    ids = np.ones((100, 544), np.uint16)
    ids[50] = 2
    ids[50, 270:275] = 3
    ids[90, :5] = 4
    ids[91, :8] = 5
    ids[10, 5:55] = 6
    semantic, instances, info, torso = targets.masks(ids, table)
    assert instances[50, 270] == 1
    assert instances[90, 0] == instances[91, 0] == 2
    assert instances[10, 10] == 0
    assert torso == {"r": 13} and info[1]["pixels"] == 13
    luma = np.full(ids.shape, 70, np.uint8)
    luma[50, :270] = 225
    k = np.array([[100.0, 0, 272], [0, 100, 50], [0, 0, 1]])
    transform = np.eye(4)
    transform[2, 3] = 0.999
    camera = Camera(544, 100, 0.03, 100, transform, k)
    view = View(
        camera,
        np.repeat(luma[..., None], 3, axis=2),
        np.ones(ids.shape),
        ids,
        parts,
    )
    stroke = {
        "id": "center_line",
        "kind": "segment",
        "start": [-2, 0],
        "end": [2, 0],
    }
    frame = {
        "id": "x",
        "split": "val",
        "family": "pass",
        "scene_seed": 1,
        "condition_id": 1,
        "venue": "stadium",
        "image": "x.png",
        "camera": {
            "K": k.tolist(),
            "field_from_camera": np.linalg.inv(transform).tolist(),
            "width": 544,
            "height": 100,
            "near": 0.03,
            "far": 100,
        },
        "segment_classes": targets.SEMANTIC,
        "field_model": {"lines": [stroke], "line_width": 0.01},
    }
    target = lines.target(frame, view, semantic, luma)
    left, right = target["polylines"]
    assert left["end_reason"] == right["start_reason"] == "occlusion"
    assert left["points"][0]["uv"] == [72, 50]
    assert (
        left["supported_length_px"] > 190 and not right["supported_length_px"]
    )
    raw, wide, ignore = lines.rows(target)
    assert len(ignore) == 1 and len(ignore[0].split()) == 20
    assert raw[1] == wide[1]
    assert float(raw[0].split()[4]) == 0.01
    assert float(wide[0].split()[4]) == 0.04
    assert raw[0].split()[5:] == wide[0].split()[5:]


def captures(root: Path) -> Scene:
    slot = next(frames(Allocation("match", "stadium", 1, 3, ("classic",))))
    pose = CameraPose((0, 0, 2), (0, 1, 0, 0), 42, -1)
    ball = Ball("classic", (0.55, 0.28, 0.075), (1, 0, 0, 0), 0.075, (0, 0, 0))
    root.mkdir(exist_ok=True)
    mesh = trimesh.creation.icosphere(subdivisions=2)
    path = root / "classic.glb"
    mesh.export(path)
    assets = {"classic": Asset("classic", "ball", path, "abc", "test", {})}
    scene = Scene(slot, pose, (), (), (), ball, None)
    pitch = FIELDS["small"]
    landmarks, _ = field.markings(pitch)
    parts = [
        Part("ground", "", "turf", "field", None),
        Part("markings", "", "line_paint", "field", None),
    ]
    triangles = [field.ground(pitch), field.paint(pitch)]
    for p in landmarks:
        if p["class_name"] == "GoalPost":
            parts.append(Part(p["id"], "", "goal_post", p["id"], "post"))
            triangles.append(field.spot(pitch) + p["position"])
    parts.append(Part("ball", "", "ball", "ball", None))
    triangles.append(mesh.triangles * ball.radius + ball.position)
    instances = tuple(Instance(p, None, i) for i, p in enumerate(parts))
    prepared = PreparedScene(
        Layout((scene,), pitch, instances),
        np.tile(np.eye(4), (1, len(parts), 1, 1)),
        np.ones((1, len(parts)), bool),
        tuple(triangles),
    )
    for w, h, _ in VIEWS:
        camera = observer.camera(pose, w, h)
        ids = np.ones((h, w), np.uint16)
        uv, _ = camera.project(triangles[1])
        for tri in uv:
            cv2.fillConvexPoly(ids, tri.astype(np.int32), 2)
        rgb = np.full((h, w, 3), [50, 100, 70], np.uint8)
        rgb[ids == 2] = 220
        ys, xs = np.indices(ids.shape)
        rays = camera.rays(np.stack([xs, ys], axis=-1) + 0.5)
        z = np.where(ids == 2, 1.9991, 2.0) / -(
            rays @ camera.world_to_camera[:3, 2]
        )
        center = camera.optical(np.asarray(ball.position))
        a = np.sum(rays**2, axis=2)
        b = rays @ center
        d = b**2 - a * (center @ center - ball.radius**2)
        hit = d > 0
        z[hit] = (b[hit] - np.sqrt(d[hit])) / a[hit]
        ids[hit] = len(parts)
        rgb[hit] = [220, 100, 40]
        view = View(camera, rgb, z, ids, dict(enumerate(parts, 1)))
        write_view(
            root / slot.name,
            prepared,
            0,
            view,
            {"focal_544": 216, "ball_blur": 0, "foot_blur": 0},
            assets.__getitem__,
        )
    return scene


def test_paired_evidence(tmp_path: Path) -> None:
    scene = captures(tmp_path)
    root = tmp_path / scene.frame.name
    assert len(checkpoint(root, scene.frame, "id")["files"]) == 8
    folder = root / "544x448"
    data = json.loads((folder / "record.json").read_bytes())
    assert len(data["annotations"]) + len(data["rejected"]) == 32
    assert data["ball_coverage"]["labelled"]
    rgb = cv2.imread(str(folder / "rgb.png"))
    assert rgb is not None and rgb[0, 0].tolist() == [70, 100, 50]
    depth = cv2.imread(str(folder / "depth.png"), -1)
    assert depth is not None and depth.min() > 1750 and depth.max() < 2200


def test_failed_capture_is_recoverable() -> None:
    camera = observer.camera(
        CameraPose((0, 0, 2), (0, 1, 0, 0), 42, -1), 544, 448
    )
    rgb = np.zeros((448, 544, 3), np.uint8)
    view = View(
        camera,
        rgb,
        np.ones(rgb.shape[:2]),
        np.ones(rgb.shape[:2], np.uint16),
        {1: Part("ground", "", "turf", "field", None)},
    )
    with pytest.raises(RejectedView, match="flat"):
        check_image(view, "frame")
    rgb[:] = 255
    rgb[0, :100] = 0
    with pytest.raises(RejectedView, match="clipped"):
        check_image(view, "frame")
    rgb[::2] = 100
    view.depth[40, 50] = np.nan
    with pytest.raises(RejectedView, match="depth"):
        check_image(view, "frame")
    view.depth[:] = 1
    view.ids[:] = 0
    with pytest.raises(RejectedView, match="empty"):
        check_image(view, "frame")


def _raw(tmp: Path, monkeypatch: pytest.MonkeyPatch) -> tuple[Scene, Inputs]:
    scene = captures(tmp / "frames")
    folder = tmp / "frames" / scene.frame.name
    (folder / "checksums.json").write_text(
        json.dumps(checkpoint(folder, scene.frame, "id"))
    )
    monkeypatch.setattr(population, "verify", lambda *_, **_kw: (scene,))
    return scene, Inputs((), {}, "test")


def _rehash(root: Path) -> None:
    path = root / "SHA256SUMS"
    path.chmod(0o644)
    path.write_text("".join(checksums(root)))


@pytest.mark.parametrize("hardlink", [False, True])
def test_relocated_release(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, *, hardlink: bool
) -> None:
    scene, inputs = _raw(tmp_path, monkeypatch)
    dest = tmp_path / "release"
    release(tmp_path, dest, inputs, hardlink=hardlink, workers=2)
    with pytest.raises(FileExistsError):
        release(tmp_path, dest, inputs)
    relocated = dest.rename(tmp_path / "moved")
    validate(relocated, workers=2)
    root = relocated / "544x448"
    row = json.loads((root / "manifest.jsonl").read_bytes())
    goal = yaml.safe_load((root / "yolo/goal_pose/data.yaml").read_text())
    assert goal["names"] == {0: "Goal"}
    assert goal["kpt_shape"] == [4, 3]
    assert goal["kpt_names"][0] == [
        "left_base",
        "left_top",
        "right_top",
        "right_base",
    ]
    assert goal["flip_idx"] == [3, 2, 1, 0]
    pose_tree = root / "yolo/robot_pose"
    config = yaml.safe_load((pose_tree / "data.yaml").read_text())
    assert config["kpt_shape"] == [18, 3]
    assert config["kpt_names"][0][14:] == [
        "right_heel",
        "right_toe",
        "left_heel",
        "left_toe",
    ]
    assert config["flip_idx"][14:] == [16, 17, 14, 15]
    original = tmp_path / "frames" / scene.frame.name / "544x448/rgb.png"
    assert (root / row["image"]).samefile(original) == hardlink
    assert (root / "yolo" / row["image"]).samefile(root / row["image"])
    assert not any(p.stat().st_mode & 0o222 for p in relocated.rglob("*"))
    assert (
        json.loads((root / "release.json").read_bytes())["ball_coverage"][
            "544x448"
        ]["labelled"]
        == 1
    )
    record = root / "manifest.jsonl"
    record.chmod(0o644)
    if hardlink:
        row["scene_seed"] += 1
        reason = "Different scenes"
    else:
        point = next(
            a for a in row["field_features"]["decisions"] if a.get("keypoints")
        )
        point["keypoints"][0][0] += 1
        reason = "Landmark projection"
    record.write_text(json.dumps(row) + "\n")
    with pytest.raises(ValueError, match="Checksum mismatch"):
        validate(relocated)
    _rehash(root)
    with pytest.raises(ValueError, match=reason):
        validate(relocated)


def test_failed_second_view_publishes_neither(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    scene, inputs = _raw(tmp_path, monkeypatch)
    path = tmp_path / "frames" / scene.frame.name / "1280x1088/record.json"
    path.write_text('{"scene": {}}')
    dest = tmp_path / "dataset"
    with pytest.raises(ValueError, match="Frame or projection differs"):
        release(tmp_path, dest, inputs, hardlink=True)
    assert not dest.exists() and not list(tmp_path.glob(".release-*"))


def test_extra_asset_requires_credit(tmp_path: Path) -> None:
    scene = captures(tmp_path)
    folder = tmp_path / "extra"
    folder.mkdir()
    (folder / "manifest.tsv").touch()
    name = "classic"
    asset = Asset(name, "ball", folder / "ball.glb", "abc", "external", {})
    inputs = Inputs((), {name: asset}, "test")
    with pytest.raises(ValueError, match=r"Missing CREDITS.md"):
        _notices(tmp_path, inputs, [scene])
    (folder / "CREDITS.md").write_text("Example ball attribution")
    _notices(tmp_path, inputs, [scene])
    notice = (tmp_path / "CREDITS.md").read_text()
    assert "Example ball attribution" in notice
    assert "assets/manifest.tsv" not in notice
    assert "observer.npz" in notice and "catalog.npz" in notice
    assert "pose-export/" not in notice and "[GPL-3.0-only](COPYING)" in notice
    assert str(tmp_path) not in (tmp_path / "assets.json").read_text()


def _draw(seed: int, split: str, **actors: object) -> dict:
    return {
        "split": split,
        "condition_id": seed,
        "conditions": {"seed": seed},
        "scene_seed": seed,
        "camera": {"field_from_camera": [seed]},
        "field_model": {"dimensions": {}},
        "ball_coverage": {},
        "objects": {
            "robots": [],
            "people": [],
            "border_objects": [],
            "observer": None,
            "ball": None,
            **actors,
        },
    }


@pytest.mark.parametrize(
    "shared", ["scene_seed", "conditions", "camera", "episode", "motion"]
)
def test_split_leakage(shared: str) -> None:
    episodes = {}
    first = _draw(1, "train")
    second = _draw(2, "val")
    if shared in {"episode", "motion"}:
        for i, draw in enumerate((first, second)):
            draw["objects"]["robots"] = [
                {
                    "episode": 0 if shared == "episode" else i,
                    "joints": [i if shared == "episode" else 0] * 22,
                    "link_poses": {},
                }
            ]
    else:
        second[shared] = first[shared]
        second["condition_id"] = second["conditions"]["seed"]
    _isolation(first, episodes, {})
    with pytest.raises(ValueError, match="Split leakage"):
        _isolation(second, episodes, {})


def test_rehashed_wrong_stroke_or_ball_depth_fails(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _, inputs = _raw(tmp_path, monkeypatch)
    dest = tmp_path / "dataset"
    release(tmp_path, dest, inputs)
    root = dest / "544x448"
    frame = json.loads((root / "manifest.jsonl").read_bytes())
    stroke = next((root / "yolo/field_lines/labels").rglob("*.txt"))
    original = stroke.read_text()
    stroke.chmod(0o644)
    for column, reason in ((1, "Box mismatch"), (5, "Stroke points")):
        stroke.write_text(original.replace(original.split()[column], "0.5", 1))
        _rehash(root)
        with pytest.raises(ValueError, match=reason):
            validate(dest)
    stroke.write_text(original)
    path = root / frame["depth"]
    depth = cv2.imread(str(path), -1)
    semantic = cv2.imread(str(root / frame["targets"]["semantic"]), -1)
    assert depth is not None and semantic is not None
    depth[semantic == targets.SEMANTIC.index("ball")] = 2000
    path.chmod(0o644)
    assert cv2.imwrite(str(path), depth)
    _rehash(root)
    with pytest.raises(ValueError, match="Ball depth"):
        validate(dest)


def test_mirrored_observers_and_measurement_blocks_stay_together() -> None:
    episodes = {}
    observer = {"pose_id": "4", "episode": 10, "joints": [0] * 22}
    _isolation(_draw(1, "train", observer=observer), episodes, {})
    for other in (
        {"pose_id": "4-mirror", "episode": 11},
        {"pose_id": "6", "episode": 10},
    ):
        with pytest.raises(ValueError, match="Split leakage"):
            _isolation(
                _draw(3, "test", observer={**other, "joints": [1] * 22}),
                episodes,
                {},
            )


def test_shoe_siblings_need_matching_camera_and_split() -> None:
    shoe = {
        "source_id": "positive",
        "source_seed": 1,
        "person_id": "person",
        "footwear": "sneaker",
        "foot_m": [1, 2, 0],
        "ball_present": True,
    }
    draw = _draw(1, "train", people=[{"id": "person", "position": [1, 2, 0]}])
    actors = draw["objects"]
    positive = {
        **draw,
        "id": "positive",
        "objects": {**actors, "ball": {"position": [1, 2, 0.1]}},
        "ball_coverage": {"shoe_pair": shoe},
        "camera_pose": {"sensor_seed": 1},
    }
    negative = {
        **positive,
        "id": "negative",
        "scene_seed": 2,
        "objects": {**actors, "ball": None},
        "ball_coverage": {"shoe_pair": {**shoe, "ball_present": False}},
    }
    pairs = {"positive": []}
    _isolation(positive, {}, pairs)
    with pytest.raises(ValueError, match="Shoe siblings"):
        _siblings(pairs)
    _isolation(negative, {}, pairs)
    _siblings(pairs)
    for change in ({"split": "val"}, {"camera_pose": {"sensor_seed": 2}}):
        pairs["positive"].pop()
        _isolation({**negative, **change}, {}, pairs)
        with pytest.raises(ValueError, match="Shoe siblings"):
            _siblings(pairs)


def test_failed_publication_keeps_captures_read_only(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    _, inputs = _raw(tmp_path, monkeypatch)

    def fail_rename(_source: Path, target: Path) -> None:
        raise FileExistsError(target)

    monkeypatch.setattr(Path, "rename", fail_rename)
    with pytest.raises(FileExistsError):
        release(tmp_path, tmp_path / "dataset", inputs, hardlink=True)
    assert not list(tmp_path.glob(".release-*"))
    assert not any(p.stat().st_mode & 0o222 for p in tmp_path.rglob("*.png"))


def test_open_sky_is_valid_only_for_stadium_backgrounds() -> None:
    camera = observer.camera(
        CameraPose((0, 0, 1), (1, 0, 0, 0), 42, -1), 544, 448
    )
    rgb = np.full((448, 544, 3), 180, np.uint8)
    rgb[::2] = 160
    view = View(
        camera,
        rgb,
        np.full(rgb.shape[:2], camera.far, np.float32),
        np.zeros(rgb.shape[:2], np.uint16),
        {1: Part("ground", "", "turf", "field", None)},
    )
    with pytest.raises(RejectedView, match="empty"):
        check_image(view, "frame")
    check_image(view, "frame", stadium_background=True)
    view.depth[0, 0] = 1.0
    with pytest.raises(RejectedView, match="empty"):
        check_image(view, "frame", stadium_background=True)
    view.depth[:] = camera.far
    camera.world_to_camera[1:3] *= -1
    with pytest.raises(RejectedView, match="empty"):
        check_image(view, "frame", stadium_background=True)
    camera.world_to_camera[1:3] *= -1
    rgb[:] = 0
    with pytest.raises(RejectedView, match="flat"):
        check_image(view, "frame", stadium_background=True)


def test_long_stroke_keeps_contrast_across_map_boundaries() -> None:
    luma = np.zeros((12, 1280), np.uint8)
    luma[6] = 150
    points = [
        {"uv": [float(x), 6], "width_px": 2, "paint_supported": True}
        for x in np.linspace(0, 1279, 65535)
    ]
    evidence = lines._evidence(points, luma, np.ones_like(luma))
    assert evidence["supported_length_px"] == 1279
    assert all(point["luma_contrast"] == 150 for point in points)


def test_dark_limb_alone_is_not_a_missing_robot() -> None:
    camera = observer.camera(
        CameraPose((0, 0, 2), (0, 1, 0, 0), 42, -1), 544, 448
    )
    rgb = np.full((448, 544, 3), 100, np.uint8)
    ids = np.ones(rgb.shape[:2], np.uint16)
    ids[:40, :40] = 2
    rgb[ids == 2] = 0
    view = View(
        camera,
        rgb,
        np.ones(ids.shape),
        ids,
        {
            1: Part("ground", "", "turf", "field", None),
            2: Part("robot", "foot", "robot", "r", "foot"),
            3: Part("robot", "Trunk", "robot", "r", "Trunk"),
        },
    )
    check_image(view, "frame")
    ids[:20, :40] = 3
    with pytest.raises(RejectedView, match="missing material"):
        check_image(View(camera, rgb, view.depth, ids, view.parts), "frame")


def _stride() -> dict:
    # The right shoe leads by 30 cm. The left points along positive Y.
    return {
        "Trunk": [0.1, 0, 0.5, 1, 0, 0, 0],
        "right_foot_link": [0.3, -0.1, 0.02, 1, 0, 0, 0],
        "left_foot_link": [0, 0.1, 0.06, 0.5**0.5, 0, 0, 0.5**0.5],
    }


def test_upright_ground_point_between_shoes() -> None:
    mid = (0.109 - 0.056) / 2
    assert ground_point("K1", _stride()) == pytest.approx(
        [(0.3 + mid) / 2, mid / 2, 0]
    )


def test_lying_ground_point_between_shoes() -> None:
    links = _stride()
    links["Trunk"] = [0.1, 0, 0.2, 0.5**0.5, 0, 0.5**0.5, 0]
    # Both soles face forward with their local Z axes along world X.
    for name in ("left_foot_link", "right_foot_link"):
        links[name][3:] = links["Trunk"][3:]
    assert ground_point("K1", links) == pytest.approx([0.15 - 0.021, 0, 0])


def test_wrong_robot_ground_point_fails_validation() -> None:
    robot = {
        "id": "r",
        "type": "K1",
        "link_poses": _stride(),
        "base": {"position": [0.1, 0, 0.5]},
    }
    mark = {
        "id": "m",
        "class_name": "LSpot",
        "position": [0, 0, 0],
        "supervision": "none",
    }
    frame = {
        "id": "stride",
        "objects": {"robots": [robot], "ball": None},
        "field_features": {"ideal": [mark], "decisions": [mark]},
        "camera": {"field_from_camera": np.eye(4).tolist()},
    }
    objects = [
        {
            "id": "m",
            "class": "LSpot",
            "supervision": "none",
            "field_xyz_m": [0, 0, 0],
            "camera_xyz_m": [0, 0, 0],
            "range_m": 0,
            "ground_range_m": 0,
        },
        {
            "id": "r",
            "class": "Robot",
            "anchor": "robot_ground",
            "field_xyz_m": [0.1, 0, 0],
            "camera_xyz_m": [0.1, 0, 0],
            "range_m": 0.1,
            "ground_range_m": 0.1,
        },
    ]
    with pytest.raises(ValueError, match="Metric anchor: r"):
        _decisions(frame, objects)
