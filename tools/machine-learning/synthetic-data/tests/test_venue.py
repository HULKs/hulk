"""The same physical geometry must drive placement, shading and labels."""

from dataclasses import replace
from pathlib import Path
from unittest.mock import Mock

import numpy as np
import pytest
import trimesh
from robocup_synth import gltf
from robocup_synth.assets import Asset
from robocup_synth.camera import Camera
from robocup_synth.fields import FIELDS, PAINT_HEIGHT
from robocup_synth.labels.geometry import Pitch
from robocup_synth.recipe import Allocation
from robocup_synth.records import Ball, CameraPose, Frame, Scene, ShoePair
from robocup_synth.scene import field, goals, people, stadium, venue
from robocup_synth.scene.assemble import Draws, _goals, _net, _props
from robocup_synth.scene.hall.floor import Floor, footprint, rectangle
from robocup_synth.scene.schedule import frames
from trimesh.visual import TextureVisuals
from trimesh.visual.material import PBRMaterial


def _frame() -> Frame:
    allocation = Allocation("cup", "stadium", 42, 20, ("classic",))
    return next(frames(allocation))


def _asset(name: str) -> Asset:
    width = 1.5 if name.startswith("board") else 0.5
    bounds = [[-width / 2, -0.2, 0], [width / 2, 0.2, 1.8]]
    return Asset(
        name,
        "fixture",
        Path(name),
        name,
        "test",
        {
            "bounds": bounds,
            "triangles": 12,
            "count": 40,
            "columns": 4,
            "wall_columns": 8,
            "post": 0.08,
            "depth": 0.65,
        },
    )


@pytest.mark.parametrize("division", FIELDS)
def test_paint_and_landmarks_keep_the_same_axes(division: str) -> None:
    nominal = FIELDS[division]
    changed = replace(
        nominal.restroke(0.08).with_goal(0.06, 0.7),
        mark_shape="cross",
        mark_stroke=0.06,
        mark_diameter=0.21,
        mark_angle=0.08,
    )
    original, _ = field.markings(nominal)
    points, lines = field.markings(changed)
    assert len(points) == 31
    assert len(lines) == 18 + 4 * bool(changed.corner_radius)
    for a, b in zip(original, points, strict=True):
        assert a["id"] == b["id"]
        np.testing.assert_allclose(a["position"], b["position"], atol=1e-12)
    triangles = field.paint(changed)
    assert (triangles[:, :, 2] == PAINT_HEIGHT).all()
    np.testing.assert_allclose(np.ptp(triangles[:2, :, 1]), changed.line_width)
    np.testing.assert_allclose(field.ground(nominal), field.ground(changed))
    center = field.spot(changed)
    assert np.ptp(center[:2, :, 1]) == pytest.approx(changed.mark_stroke)
    assert np.ptp(field.spot(changed, 1)[:2, :, 1]) > changed.mark_stroke
    np.testing.assert_allclose(
        np.ptp(center.reshape(-1, 3), 0), [0.21, 0.21, 0]
    )
    meshes = {"center": center, "markings": triangles}
    for p in points:
        if p["class_name"] == "GoalPost":
            meshes[p["id"]] = np.array(p["position"])[None, None, :]
    pitch = Pitch(points, changed, lines, meshes)
    assert len(pitch.arms) == 24
    assert all(pitch.arms.values())
    assert all(len(s) for s in pitch.supports.values())


def _drape(z: float) -> trimesh.Trimesh:
    uv = np.array([[0, 0], [0.4, 0], [0.4, 0.6], [0, 0.6]])
    return trimesh.Trimesh(
        np.column_stack((uv, np.full(4, z))),
        [[0, 1, 2], [0, 2, 3]],
        process=False,
        visual=TextureVisuals(uv=uv, material=PBRMaterial(name="drape")),
    )


@pytest.mark.parametrize("pattern", ["square", "diamond", "hexagon"])
def test_woven_cords_reach_the_hem_and_leave_open_cells(pattern: str) -> None:
    net = goals.Net(pattern, 0.06, 0.003, (0.6, 0.55, 0.5))
    source = _drape(0.3)
    assert isinstance(source.visual, TextureVisuals)
    drape = gltf.Primitive(source, {}, source.visual.uv)
    mesh = goals.weave(drape, net, 7).mesh
    assert np.isfinite(mesh.vertex_normals).all()
    assert np.all(mesh.area_faces > 0)
    # Closed knots add two to the Euler number. Open cords add zero.
    assert (mesh.euler_number > 0) == (pattern != "hexagon")
    np.testing.assert_allclose(
        mesh.bounds, [[0, 0, 0.3], [0.4, 0.6, 0.3]], atol=0.01
    )
    assert 0.03 < mesh.area < 0.13
    assert np.allclose(mesh.vertices, goals.weave(drape, net, 7).mesh.vertices)


