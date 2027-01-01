"""Frame geometry, recognition and the separate Goal pose row."""

from pathlib import Path

import cv2
import numpy as np
import pytest
import trimesh
from robocup_synth.camera import Camera
from robocup_synth.fields import FIELDS
from robocup_synth.labels import View, goals, training
from robocup_synth.labels.validate import _poses
from robocup_synth.labels.write import camera_data
from robocup_synth.prepared import Instance, Layout, PreparedScene
from robocup_synth.recipe import Allocation
from robocup_synth.records import VIEWS, CameraPose, Part, Scene
from robocup_synth.scene import observer
from robocup_synth.scene.schedule import frames


def example(
    end: int = 1,
    size: int = 0,
    *,
    rear: bool = False,
    crop: int = 4,
    neighbour: bool = False,
    distance: float = 4,
) -> tuple[View, PreparedScene, dict]:
    field = FIELDS["small"]
    slot = next(frames(Allocation("match", "stadium", 1, 3, ("classic",))))
    pose = CameraPose((0, 0, 0), (1, 0, 0, 0), 0, 0)
    scene = Scene(
        slot, pose, (), (), (), None, None, ((0, 0),) if neighbour else ()
    )
    w, h, _ = VIEWS[size]
    k = observer.camera(pose, w, h).intrinsics.copy()
    if crop < 4:
        k[0, 2] = w
    if crop == 1:
        k[1, 2] = 0
    direction = -end if rear else end
    x = 4 * end
    matrix = np.array(
        [
            [0, -direction, 0, 0],
            [0, 0, -1, 0.6],
            [direction, 0, 0, distance - direction * x],
            [0, 0, 0, 1],
        ]
    )
    camera = Camera(w, h, 0.03, 100, matrix, k)
    ids = np.zeros((h, w), np.uint16)
    prefix = "neighbour/0/" if neighbour else ""
    top = field.goal_height + field.post_diameter / 2
    bases, parts, meshes = [], [], []
    for side in (end, -end):
        name = f"post_{end}_{side}"
        bases.append(
            {"id": name, "class_name": "GoalPost", "position": [x, side, 0]}
        )
        parts.append(Part(prefix + name, "", "goal_post", name, "post"))
        meshes.append(
            trimesh.creation.box([0.1, 0.1, top]).triangles
            + np.array([x, side, top / 2])
        )
    parts.append(
        Part(
            f"{prefix}crossbar_{end}",
            "",
            "goal_post",
            f"goal_{end}",
            "crossbar",
        )
    )
    meshes.append(
        trimesh.creation.box([0.1, 2.1, 0.1]).triangles + np.array([x, 0, top])
    )
    for i, mesh in enumerate(meshes, 1):
        uv, _ = camera.project(mesh)
        cv2.fillConvexPoly(
            ids, cv2.convexHull(uv.reshape(-1, 2).astype("i")), i
        )
    instances = tuple(
        Instance(p, Path("frame.glb"), i) for i, p in enumerate(parts)
    )
    prepared = PreparedScene(
        Layout((scene,), field, instances),
        np.tile(np.eye(4), (1, 3, 1, 1)),
        np.ones((1, 3), bool),
        tuple(meshes),
    )
    parts.extend(
        [
            Part("nets", "", "goal_net", "nets", None),
            Part("player", "", "robot", "player", "head"),
        ]
    )
    view = View(
        camera,
        np.zeros((h, w, 3), np.uint8),
        np.full((h, w), float(distance)),
        ids,
        dict(enumerate(parts, 1)),
    )
    record = {
        "ideal_field_landmarks": bases,
        "annotations": bases,
        "actor_ignores": [],
        "rejected": [],
        "exposure": {},
    }
    return view, prepared, record


