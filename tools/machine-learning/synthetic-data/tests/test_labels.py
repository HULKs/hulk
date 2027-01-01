"""Decisions at the boundary between the rendered buffers and training."""

from dataclasses import replace
from importlib import import_module
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest
import trimesh
from robocup_synth.assets import Asset
from robocup_synth.camera import Camera
from robocup_synth.fields import FIELDS
from robocup_synth.inputs import Inputs
from robocup_synth.labels import (
    Pitch,
    RobotModel,
    View,
    annotate,
    coverage,
    paint,
    robots,
    training,
)
from robocup_synth.labels.field import bridge
from robocup_synth.recipe import Allocation
from robocup_synth.records import (
    ROBOT_FLIP,
    ROBOT_KEYPOINTS,
    Ball,
    CameraPose,
    Part,
    Robot,
    Scene,
)
from robocup_synth.render import turf
from robocup_synth.scene import rig
from robocup_synth.scene.schedule import frames
from trimesh.visual import TextureVisuals


def pinhole() -> Camera:
    transform = np.eye(4)
    transform[2, 3] = 1
    return Camera(
        100,
        100,
        0.01,
        100.0,
        transform,
        np.array([[100, 0, 50], [0, 100, 50], [0, 0, 1]]),
    )


def frame(ids: np.ndarray, parts: dict | None = None) -> View:
    if parts is None:
        parts = {
            0: Part("ground", "", "turf", "field", None),
            1: Part("markings", "", "line_paint", "field", None),
            2: Part("post_1_1", "", "goal_post", "post_1_1", "post"),
            3: Part("ball", "", "ball", "ball", None),
            4: Part("robot_0", "Trunk", "robot", "robot_0", "Trunk"),
            5: Part("jersey/robot_0", "jersey", "robot", "robot_0", "Trunk"),
            6: Part("observer/arm", "arm", "own_body", "observer", "arm"),
            7: Part(
                "neighbour/0/post_1_1",
                "",
                "goal_post",
                "neighbour_0/post_1_1",
                "post",
            ),
        }
    rgb = np.full((*ids.shape, 3), 40, np.uint8)
    rgb[ids > 0] = 210
    return View(pinhole(), rgb, np.ones(ids.shape), ids, parts)


def rectangle(x: float, y: float) -> np.ndarray:
    corners = np.array([[-x, -y, 0], [x, -y, 0], [x, y, 0], [-x, y, 0]])
    return corners[[[0, 1, 2], [0, 2, 3]]]


def pitch(kind: str = "GoalPost", *, y: float = 0) -> Pitch:
    field = replace(
        FIELDS["small"].restroke(0.04),
        post_diameter=0.08,
        mark_diameter=0.16,
        mark_shape="cross",
        mark_stroke=0.04,
    )
    lines = [
        {"kind": "segment", "start": (-0.4, 0), "end": (0.4, 0)},
        {"kind": "segment", "start": (0, -0.4), "end": (0, 0.4)},
    ]
    if kind in {"LSpot", "TSpot"}:
        lines[1]["start"] = (0, 0)
    if kind == "LSpot":
        lines[0]["start"] = (0, 0)
    meshes = {
        "center": rectangle(0.08, 0.02),
        "post_1_1": rectangle(0.04, 0.4),
        "markings": np.concatenate(
            [rectangle(0.4, 0.02), rectangle(0.02, 0.4)]
        ),
    }
    name = {"CenterSpot": "center", "GoalPost": "post_1_1"}.get(kind, "mark")
    point = {
        "id": name,
        "class_name": kind,
        "class_id": (
            "GoalPost",
            "LSpot",
            "PenaltySpot",
            "TSpot",
            "XSpot",
            "CenterSpot",
        ).index(kind),
        "position": [0, y, 0],
    }
    return Pitch(
        [point],
        field,
        lines,
        meshes,
    )


EMPTY = Scene(
    next(frames(Allocation("stadium", "stadium", 1, 1, ("match",)))),
    CameraPose((0, 0, -1), (1, 0, 0, 0), 0, 0),
    (),
    (),
    (),
    None,
    None,
)
MATCH = Ball("match", (0, 0, 0), (1, 0, 0, 0), 0.1, (0, 0, 0))


