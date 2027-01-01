"""Small placement fixtures. No generated rigs, outfit cache or renderer."""

from collections import Counter
from dataclasses import replace
from importlib import import_module
from pathlib import Path

import numpy as np
import pytest
import trimesh
from robocup_synth.assets import Asset
from robocup_synth.fields import FIELDS
from robocup_synth.inputs import Inputs
from robocup_synth.recipe import Allocation
from robocup_synth.records import (
    SPLITS,
    CameraPose,
    Condition,
    FootView,
    Frame,
    Scene,
)
from robocup_synth.scene import audit, place, redraw, schedule
from robocup_synth.scene.feet import Contact, clear, fits
from robocup_synth.scene.hall.floor import Floor, rectangle
from robocup_synth.scene.observer import (
    MOUNT,
    attach,
    measurements,
    options,
    sample,
)
from robocup_synth.scene.place import Planner
from robocup_synth.scene.plays import play, roles
from robocup_synth.scene.rig import Rig
from robocup_synth.scene.robots import (
    PHASES,
    Geometry,
    Player,
    _candidate,
    _opponent,
    _roster,
    assign,
    catalog,
    jerseys,
    phases,
    players,
    pool,
)
from robocup_synth.scene.schedule import RARE_POSES
from robocup_synth.scene.venue import Venue
from scipy.spatial.transform import Rotation

CONDITION = Condition(
    "stadium", 1, "ordinary", "k1_dark", "stadium_01", "spray", 0, 0
)
FRAME = Frame(
    "match",
    "small",
    0,
    100,
    "train",
    CONDITION,
    "positive",
    "pass",
    3,
    1,
    "K1",
    "classic",
    None,
)
CAMERA = CameraPose((0, 0, 0.82), (0.5, -0.5, 0.5, -0.5), 12, 0)


@pytest.fixture
def venue(tmp_path: Path) -> Venue:
    goal = Asset(
        "test",
        "net",
        tmp_path,
        "",
        "",
        {
            "bounds": [[-0.05, -1, 0], [0.65, 1, 1.3]],
            "ball": {"radius": 0.075, "x": 0.39, "y": 0.79},
        },
    )
    floor = Floor([-10, -10, 10, 10])
    floor.take(rectangle(-2, 3, 2, 4))
    return Venue(
        FIELDS["small"],
        goal,
        (),
        (),
        floor,
        (),
        None,
        {},
        {"test": goal}.__getitem__,
    )


@pytest.fixture
def geometry(tmp_path: Path) -> Geometry:
    """Small hulls at the trunk and soles, with a two-axis head."""
    mesh = trimesh.creation.box(extents=[0.1, 0.05, 0.06])
    mesh.export(tmp_path / "link.glb")
    joints = []
    for i in range(22):
        name = f"link{i}"
        parent = "Trunk"
        offset = (0, 0, 0)
        axis = 1
        if i == 0:
            name, offset, axis = "Head_1", (0.0056, 0, 0.2149), 2
        if i == 1:
            name, parent, offset = "Head_2", "Head_1", (0, 0, 0.033)
        if i in (5, 9):
            name = "left_hand_link" if i == 5 else "right_hand_link"
        if i in (15, 21):
            name = "left_foot_link" if i == 15 else "right_foot_link"
            offset = (0, 0.1 if i == 15 else -0.1, -0.50)
        origin = np.eye(4)
        origin[:3, 3] = offset
        joints.append(
            {
                "link": name,
                "parent": parent,
                "axis": axis,
                "origin": origin,
                "limits": [-3.2, 3.2],
            }
        )
    files = dict.fromkeys(
        ["Trunk", "Head_2", "left_foot_link", "right_foot_link"], "link.glb"
    )
    rig = Rig(
        "K1",
        tmp_path,
        {
            "names": catalog().joints,
            "joints": joints,
            "files": files,
            "owners": {n: n for n in files},
            "rods": [],
            "cables": [],
        },
    )
    return Geometry(rig)