def test_seats_share_floor_with_goal_and_perimeter() -> None:
    frame = _frame()
    site = venue.build(frame, _asset)
    assert site.hall is None and not site.neighbours
    assert site.field.post_diameter == 0.08
    assert site.floor.free(rectangle(-1, -1, 1, 1))
    for end in (-1, 1):
        low, high = site.goal_bounds(end)
        assert not site.floor.free(rectangle(*low[:2], *high[:2]))
    for slot in site.seats:
        if "seat_id" in slot:
            box = footprint(
                _asset("chair").bounds, slot["position"], slot["yaw"]
            )
            assert not site.floor.free(box)
            assert site.floor.free(box, ignore=(slot["seat_id"],))
    boards = [p for p in site.props if p.asset_id.startswith("board")]
    assert boards and any(p.asset_id == "bench" for p in site.props)
    for p in boards:
        assert not site.floor.free(
            footprint(_asset(p.asset_id).bounds, p.position, p.yaw)
        )
    site.floor.take(rectangle(-1, -1, 1, 1))
    another = venue.build(frame, _asset)
    assert another.props == site.props and another.floor.free(
        rectangle(-1, -1, 1, 1)
    )


def test_led_sign_uses_the_selected_window_and_height(tmp_path: Path) -> None:
    event = stadium.Event(_asset)
    event.sources["event_prints"] = gltf.Primitive(
        _drape(0.0),
        {
            "pbrMetallicRoughness": {
                "baseColorTexture": {"index": {"source": b"paper"}}
            }
        },
    )
    event.sources["board_0"] = gltf.Primitive(
        trimesh.creation.box(extents=[1.5, 0.2, 0.5]), {}
    )
    board = event.sign("board_0", 6, 0.72, "led")
    assert board.mesh.extents[2] == pytest.approx(0.72)
    uv = board.coordinates()
    assert (uv[:, 0] > 0.25).all() and (uv[:, 0] < 0.375).all()
    assert (uv[:, 1] > 0.1).all() and (uv[:, 1] < 0.2).all()
    np.testing.assert_allclose(board.material["emissiveFactor"], 1)

    site = venue.build(_frame(), _asset)
    boards = [p for p in site.props if p.asset_id.startswith("board")][:2]
    signs = tuple(replace(p, asset_id="board_0") for p in boards)
    prints = [
        {"id": p.id, "print": (6, 0.72, finish)}
        for p, finish in zip(signs, ("led", "matt"), strict=True)
    ]
    glow = {}
    site = replace(
        site, props=signs, layout={**site.layout, "instances": prints}
    )
    _props(Mock(cache=tmp_path), site, event, glow)
    assert glow == {signs[0].id: [0.45] * 3}


def _posts(path: Path) -> Asset:
    scene = trimesh.Scene()
    for name, y in (("post_neg", -0.95), ("post_pos", 0.95)):
        pole = trimesh.creation.box(extents=[0.1, 0.1, 1.2])
        pole.apply_translation([0, y, 0.6])
        pole.visual = TextureVisuals(
            uv=np.zeros((len(pole.vertices), 2)),
            material=PBRMaterial(name=name),
        )
        scene.add_geometry(pole, node_name=name)
    for name, z in (("calm", 0.2), ("loose", 0.4)):
        scene.add_geometry(_drape(z), node_name="drape_" + name)
    scene.export(path)
    return replace(_asset("goal"), path=path)