@pytest.mark.parametrize(
    "kind", ["CenterSpot", "PenaltySpot", "LSpot", "TSpot", "XSpot"]
)
def test_marks_require_rgb_support(kind: str) -> None:
    ids = np.zeros((100, 100), np.uint16)
    if kind != "PenaltySpot":
        ids[:, 48:52] = 1
    reach = 40 if kind in {"LSpot", "TSpot", "XSpot"} else 8
    ids[48:52, 50 - reach : 50 + reach] = 1
    if kind in {"LSpot", "TSpot"}:
        ids[:48] = 0
    if kind == "LSpot":
        ids[:, :48] = 0
    view = frame(ids)
    field = pitch(kind)
    good = annotate(view, field, EMPTY, {}, {}, {})
    assert good["annotations"][0]["keypoints"] == [[50, 50, 2]]
    view.rgb[48:52, 52:] = 40
    if kind == "PenaltySpot":
        view.rgb[:] = 40
    bad = annotate(view, field, EMPTY, {}, {}, {})
    assert not bad["annotations"]
    assert bad["rejected"][0]["reason"] == "unrecognizable_marking_support"
    assert bad["rejected"][0]["status"] == "unresolvable"
    _, ignore = training.rows(view, EMPTY, bad, [])
    assert ignore[0].startswith(
        str(
            {
                "LSpot": 2,
                "PenaltySpot": 3,
                "TSpot": 5,
                "XSpot": 6,
                "CenterSpot": 7,
            }[kind]
        )
        + " "
    )


@pytest.mark.parametrize("size", [100, 640])
def test_kickoff_mark_may_fill_a_large_image(size: int) -> None:
    field = replace(
        FIELDS["small"].restroke(0.04), mark_diameter=0.16, mark_shape="disc"
    )
    focal = size * 5
    camera = replace(
        pinhole(),
        width=size,
        height=size,
        intrinsics=np.array(
            [[focal, 0, size / 2], [0, focal, size / 2], [0, 0, 1]]
        ),
    )
    y, x = np.indices((size, size))
    across, along = ((v + 0.5 - size / 2) / focal for v in (x, y))
    stripe = np.abs(across) <= field.line_width / 2
    disc = np.hypot(across, along) <= field.mark_diameter / 2
    for paint_mask, expected in ((stripe | disc, True), (stripe, False)):
        ids = paint_mask.astype(int)
        view = replace(frame(ids), camera=camera)
        found = paint.kickoff(view, paint_mask, [0, 0, 0], field)
        assert found is expected


def test_occluded_arm_is_not_rescued_by_distant_ridge() -> None:
    ids = np.zeros((100, 100), np.uint16)
    ids[:, 48:52] = ids[48:52, :] = 1
    ids[45:55, 53:66] = 6
    result = annotate(frame(ids), pitch("XSpot"), EMPTY, {}, {}, {})
    assert result["rejected"][0]["reason"] == "occluded_marking_arm"


def test_masked_post_base_and_neighbour() -> None:
    ids = np.zeros((100, 100), np.uint16)
    ids[10:46, 46:54] = 2
    ids[0, 90] = 7
    view = frame(ids)
    result = annotate(
        view, pitch(), replace(EMPTY, neighbours=((0.4, 0),)), {}, {}, {}
    )
    assert result["annotations"][0]["keypoints"] == [[50, 50, 1]]
    assert result["neighbour_features"] == ["neighbour_0/post_1_1"]
    assert result["rejected"][0]["bbox"] == [90, 0, 91, 1]
    labels, ignore = training.rows(view, EMPTY, result, [])
    assert labels[0].split()[-3:] == ["0.000000000"] * 3
    assert ignore[0].endswith(" 1.000000000")


@pytest.mark.parametrize(
    ("width", "x", "y", "w", "h", "keep"),
    [
        (544, 40, 0, 10, 2, False),
        (544, 40, 0, 10, 6, False),
        (544, 40, 0, 5, 24, True),
        (1280, 40, 0, 5, 24, False),
        (1280, 40, 0, 10, 24, True),
        (1280, 40, 0, 10, 6, False),
        (544, 0, 40, 2, 16, False),
        (544, 542, 40, 2, 16, False),
        (544, 40, 40, 2, 16, True),
    ],
)
def test_post_at_picture_edge(
    width: int, x: int, y: int, w: int, h: int, *, keep: bool
) -> None:
    ids = np.zeros((100, width), np.uint16)
    ids[y : y + h, x : x + w] = 2
    view = replace(frame(ids), camera=replace(pinhole(), width=width))
    field = pitch()
    point = field.landmarks[0]
    centre = np.array([x + w / 2 - 50, y + h / 2 - 50, 0])
    point["position"] = (centre / 100).tolist()
    field.supports[point["id"]] = (rectangle(w / 2, h / 2) + centre) / 100
    result = annotate(view, field, EMPTY, {}, {}, {})
    labels, ignore = training.rows(view, EMPTY, result, [])
    assert (len(labels), len(ignore)) == ((1, 0) if keep else (0, 1))