def test_roles_jerseys_and_rare_reservations() -> None:
    for size in (2, 3, 5, 7, 11):
        for template in (
            "pass",
            "shot",
            "restart",
            "contest",
            "quiet",
            "open_play",
        ):
            f = replace(FRAME, template=template, team_size=size)
            field = list(roles(f))[: 2 * size]
            assert Counter(team for team, _ in field) == {"a": size, "b": size}
            if template == "pass":
                assert field[:2] == [("a", "kicker"), ("a", "receiver")]
            if template == "shot":
                assert field[1] == ("b", "goalkeeper")
            if template == "contest":
                assert field[1] == ("b", "challenger")
            roster = assign([f], set())[f.name]
            shirts, team, observer = jerseys(f, roster)
            numbers = {
                (p.team, s.split("/")[2])
                for p, s in zip(roster, shirts, strict=True)
            }
            assert len(numbers) == len(roster)
            assert (team, observer.split("/")[2]) not in numbers
    # The same K1 heads two rare-family queues in this mixed roster.
    frames = [
        replace(FRAME, index=i, seed=102 + i, opponent="T2") for i in range(25)
    ]
    groups = assign(frames, set())
    rare = [
        (key, p.family)
        for key, team in groups.items()
        for p in team
        if p.model == "K1" and p.family in RARE_POSES
    ]
    assert set(RARE_POSES) <= {family for _, family in rare}
    assert len({key for key, _ in rare}) >= 4
    for team in groups.values():
        for p in team:
            if p.role == "substitute":
                assert p.family in ("standing", "lying")
            if p.team == "b":
                assert p.model == "T2"


def test_one_layout_hosts_multiple_team_kits() -> None:
    team = _roster(FRAME)
    kits = {
        tuple(jerseys(replace(FRAME, seed=100 + i, index=i), team)[0])
        for i in range(8)
    }
    assert len(kits) == 8


def test_lying_reservations_do_not_accumulate_on_the_sideline() -> None:
    slots = [
        replace(FRAME, index=i, seed=100 + i, template="quiet", team_size=5)
        for i in range(200)
    ]
    teams = assign(slots, set())
    promoted = [
        player.role
        for frame in slots
        for before, player in zip(
            _roster(frame), teams[frame.name], strict=True
        )
        if before.family != "lying" and player.family == "lying"
    ]
    # At most one substitute for ten field players. Allow twice that share.
    assert promoted and promoted.count("substitute") <= len(promoted) / 5


def test_measured_body_meets_the_left_lens_and_floor(
    geometry: Geometry,
) -> None:
    # Force the solve against the neck stops while preserving the raw view.
    geometry.rig.limits[:2] = [[-0.01, 0.01], [-0.01, 0.01]]
    for i, split in enumerate(SPLITS):
        sight = sample(11 + i, 0.26)
        pose, body = attach(
            sight.pose(np.array([1.0, 2.0]), 0.73), split, "a", "", geometry
        )
        assert max(map(abs, body.robot.joints[:2])) == pytest.approx(0.01)
        row = int(body.robot.pose_id.removesuffix("-mirror"))
        assert measurements()["split"][row] == i
        arms = measurements()["joints"][row]
        mirrored = body.robot.pose_id.endswith("-mirror")
        roll = -arms[5] if mirrored else arms[1]
        assert body.robot.joints[3] == pytest.approx(roll)
        assert MOUNT[:3, 3].tolist() == [0.05987, 0.035, 0.09277]
        mount = body.links["Head_2"] @ MOUNT
        np.testing.assert_allclose(mount[:3, 3], pose.position)
        raw = Rotation.from_quat(pose.rotation, scalar_first=True).as_matrix()
        np.testing.assert_allclose(mount[:3, :3], raw, atol=1e-8)
        assert raw[2, 0] == pytest.approx(-np.sin(sight.roll))
        assert raw[2, 2] == pytest.approx(-np.sin(sight.pitch))
        assert body.low[2] == pytest.approx(0, abs=1e-7)


def test_anchor_and_exposure_share_the_kick(
    venue: Venue, geometry: Geometry
) -> None:
    frame = replace(FRAME, target="small_ball_near_feet")
    team = assign([frame], set())[frame.name]
    tactic = play(frame, venue, frame.seed)
    result = players(tactic, venue, frame.seed, team, {"K1": geometry})
    assert result
    cast, ball, _, _ = result
    assert ball and ball.position[:2] == tuple(tactic.anchor)
    kicker = cast[0].robot
    row = catalog().poses[int(kicker.pose_id)]
    assert row.family == "kicking" and row.split == frame.split
    assert row.ball_radius == pytest.approx(ball.radius)
    assert row.ankle_distance <= 0.35
    assert row.ball_position is not None and row.ball_velocity is not None
    rotation = Rotation.from_quat(
        kicker.rotation, scalar_first=True
    ).as_matrix()
    turn = rotation @ row.root[:3, :3].T
    predicted = turn @ row.ball_position
    np.testing.assert_allclose(
        predicted[:2] + kicker.position[:2], ball.position[:2]
    )
    if np.linalg.norm(row.ball_velocity) >= 0.05:
        np.testing.assert_allclose(turn @ row.ball_velocity, ball.velocity)
        assert ball.position[2] == pytest.approx(predicted[2])
    for body in cast:
        assert not any(body.touches(b) for b in cast if body is not b)
        assert venue.floor.free(rectangle(*body.low[:2], *body.high[:2]))
    receiver = cast[1]
    inside = replace(ball, position=receiver.robot.position)
    assert not receiver.clear(venue, [], inside)
    assert cast[0].touches(cast[0])
    assert not cast[0].clear(venue, [cast[0]], ball)
    venue.floor.take(rectangle(*cast[0].low[:2], *cast[0].high[:2]))
    assert not cast[0].clear(venue, [], ball)