@pytest.mark.parametrize("end", [-1, 1])
@pytest.mark.parametrize("size", [0, 1])
@pytest.mark.parametrize("rear", [False, True])
def test_order_and_box(end: int, size: int, *, rear: bool) -> None:
    view, prepared, record = example(end, size, rear=rear)
    (goal,) = goals.label(view, prepared, 0, record)
    assert goal["supervision"] == "positive"
    left, top, right, base = goal["keypoints"]
    assert (left[0] > base[0]) == rear
    assert left[1] > top[1] == right[1] < base[1]
    assert all(v == 2 for _, _, v in goal["keypoints"])
    assert goal["world_keypoints"][0] == [4 * end, end, 0]
    assert goal["bbox"] == view.camera.bbox(np.concatenate(prepared.triangles))


@pytest.mark.parametrize("size", [0, 1])
def test_corner_cover_and_net(size: int) -> None:
    view, prepared, record = example(size=size)
    pixel, _ = view.camera.project(np.array([4, 1, 0]))
    x, y = pixel.astype(int)
    radius = round(0.04 * view.camera.intrinsics[0, 0] / 4)
    patch = np.s_[y - radius : y + radius + 1, x - radius : x + radius + 1]
    view.depth[patch] = 2
    for part, flag in ((4, 2), (5, 1)):
        view.ids[patch] = part
        (goal,) = goals.label(view, prepared, 0, record)
        assert [p[2] for p in goal["keypoints"]] == [flag, 2, 2, 2]
    record["exposure"] = {"optics": {"motion_length_px": 100}}
    assert goals.label(view, prepared, 0, record)[0]["supervision"] == "ignore"


@pytest.mark.parametrize("count", [1, 2])
def test_crop(count: int) -> None:
    view, prepared, record = example(crop=count)
    (goal,) = goals.label(view, prepared, 0, record)
    assert goal["keypoints"].count([0, 0, 0]) == 4 - count
    assert goal["supervision"] == ("positive" if count == 2 else "ignore")
    record["annotations"] = []
    assert goals.label(view, prepared, 0, record)[0]["supervision"] == "ignore"


def test_incomplete_neighbour_and_background() -> None:
    view, prepared, record = example()
    prepared.active[0, 0] = False
    record["actor_ignores"] = [
        {"class": "GoalPost", "id": "recorded_0", "bbox": [1, 2, 3, 4]}
    ]
    results = goals.label(view, prepared, 0, record)
    assert [g["reason"] for g in results] == ["recorded", "incomplete"]
    view, prepared, record = example(neighbour=True)
    assert goals.label(view, prepared, 0, record)[0]["reason"] == "neighbour"
    view, prepared, record = example(distance=40)
    assert goals.label(view, prepared, 0, record)[0]["supervision"] == "ignore"


def test_pose_order_checked_against_bases(tmp_path: Path) -> None:
    view, prepared, record = example()
    record["goals"] = goals.label(view, prepared, 0, record)
    record["annotations"] = []
    pose = record["goals"][0]
    root = tmp_path / "goal_pose"
    frame = {
        "camera": camera_data(view.camera),
        "goals": [pose],
        "objects": {
            "goal_posts": [
                {"id": a["id"], "base": a["position"]}
                for a in record["ideal_field_landmarks"]
            ]
        },
    }

    def check() -> None:
        for folder, rows in training.task_rows(view, record, [])[
            "goal_pose"
        ].items():
            (root / folder).mkdir(parents=True, exist_ok=True)
            (root / folder / "a.txt").write_text("\n".join(rows))
        _poses(root, frame, [], "a", np.array(view.ids.shape[::-1]))

    check()
    pose["keypoints"].reverse()
    pose["world_keypoints"].reverse()
    with pytest.raises(ValueError, match="Goal point order"):
        check()


def test_measured_axes_follow_post_tilt_and_bar_slope() -> None:
    base = np.array([4, 1, 0])
    post = np.array([[4, 1, 0], [4.1, 0.95, 1.6], [4.1, 1.05, 1.6]])
    bar = np.array([[4.1, 1, 1.55], [4.1, 1, 1.65], [4, -1, 1.8]])
    assert np.allclose(goals._top(base, post, bar), [4.1, 1, 1.6])