@pytest.mark.parametrize("width", [544, 1280])
def test_edge_post_needs_a_shaft_even_with_a_sharp_outline(width: int) -> None:
    ids = np.zeros((100, width), np.uint16)
    field = pitch()
    centre = np.array([-38, 0, 0])
    field.landmarks[0]["position"] = (centre / 100).tolist()
    field.supports["post_1_1"] = (rectangle(12, 12) + centre) / 100

    def label() -> dict:
        view = replace(frame(ids), camera=replace(pinhole(), width=width))
        return annotate(view, field, EMPTY, {}, {}, {})

    # A bright wedge passes the area or contrast test at either resolution.
    ids[38:62, :24] = 2 * np.tri(24, dtype=np.uint16)
    result = label()
    assert not result["annotations"]
    (post,) = result["rejected"]
    assert post["reason"] == "unrecognizable_post"
    assert post["supervision"] == "ignore"
    assert post["bbox"] == [0, 38, 24, 62]
    assert post["keypoints"] == [[0, 0, 0]]

    # A tilted shaft has the same bounds and fewer visible pixels.
    ids.fill(0)
    for row, left in enumerate(np.linspace(0, 17, 24).astype(int)):
        ids[38 + row, left : left + 7] = 2
    assert label()["annotations"]


@pytest.mark.parametrize(("width", "left"), [(544, 0), (1280, 1236)])
def test_broad_post_cap_at_side_of_picture(width: int, left: int) -> None:
    ids = np.zeros((100, width), np.uint16)
    field = pitch()
    centre = np.array([left + 22 - 50, 0, 0])
    field.landmarks[0]["position"] = (centre / 100).tolist()
    field.supports["post_1_1"] = (rectangle(22, 30) + centre) / 100

    def label() -> dict:
        view = replace(frame(ids), camera=replace(pinhole(), width=width))
        return annotate(view, field, EMPTY, {}, {}, {})

    # More than 35 full-width rows, but less than one width of shaft.
    crop = ids[20:80, left : left + 44]
    if left:
        crop = crop[:, ::-1]
    for row in range(60):
        crop[row, : 2 * min(row + 1, 60 - row)] = 2
    crop[0, 0] = 0  # One raster row misses the edge.
    (post,) = label()["rejected"]
    assert post["reason"] == "unrecognizable_post"

    # Same row widths, but a second side emerges as the post leans in.
    for row in range(20):
        crop[row] = np.roll(crop[row], 20 - row)
    assert label()["annotations"]

    # A parallel shaft and a long taper can each run along the frame edge.
    crop[:] = 2
    assert label()["annotations"]
    crop[:, 22:] = 0
    crop[:, :22] = 2 * np.tri(60, 22, dtype=np.uint16)
    assert label()["annotations"]


@pytest.mark.parametrize(("clear", "keep"), [(10, False), (20, True)])
def test_edge_post_behind_a_limb(clear: int, *, keep: bool) -> None:
    ids = np.zeros((100, 544), np.uint16)
    ids[:30, 44:56] = 2
    ids[clear:30, 48:56] = 4
    view = replace(frame(ids), camera=replace(pinhole(), width=544))
    view.depth[ids == 4] = 0.5
    field = pitch(y=-0.25)
    field.supports["post_1_1"] = rectangle(0.06, 0.15) - [0, 0.35, 0]
    result = annotate(view, field, EMPTY, {}, {}, {})
    assert bool(result["annotations"]) == keep


@pytest.mark.parametrize("width", [544, 1280])
def test_faint_post_uses_final_rgb(width: int) -> None:
    ids = np.zeros((100, width), np.uint16)
    ids[20:50, 49:51] = 2
    view = replace(frame(ids), camera=replace(pinhole(), width=width))
    assert annotate(view, pitch(), EMPTY, {}, {}, {})["annotations"]
    view.rgb[ids == 2] = 43
    result = annotate(view, pitch(), EMPTY, {}, {}, {})
    assert not result["annotations"]
    post = result["rejected"][0]
    assert post["bbox"] == [49, 20, 51, 50]
    assert post["keypoints"] == [[0, 0, 0]]