def test_lying_opponent_balances_on_rigid_links(geometry: Geometry) -> None:
    rig = geometry.rig
    rig.robot_type = "T2"
    rig.origins[15, 0, 3] = -0.04
    rig.origins[21, 0, 3] = -0.02
    rig.cables = [
        {
            "parent": "Trunk",
            "target": "Trunk",
            "points": [[0, 0, 0.2], [-0.1, 0, 0.1], [0, 0, 0]],
            "weights": [1, 0, 0],
            "bind": np.eye(4),
            "bezier": True,
            "length": 0.02,
            "count": 24,
        }
    ]
    for i in range(24):
        rig.meshes[f"loom_0_{i}"] = trimesh.creation.box([0.01, 0.01, 0.02])
    player = Player("b", "defender", "T2", "lying")
    robot, _ = _candidate(geometry, player, 0, "", np.zeros(2), 0.7, None, 6)
    body = Geometry(rig).body(robot)
    links = rig.transforms(body.robot)
    for name, mesh in rig.meshes.items():
        frame = links[name]
        low = (mesh.vertices @ frame[2, :3]).min() + frame[2, 3]
        assert low >= -0.002
        if name in ("left_foot_link", "right_foot_link", "Head_2"):
            assert low <= 0.002 + 1e-9
        if name.startswith("loom_"):
            assert low > 0.002


def test_grounding_is_independent_of_worker_history(geometry: Geometry) -> None:
    geometry.rig.robot_type = "T2"
    player = Player("b", "defender", "T2", "lying")
    for yaw in (0.0, 0.1, 0.3, 0.8):
        robot, _ = _candidate(
            geometry, player, 0, "", np.zeros(2), yaw, None, 0
        )
        fresh = Geometry(geometry.rig).body(robot)
        assert geometry.body(robot).robot == fresh.robot


def test_opponent_poses_are_disjoint_across_splits(geometry: Geometry) -> None:
    rig = geometry.rig
    rig.names = ("left_shoulder_roll_joint", "right_shoulder_roll_joint")
    seen = {}
    for family, count in PHASES.items():
        player = Player("b", "defender", "T2", family)
        for split in SPLITS:
            rows = phases(family, split)
            assert len(rows) == count
            for row in rows:
                _, joints = _opponent(rig, player, row)
                key = tuple(joints.round(8))
                assert seen.setdefault(key, split) == split


def test_kick_pools_never_borrow_from_another_split() -> None:
    for split in SPLITS:
        for field in FIELDS.values():
            for speed in ("foot", "ball"):
                rows = pool(split, "kicking", field.ball_radius, speed)
                assert rows
                for index in rows:
                    row = catalog().poses[index]
                    assert row.split == split and row.ankle_distance <= 0.35
                    assert row.ball_radius == pytest.approx(field.ball_radius)
                    if speed == "foot":
                        assert row.foot_speed >= 1.5
                    else:
                        assert row.ball_velocity is not None
                        assert np.linalg.norm(row.ball_velocity) >= 1