def test_goals_share_local_rasters_across_ends_and_pitches(
    tmp_path: Path,
) -> None:
    frame = _frame()
    v = replace(
        venue.build(frame, _asset),
        goal=_posts(tmp_path / "goal.glb"),
        neighbours=((0.0, 18.0),),
    )
    camera = CameraPose((0.0, 0.0, 1.0), (1.0, 0.0, 0.0, 0.0), 2, 0)
    scene = Scene(frame, camera, (), (), v.props, None, None, v.neighbours)
    other = replace(scene, frame=replace(frame, seed=frame.seed + 1))
    for _ in range(32):
        if _net(scene) != _net(other):
            break
        other = replace(
            other, frame=replace(other.frame, seed=other.frame.seed + 1)
        )
    pair = ShoePair(frame.name, frame.seed, "guest", "boot", (0.0, 1.0, 0.0))
    assert _net(replace(other, shoe_pair=pair)) == _net(scene)
    draws = Draws((scene, other), tmp_path, tmp_path)
    _goals(draws, v)
    batch = draws.finish(v, {})
    posts = set()
    nets = []
    for i, slot in enumerate(batch.layout.instances):
        name = slot.part.name
        assert slot.raster is not None
        if slot.part.kind == "goal_net":
            if name == "nets":
                nets.append(batch.active[:, i])
            else:
                assert batch.active[:, i].all()
            continue
        posts.add(slot.raster)
        assert batch.active[:, i].all()
        _, sx, sy = name.split("/")[-1].split("_")
        x = int(sx) * 4.475
        y = int(sy) * 0.95
        if name.startswith("neighbour/"):
            assert slot.part.owner == "neighbour_0/" + name.split("/")[-1]
            y += 18
        m = batch.transforms[0, i]
        world = batch.triangles[slot.raster] @ m[:3, :3].T + m[:3, 3]
        np.testing.assert_allclose(world.mean((0, 1)), [x, y, 0.6], atol=1e-6)
    assert len(posts) == 2
    assert len(nets) == 4 and np.all(np.sum(nets, axis=0) == 2)


def test_people_leave_a_clear_view_of_a_requested_ankle() -> None:
    frame = replace(_frame(), target="small_ball_near_feet")
    v = venue.build(frame, _asset)
    view = Camera(544, 448, 0.03, 100, np.eye(4), np.eye(3))
    ball = Ball(
        "classic",
        (3.0, 0.0, 0.075),
        (1.0, 0.0, 0.0, 0.0),
        0.075,
        (0.0, 0.0, 0.0),
    )
    floor = people._actors(v, frame, view, (), ball)
    body = rectangle(1.2, -0.2, 1.6, 0.2)
    assert not floor.free(body)
    assert not floor.free(rectangle(1.0, 0.35, 1.4, 0.55))
    assert not floor.free(rectangle(4.3, -0.1, 4.4, 0.1))
    assert floor.free(np.add(body, [0.0, 1.0]))
    normal = people._actors(v, replace(frame, target=None), view, (), ball)
    assert normal.free(body)
    assert not normal.free(np.add(body, [1.6, 0.0]))


def _camera() -> Camera:
    return Camera(
        544,
        448,
        0.03,
        100,
        np.array(
            [[1.0, 0, 0, 0], [0, 0, -1.0, 0.8], [0, 1.0, 0, 0], [0, 0, 0, 1.0]]
        ),
        np.array([[216.0, 0, 272], [0, 216.0, 224], [0, 0, 1.0]]),
    )


def test_visitors_use_their_own_footprints_and_sightlines() -> None:
    frame = replace(_frame(), mode="positive", team_size=5, target=None)
    camera = _camera()
    asset = replace(
        _asset("guest"),
        measurements={
            "bounds": [[-0.2, -0.15, 0], [0.2, 0.15, 1.8]],
            "detail": "near",
            "identity": "guest",
            "person": "guest",
            "recipe": "walk",
            "pose": "stand",
            "roles": ["crossing"],
            "stoppage_only": False,
        },
    )
    other = replace(
        asset,
        id="friend",
        measurements={
            **asset.measurements,
            "identity": "friend",
            "person": "friend",
        },
    )
    assets = {a.id: a for a in (asset, other)}
    cast = people.Cast(tuple(assets), assets.__getitem__)
    occupied = 0
    pairs = 0
    for i in range(120):
        floor = Floor([-10, -10, 10, 10])
        play = people.Play(
            camera,
            (),
            None,
            np.array([4.0, 4.0]),
            floor,
            np.random.default_rng(i),
        )
        visitors = list(people._visitors(frame, cast, play))
        occupied += bool(visitors)
        pairs += len(visitors) == 2
        assert len({v.asset_id for v in visitors}) == len(visitors)
        for visitor in visitors:
            assert visitor.role == "crossing"
            box = footprint(asset.bounds, visitor.position, visitor.yaw)
            assert (abs(box) <= play.extent).all() and not floor.free(box)
    assert 26 <= occupied <= 58
    assert 0.3 < pairs / occupied < 0.8