@pytest.mark.parametrize("width", [544, 1280])
def test_small_ball_needs_an_outline(width: int) -> None:
    ids = np.zeros((100, width), np.uint16)
    ids[48:53, 48:53] = 3
    view = replace(frame(ids), camera=replace(pinhole(), width=width))
    balls = {"match": trimesh.creation.icosphere()}
    scene = replace(EMPTY, ball=replace(MATCH, radius=0.025))
    assert annotate(view, pitch(), scene, {}, {}, balls)["annotations"]
    # The same patch represents only a small portion of a larger disc.
    scene = replace(EMPTY, ball=replace(MATCH, radius=0.05))
    result = annotate(view, pitch(), scene, {}, {}, balls)
    actors = training.actor_ignores(view, scene, {}, result["rejected"])
    assert not result["annotations"] and len(actors) == 1


def test_post_truncation_and_solid_cut() -> None:
    ids = np.zeros((100, 100), np.uint16)
    ids[:50, 46:54] = 2
    result = annotate(frame(ids), pitch(y=0.6), EMPTY, {}, {}, {})
    assert result["annotations"][0]["status"] == "truncated"
    ids[49] = 0
    result = annotate(frame(ids), pitch(y=0.6), EMPTY, {}, {}, {})
    assert result["rejected"][0]["supervision"] == "ignore"
    ids[25:49] = 6
    view = frame(ids)
    view.depth[ids == 6] = 0.5
    result = annotate(view, pitch(), EMPTY, {}, {}, {})
    post = result["rejected"][0]
    assert post["status"] == "fragment"
    assert post["bbox"] == [46, 10, 54, 25]
    assert post["keypoints"] == [[0, 0, 0]]


def test_only_net_strands_can_bridge_gaps() -> None:
    mask = np.zeros((80, 4), bool)
    mask[::2] = True
    assert bridge(mask, ~mask)
    assert not bridge(mask, np.zeros_like(mask))


def test_hidden_robot_uses_rigid_links_for_ignore() -> None:
    view = frame(np.zeros((100, 100), np.uint16))
    rejected = [{"id": "robot_0", "class_name": "Robot"}]
    drive = np.eye(4)
    drive[1, 3] = 0.3
    links = {
        "Trunk": np.eye(4),
        "loom_0_0": drive,
        "rod_0": drive,
        "crank_0": drive,
    }
    regions = training.actor_ignores(view, EMPTY, {"robot_0": links}, rejected)
    assert regions[0]["bbox"] == [46, 46, 54, 54]


def test_ball_requires_a_quarter_disc_behind_solid() -> None:
    scene = replace(EMPTY, ball=MATCH)
    balls = {"match": trimesh.creation.icosphere()}
    ids = np.zeros((100, 100), np.uint16)
    ids[41:46, 45:55] = 3
    ids[46:60, 40:60] = 6
    view = frame(ids)
    initial = annotate(view, pitch(), scene, {}, {}, balls)
    assert initial["annotations"][0]["id"] == "ball"
    view.depth[ids == 6] = 0.8
    cut = annotate(view, pitch(), scene, {}, {}, balls)
    assert cut["rejected"][-1]["reason"] == "unrecognizable_ball"
    regions = training.actor_ignores(view, scene, {}, cut["rejected"])
    assert regions[0]["bbox"] == [45, 39.5, 55, 47.5]
    hidden = frame(np.zeros_like(ids))
    regions = training.actor_ignores(hidden, scene, {}, cut["rejected"])
    assert regions[0]["bbox"] == [46, 46, 54, 54]
    scene = replace(scene, ball=replace(MATCH, position=(1, 0, 0)))
    assert not training.actor_ignores(hidden, scene, {}, cut["rejected"])


class Trunk:
    robot_type = "K1"

    def __init__(self) -> None:
        self.anchors = [("Trunk", (0, 0, 0)), ("Trunk", (0.01, 0, 0))]
        self.meshes = {"Trunk": trimesh.creation.box(extents=[0.1] * 3)}

    def surface_links(self, index: int) -> tuple[str, ...]:
        assert 0 <= index < len(self.anchors)
        return ("Trunk",)


def test_joint_needs_matching_surface_depth_and_facing() -> None:
    robot = RobotModel(Trunk())
    ids = np.zeros((100, 100), np.uint16)
    ids[45:55, 45:55] = 4
    view = frame(ids)
    view.depth[ids == 4] = 0.95
    pose = {"Trunk": np.eye(4)}
    entry = robot.label(view, "robot_0", pose)
    assert entry["keypoints"] == [[50, 50, 1], [51, 50, 2]]
    assert entry["surface_proxies"][0][2] == pytest.approx(-0.05)
    # A separate mesh on the same anatomical link covers the visible joint.
    ids[45:55, 45:54] = 5
    view.parts[5] = Part("cover/robot_0", "shell", "robot", "robot_0", "Trunk")
    assert robot.label(replace(view), "robot_0", pose) == entry
    ids[ids == 5] = 4
    view.depth[ids == 4] = 0.9
    assert robot.label(view, "robot_0", pose)["keypoints"][1][-1] == 1