def test_fit_rejects_high_crop_and_occlusion(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pose = replace(
        CAMERA, position=(0.0, 0.0, 0.0), rotation=(1.0, 0.0, 0.0, 0.0)
    )
    center = np.array([0.0, 0.0, 3.0])
    assert fits(pose, center, center, 0.075, small=True)
    # Both views now cover the lower foot. At the top the small stereo
    # view still has room for a ball radius where the large one does not.
    assert fits(pose, center, np.array([0, 2.7, 3]), 0.075, small=True)
    assert not fits(pose, center, np.array([0, -3.18, 3]), 0.075, small=True)
    assert not fits(pose, center / 2, center, 0.075, small=True)
    obstacle = np.array([[[-1, -1, 1], [1, 1, 2]]])
    assert not clear(np.zeros(3), center, obstacle)
    assert clear(np.zeros(3), center, obstacle + np.array([3, 0, 0]))
    assert clear(np.zeros(3), center, obstacle + np.array([0, 0, 3]))
    empty = np.empty((0, 2, 3))
    foot = FootView("robot_0", accepted=True)
    contact = Contact(center, 0.075, center, foot, empty, empty, empty, center)
    feet = import_module("robocup_synth.scene.feet")
    for overlap in (0.119, 0.12, 0.34, 0.341):
        monkeypatch.setattr(feet, "_overlap", lambda *_, value=overlap: value)
        assert contact.visible(pose) == (overlap in (0.12, 0.34))


def test_audit_rejects_mixed_episodes_and_missing_rare_poses(
    venue: Venue, geometry: Geometry
) -> None:
    scene = play(FRAME, venue, FRAME.seed)
    roster = assign([FRAME], set())[FRAME.name]
    result = players(scene, venue, FRAME.seed, roster, {"K1": geometry})
    assert result
    bodies, ball, _, _ = result
    robots = tuple(b.robot for b in bodies)
    draw = Scene(FRAME, CAMERA, robots, (), (), ball, None)
    audit([draw])
    with pytest.raises(ValueError):
        audit([replace(draw, frame=replace(FRAME, split="test"))])
    with pytest.raises(ValueError):
        audit([replace(draw, robots=robots[1:])])
    with pytest.raises(ValueError):
        audit(
            [
                replace(
                    draw, robots=(replace(robots[0], episode=999), *robots[1:])
                )
            ]
        )
    # Twenty scenes in one layout require at least one of each rare family.
    with pytest.raises(ValueError, match=r"random|falling|getting_up|lying"):
        audit([replace(draw, frame=replace(FRAME, index=i)) for i in range(20)])


def test_shoe_pair_keeps_both_slots(
    venue: Venue,
    geometry: Geometry,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    empty = replace(FRAME, mode="background", template="quiet", ball_asset=None)
    slots = [replace(empty, index=i, seed=100 + i) for i in range(25)]
    slots[0] = replace(FRAME, template="quiet")
    slots[1] = replace(slots[1], mode="no_ball")
    path = tmp_path / "shoes.glb"
    shoe = trimesh.creation.box(extents=[0.16, 0.27, 0.1])
    shoe.apply_translation([0, 0, 0.05])
    shoe.export(path)
    asset = Asset(
        "visitor",
        "human",
        path,
        "",
        "",
        {
            "bounds": shoe.bounds.tolist(),
            "pose": "stand",
            "roles": ["crossing"],
            "detail": "near",
            "footwear": "runner",
            "stoppage_only": False,
        },
    )
    module = import_module("robocup_synth.scene.place")
    inputs = Inputs((), {}, "")
    planner = Planner(
        inputs.assets.__getitem__, {"K1": geometry}, {asset.id: asset}
    )
    monkeypatch.setattr(module, "_planner", lambda *_: planner)
    monkeypatch.setattr(module, "build", lambda *_: venue)
    monkeypatch.setattr(module, "populate", lambda *_: ())
    scenes = place(slots, inputs, tmp_path)
    assert [s.frame.name for s in scenes] == [f.name for f in slots]
    source, partner = scenes[:2]
    assert source.shoe_pair and source.ball
    pair = source.shoe_pair
    assert (
        pair.source_id == slots[0].name
        and pair.person_id == source.people[0].id
    )
    assert (
        np.linalg.norm(np.subtract(pair.foot_m[:2], source.ball.position[:2]))
        > source.ball.radius
    )
    assert partner.frame.name == slots[1].name and not partner.ball
    assert partner.people == source.people and partner.camera == source.camera
    assert partner.shoe_pair == pair
    with pytest.raises(ValueError):
        audit([source, replace(partner, camera=CAMERA), *scenes[2:]])
    with pytest.raises(ValueError):
        redraw((partner,), 1, inputs, tmp_path)
    other, new = redraw((partner, source), 1, inputs, tmp_path)
    assert new.camera != source.camera and new.camera == other.camera
    assert new.frame == source.frame and other.frame == partner.frame
    assert [r.family for r in new.robots] == [r.family for r in source.robots]
    audit([new, other, *scenes[2:]])


def test_airborne_contact_keeps_the_same_camera_range(venue: Venue) -> None:
    frame = replace(FRAME, target="small_ball_near_feet")
    ball = play(frame, venue, frame.seed).ball
    assert ball
    resting = replace(ball, position=(0, 0, ball.radius))
    lifted = replace(ball, position=(0, 0, ball.radius * 2))
    ground, _ = next(options(frame, frame.seed, venue, [], resting))
    airborne, _ = next(options(frame, frame.seed, venue, [], lifted))
    assert ground.position[:2] == airborne.position[:2]
    assert 36 <= np.linalg.norm(ground.position[:2]) / ball.radius <= 46


def test_shoe_shortfall_in_a_small_split() -> None:
    draw = Allocation("test", "stadium", 610000012, 32, ("classic",))
    batch = [
        f
        for f in schedule.frames(draw)
        if f.division == "small" and f.split == "train"
    ]
    ((name, partner),) = schedule.shoe_matches(batch).items()
    source = next(f for f in batch if f.name == name)
    assert source.condition.layout == partner.condition.layout
    assert partner.mode == "no_ball" and partner in batch