def test_chair_occupants_face_play_without_blocking_a_second_seat() -> None:
    def visitor(gaze: float) -> Asset:
        return replace(
            _asset(str(gaze)),
            measurements={
                "bounds": [[-0.2, -0.15, 0], [0.2, 0.3, 1.3]],
                "detail": "far",
                "identity": "guest",
                "person": "guest",
                "recipe": "seated",
                "pose": "sit",
                "roles": ["team_a"],
                "stoppage_only": False,
                "gaze": gaze,
                "supports": {"seat_height": 0.4525},
            },
        )

    assets = {a.id: a for a in map(visitor, (-0.5, 0.0, 0.5))}
    cast = people.Cast(tuple(assets), assets.__getitem__)
    floor = Floor([-10, -10, 10, 10])
    position = [1.0, 2.0, 0.0]
    slot = {
        "position": position,
        "yaw": 0.0,
        "posture": "sit",
        "role": "team_a",
        "side": 1,
        "seat_id": "chair",
    }
    floor.take(footprint(_asset("chair").bounds, position, 0), "chair")
    rng = np.random.default_rng(42)
    places = list(people._chairs([slot, slot], cast, floor, rng))
    assert len(places) == 1
    assert places[0].looks[0].gaze(-0.4).measurements["gaze"] == -0.5
    assert places[0].looks[0].gaze(0.35).measurements["gaze"] == 0.5
    assert floor.free(rectangle(1.7, 1.8, 2.1, 2.2))

    # A target 90 degrees away still attracts some straight-ahead glances.
    look = places[0].looks[0]
    straight = sum(look.gaze(np.pi / 2, rng).id == "0.0" for _ in range(1000))
    assert 85 < straight < 200


def test_standing_spot_moves_to_fit_three_distinct_people() -> None:
    assets = {}
    for i, person in enumerate(("a", "a", "b", "c")):
        depth = 0.1 if person == "a" else 0.3
        assets[str(i)] = replace(
            _asset(str(i)),
            measurements={
                "bounds": [[-0.1, -0.1, 0], [0.1, depth, 1.8]],
                "detail": "far",
                "identity": str(i),
                "person": person,
                "recipe": "relaxed",
                "pose": "stand",
                "roles": ["spectator"],
                "stoppage_only": False,
            },
        )
    cast = people.Cast(tuple(assets), assets.__getitem__)
    floor = Floor([-3, -3, 3, 3])
    floor.take(rectangle(-2, 0.25, 2, 1))
    slot = {
        "role": "spectator",
        "posture": "stand",
        "position": [0.0, 0.0, 0.0],
        "yaw": 0.0,
        "side": 0,
    }
    [place] = people._chairs([slot], cast, floor, np.random.default_rng(42))
    assert {look.info["person"] for look in place.looks} == {"a", "b", "c"}
    np.testing.assert_allclose(place.position, [0.0, -0.1, 0.0])


def test_stadium_crowd_attends_and_spreads_away_from_pitch() -> None:
    rng = np.random.default_rng(42)
    side = people.Side("y+", 10, 4)
    depths = [
        pos[1] - side.depth
        for _ in range(300)
        for pos, _ in people._group(
            side, -10, 10, rng, sideline=False, low=False
        )
    ]
    assert np.quantile(depths, 0.9) > 0.92

    frame, camera = _frame(), _camera()
    guest = _asset("guest")
    guest.measurements.update(gaze=0.0, identity="guest", recipe="relaxed")
    look = people.Look([guest], np.array(guest.bounds))
    place = people.Place(
        "crowd", 1, np.array([0, 5, 0]), np.pi, [look], group=0
    )
    present = 0
    for seed in range(400):
        draw = replace(frame, condition=replace(frame.condition, seed=seed))
        floor = Floor([-10, -10, 10, 10])
        present += len(
            list(people._audience([place], draw, camera, None, floor, rng))
        )
    assert 4 < present < 40


def test_upper_row_leaves_room_for_end_rails_and_plank_in_front() -> None:
    seats = [[-1.65, 0, 0.79], [1.65, 0, 0.79]]
    stand = {"kind": "stand", "seats": seats, "side": "y-", "facing": 0.0}
    looks = [
        people.Look([], np.array([[-x, -0.1, 0], [x, y, 1.4]]))
        for x, y in [(0.4, 0.5), (0.2, 0.7), (0.2, 0.5)]
    ]
    floor = Floor([-3, -3, 3, 3])
    rng = np.random.default_rng(42)
    places = list(people._stands([stand], looks, floor, rng, 0))
    assert len(places) == 2
    assert all(len(p.looks) == 1 and p.looks[0] is looks[-1] for p in places)


def test_stadium_apron_uses_srgb_pigment() -> None:
    part = stadium.apron()
    assert part.color().getpixel((0, 0)) == (20, 48, 17)
    assert part.pbr["roughnessFactor"] == 0.82