def test_assembled_bib_covers_joint_and_extends_visible_box(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    assembly = import_module("robocup_synth.scene.assemble")
    xyz, q = (0, 0, 0), (1, 0, 0, 0)
    actor = Robot("r", "K1", "a", "", "", "", None, xyz, q, (), "red/plain/4")
    scene = replace(
        EMPTY, robots=(actor,), observer=actor, ball=MATCH, neighbours=((0, 9),)
    )
    from robocup_synth import MODELS, blender

    root = MODELS / "robocup"
    ball, cut = root / "balls/classic.blend", root / "bibs/K1-bib.blend"
    files = blender.provision([ball, cut])
    library = {
        "match": Asset("match", "ball", files[ball], "1", "", {}),
        "K1-bib": Asset("K1-bib", "bib", files[cut], "2", "", {}),
    }
    # Keep the actual actor and pitch builders. Substitute a one-link rig
    # and cheap surfaces for the stadium and grass.
    trunk = Trunk()
    mesh = trunk.meshes["Trunk"]
    mesh.visual = TextureVisuals()
    path = tmp_path / "trunk.glb"
    mesh.export(path)
    pose = {"Trunk": np.eye(4)}
    model = SimpleNamespace(
        root_link="Trunk",
        owners={"Trunk": "Trunk"},
        files={"Trunk": path},
        transforms=lambda _: pose,
    )
    venue = SimpleNamespace(
        capture=None,
        field=FIELDS["small"],
        hall=None,
        props=(),
        neighbours=scene.neighbours,
        lookup=library.__getitem__,
    )
    monkeypatch.setattr(assembly, "build", lambda *_: venue)
    for name in ("_room", "_props", "_goals"):
        monkeypatch.setattr(assembly, name, lambda *_: None)
    monkeypatch.setattr(
        "robocup_synth.render.light.lights",
        lambda *_: {"lights": [], "glow": {}},
    )
    monkeypatch.setattr(turf, "build", lambda *_, **_kw: (path, path))
    monkeypatch.setattr(turf, "blades", lambda *_, **_kw: {})
    monkeypatch.setattr(rig, "model", lambda *_: model)
    inputs = Inputs((), library, "test")
    prepared = assembly.assemble((scene,), inputs, tmp_path)
    parts = {
        i: slot.part for i, slot in enumerate(prepared.layout.instances, 1)
    }
    ids = {p.name: i for i, p in parts.items()}
    raster = np.zeros((100, 100), np.uint16)
    raster[45:55, 45:55] = ids["jersey/r"]
    raster[55:60, 45:55] = ids["r"]
    view = frame(raster, parts)
    view.depth[:55] = 0.95
    entry = RobotModel(trunk).label(view, "r", pose)
    assert entry["visible_bbox"] == [45, 45, 55, 60]
    assert entry["visible_pixels"] == 150
    assert entry["keypoints"] == [[50, 50, 1], [51, 50, 2]]
    assert view.cut("r", entry["visible_bbox"]) is None
    raster[54, 50] = ids["observer/jersey"]
    assert view.cut("r", entry["visible_bbox"]) is not None
    assert parts[ids["observer/jersey"]].owner == "observer"
    assert parts[ids["neighbour/0/markings"]].owner == "neighbour_0/field"
    assert parts[ids["ball"]].owner == "ball"


@pytest.mark.parametrize("width", [4, 5, 15, 16])
def test_near_feet_uses_inclusive_normalized_width(width: int) -> None:
    view = frame(np.zeros((100, 100), np.uint16))
    view.parts[8] = Part(
        "robot_0", "drive", "robot", "robot_0", "left_foot_link"
    )
    view.ids[0, 0] = 8
    scene = replace(
        EMPTY,
        frame=replace(EMPTY.frame, target="small_ball_near_feet"),
        ball=MATCH,
    )
    labels = [
        {
            "id": "ball",
            "visible_bbox": [0, 0, width, width],
            "visible_pixels": 10,
            "truncated": False,
        }
    ]
    evidence = coverage.measure(
        view,
        scene,
        {"robot_0": {"Left_Ankle_Cross": np.eye(4)}},
        labels,
        focal_544=100,
        ball_blur=0,
        foot_blur=0,
    )
    assert ("small_ball_near_feet" in evidence["cases"]) == (5 <= width <= 15)
    assert evidence["foot_pixels"] == 1


def test_tiny_ball_needs_an_outline() -> None:
    ids = np.zeros((100, 100), np.uint16)
    ids[48:52, 48:52] = 3
    view = frame(ids)
    scene = replace(EMPTY, ball=replace(MATCH, radius=0.02))
    balls = {"match": trimesh.creation.icosphere()}
    good = annotate(view, pitch(), scene, {}, {}, balls)
    assert good["annotations"][0]["visible_pixels"] == 16
    view.rgb[48:52] = 210
    bad = annotate(view, pitch(), scene, {}, {}, balls)
    assert bad["rejected"][-1]["reason"] == "unrecognizable_ball"


@pytest.mark.parametrize("arm_pixels", [5, 6])
def test_short_upper_body_needs_resolved_arm(arm_pixels: int) -> None:
    # A 40 px torso fragment in a 400 px box needs 1.5% arm support.
    ids = np.zeros((20, 20), np.uint16)
    ids[:2, :5] = 4
    ids[2:8, :5] = 8
    ids[6:8, :3] = 9
    if arm_pixels == 5:
        ids[7, 2] = 8
    view = frame(ids)
    view.parts[4] = Part("robot_0", "head", "robot", "robot_0", "head")
    view.parts[8] = Part("robot_0", "trunk", "robot", "robot_0", "trunk")
    view.parts[9] = Part("robot_0", "arm", "robot", "robot_0", "arm")
    assert robots.coherent(
        view, {"id": "robot_0"}, ids > 0, ids, [0, 0, 20, 20]
    ) == (arm_pixels == 6)


def test_pinhole_clips_edges_and_inverts_rays() -> None:
    camera = replace(pinhole(), near=0.5, far=2)
    points = np.array([[0.1, -0.1, 0.5], [-0.1, 0.1, 0]])
    uv, z = camera.project(points)
    np.testing.assert_allclose(
        camera.rays(uv) * z[:, None], points - camera.pos
    )
    triangles = np.array([[[0, 0, -1], [0.2, 0.1, 0], [0.1, -0.2, 0]]])
    assert camera.bbox(triangles) == pytest.approx([60, 30, 70, 60])
    assert camera.bbox(triangles + np.array([0, 0, 4])) is None


def test_bbox_clips_triangles_at_image_edges() -> None:
    camera = pinhole()
    # The tip projects above the top right corner. Only the part up to
    # the top edge contributes to the width, even at a different depth.
    tip = np.array([[[0, 0, 0], [0.1, 0, 0], [1.2, -3, 1]]])
    assert camera.bbox(tip) == pytest.approx([50, 0, 230 / 3, 50])
    # A bounding rectangle can overlap the image while the triangle misses.
    corner = np.array([[[0.4, 0.8, 0], [0.8, 0.4, 0], [1, 1, 0]]])
    assert camera.bbox(corner) is None
    # No vertex or original edge need be inside the image.
    cover = np.array([[[-3, -2, 0], [3, -2, 0], [0, 2, 0]]])
    assert camera.bbox(cover) == pytest.approx([0, 0, 100, 100])


def test_sky_does_not_count_as_an_occluder() -> None:
    ids = np.zeros((20, 20), np.uint16)
    ids[:2, :10] = 4
    ids[:, 10:19] = 6
    view = frame(ids)
    del view.parts[0]
    entry = {"id": "robot_0", "visible_pixels": 20, "bbox": [0, 0, 20, 20]}
    assert not robots.dominated(view, entry)


def test_near_surface_must_block_almost_the_whole_view() -> None:
    from robocup_synth.labels.write import check_image
    from robocup_synth.plan import RejectedView

    ids = np.full((448, 544), 4, np.uint16)
    ids[:, :272] = 5  # A jersey and rigid links belong to the same player.
    view = replace(frame(ids), camera=replace(pinhole(), width=544, height=448))
    view.rgb[::2] = 100
    check_image(view, "distant")
    view.depth[:] = 0.3
    ids[:, :110] = 6
    check_image(replace(view), "passing")
    ids[:, :110] = 5
    with pytest.raises(RejectedView, match="blocked"):
        check_image(view, "blocked")
    ids[:] = 6
    check_image(replace(view), "own body")


def test_sweep_across_a_faint_post_only_ignores_that_post() -> None:
    ids = np.zeros((100, 100), np.uint16)
    ids[12:51, 49:51] = 2
    view = frame(ids)
    optics = {"motion_length_px": 16, "motion_angle": 0.0}

    def labels() -> dict:
        return annotate(
            view, pitch(), EMPTY, {}, {}, {}, exposure={"optics": optics}
        )

    assert labels()["annotations"]
    view.rgb[ids == 2] = 42
    result = labels()
    assert not result["annotations"]
    assert result["rejected"][0]["supervision"] == "ignore"
    assert training.rows(view, EMPTY, result, [])[1][0].startswith("1 ")
    optics["motion_angle"] = np.pi / 2
    assert labels()["annotations"]


def test_actor_motion_ignore_preserves_a_distinct_streak() -> None:
    ids = np.zeros((100, 100), np.uint16)
    ids[44:56, 44:56] = 3
    view = frame(ids)
    scene = replace(EMPTY, ball=MATCH)
    balls = {"match": trimesh.creation.icosphere()}
    exposure = {"ball_blur": 36, "ball_angle": 0.0}
    assert annotate(view, pitch(), scene, {}, {}, balls, exposure=exposure)[
        "annotations"
    ]
    view.rgb[ids == 3] = 44
    assert annotate(view, pitch(), scene, {}, {}, balls)["annotations"]
    result = annotate(view, pitch(), scene, {}, {}, balls, exposure=exposure)
    assert not result["annotations"]
    ignored = training.actor_ignores(view, scene, {}, result["rejected"])
    assert ignored[0]["class"] == "Ball"


def test_sharp_limb_survives_in_the_large_view() -> None:
    actor = Robot(
        "robot_0", "K1", "a", "", "", "", None, (0, 0, 0), (1, 0, 0, 0), (), ""
    )
    scene = replace(EMPTY, robots=(actor,))
    ids = np.zeros((100, 1280), np.uint16)
    ids[40:60, 45:55] = 4
    view = replace(frame(ids), camera=replace(pinhole(), width=1280))
    poses = {"robot_0": {"Trunk": np.eye(4)}}
    models = {"K1": RobotModel(Trunk())}
    assert annotate(view, pitch(), scene, poses, models, {})["annotations"]
    view.rgb[ids == 4] = 45
    result = annotate(view, pitch(), scene, poses, models, {})
    actors = training.actor_ignores(view, scene, poses, result["rejected"])
    rows = training.task_rows(view, result, actors)["robot_pose"]
    assert not rows["labels"] and len(rows["ignore"]) == 1
    assert len(rows["ignore"][0].split()) == 5


def test_foot_motion_does_not_blur_the_whole_player() -> None:
    robot = Robot(
        "robot_0", "K1", "a", "", "", "", None, (0, 0, 0), (1, 0, 0, 0), (), ""
    )
    scene = replace(EMPTY, robots=(robot,))
    ids = np.zeros((100, 100), np.uint16)
    ids[40:60, 48:50] = 4
    ids[40:60, 50:52] = 5
    view = frame(ids)
    view.rgb[:] = 100
    poses = {"robot_0": {"Trunk": np.eye(4)}}
    models = {"K1": RobotModel(Trunk())}
    exposure: dict = {
        "foot_blur": 25,
        "optics": {"motion_length_px": 10, "motion_angle": 0},
    }

    def labels() -> dict:
        return annotate(
            view, pitch(), scene, poses, models, {}, exposure=exposure
        )

    assert labels()["annotations"]
    exposure["optics"]["motion_length_px"] = 20
    result = labels()
    assert not result["annotations"]
    assert (
        training.actor_ignores(view, scene, poses, result["rejected"])[0][
            "class"
        ]
        == "Robot"
    )


@pytest.mark.parametrize(("width", "height"), [(544, 448), (1280, 1088)])
def test_small_single_joint_crop_becomes_a_robot_ignore(
    width: int, height: int
) -> None:
    robot = RobotModel(Trunk())
    ids = np.zeros((height, width), np.uint16)
    ids[40:60, :10] = 4
    view = replace(
        frame(ids), camera=replace(pinhole(), width=width, height=height)
    )
    pose = {"Trunk": np.eye(4)}
    pose["Trunk"][0, 3] = -0.505
    crop = robot.label(view, "robot_0", pose)
    assert crop["reason"] == "unrecognizable_robot"
    [ignore] = training.actor_ignores(view, EMPTY, {}, [crop])
    assert crop["bbox"] == [0, 40, 10, 60]
    assert ignore["ignore_source"] == "visible_pixels"

    # The same 600 pixels are enough in the small view only.
    ids[40:60, :30] = 4
    larger = robot.label(replace(view), "robot_0", pose)
    assert ("reason" in larger) == (width == 1280)

    # A distant player with both joints inside needs no minimum crop area.
    ids.fill(0)
    ids[48:52, 48:52] = 4
    pose["Trunk"][0, 3] = 0
    pose["Trunk"][2, 3] = 4
    assert robot.label(replace(view), "robot_0", pose)["visible_pixels"] == 16


def test_shoe_points_follow_both_ankles() -> None:
    for kind in ("K1", "T1", "T2"):
        anchors = rig._anchors(kind)
        assert len(anchors) == len(ROBOT_KEYPOINTS) == 18
        for ankle, heel, toe in ((10, 14, 15), (13, 16, 17)):
            link, pivot = anchors[ankle]
            assert pivot == (0, 0, 0)
            assert anchors[heel][0] == anchors[toe][0] == link
            rear, front = anchors[heel][1], anchors[toe][1]
            assert rear[0] < 0 < front[0]
            assert rear[1:] == front[1:] and rear[1] == 0 and rear[2] < 0

    for i, name in enumerate(ROBOT_KEYPOINTS):
        opposite = (
            name.replace("right", "left")
            if "right" in name
            else name.replace("left", "right")
        )
        assert ROBOT_KEYPOINTS[ROBOT_FLIP[i]] == opposite


def test_shoe_points_only_extend_accepted_boxes() -> None:
    model = Trunk()
    model.anchors = [("Trunk", (-0.6, 0, 0))] * 14 + [
        ("Trunk", (0.1, 0, 0))
    ] * 4
    ids = np.zeros((100, 100), np.uint16)
    ids[48:52, :2] = 4
    pose = {"Trunk": np.eye(4)}
    robot = RobotModel(model)
    assert (
        robot.label(frame(ids), "robot_0", pose)["reason"]
        == "no_in_frame_keypoints"
    )
    model.anchors[0] = ("Trunk", (-0.49, 0, 0))
    assert (
        robot.label(frame(ids), "robot_0", pose)["reason"]
        == "unrecognizable_robot"
    )
    ids[48:52, :10] = 4
    entry = robot.label(frame(ids), "robot_0", pose)
    assert entry["bbox"][2] < 2
    robots.include_feet(entry)
    assert entry["bbox"][2] == 60


@pytest.mark.parametrize(
    ("width", "height", "focal"), [(544, 448, 216), (1280, 1088, 650)]
)
def test_foot_visibility(width: int, height: int, focal: int) -> None:
    link = "right_foot_link"
    parts = {
        1: Part("r", link, "robot", "r", link),
        2: Part("r", "rod_2", "robot", "r", "Right_Shank"),
        3: Part("other", link, "robot", "other", link),
        4: Part("r", "left_foot_link", "robot", "r", "left_foot_link"),
        5: Part("ball", "", "ball", "ball", None),
    }
    ids = np.zeros((height, width), np.uint16)
    x, y = width // 2, height // 2
    k = np.array([[focal, 0, x], [0, focal, y], [0, 0, 1]])
    camera = replace(pinhole(), width=width, height=height, intrinsics=k)
    view = replace(frame(ids, parts), camera=camera)
    radius = round(focal * 0.04)
    ids[y - radius : y + radius, x - radius : x + radius] = 1

    def visible(u: int) -> bool:
        point = np.array([(u - x) / focal, 0, 0])
        return robots.foot_visible(
            replace(view),
            "r",
            (link, "Right_Shank"),
            point,
            np.array([u, y]),
            1.0,
        )

    # A thin rod crosses the centre. A broad occluder leaves a visible rim.
    ids[:, x - 2 : x + 3] = 2
    view.depth[ids == 2] = 0.9
    assert visible(x)
    for blocker in (3, 4, 5):
        ids[:, x - radius // 2 : x + radius // 2] = blocker
        view.depth[ids == blocker] = 0.9
        assert not visible(x)

    ids.fill(0)
    ids[y - radius : y + radius, :radius] = 1
    assert visible(0)
    # The same link projects over a far end, but lies a shoe length closer.
    view.depth[ids == 1] = 0.84
    assert not visible(0)
    ids.fill(0)
    ids[y, x : x + 2] = 1
    view.depth.fill(1)
    assert not visible(x)
