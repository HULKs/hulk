"""Plan and resume a generated pitch without a native renderer."""

import sys
from dataclasses import replace
from importlib import import_module
from pathlib import Path
from shutil import copytree
from unittest.mock import Mock

import numpy as np
import pytest
import trimesh
import yaml
from robocup_synth import PROJECT, population, scene
from robocup_synth.assets import Asset
from robocup_synth.inputs import resolve_inputs
from robocup_synth.plan import Plan
from robocup_synth.recipe import load_recipe
from robocup_synth.records import CameraPose, Frame, Scene
from robocup_synth.runner import _groups, _Run
from robocup_synth.scene import feet, rig
from robocup_synth.scene.hall.floor import footprint, rectangle
from robocup_synth.scene.observer import MOUNT, camera, options
from robocup_synth.scene.place import Draw, Planner
from robocup_synth.scene.plays import play
from robocup_synth.scene.robots import Geometry, Player, _candidate, assign
from robocup_synth.scene.venue import Venue, build
from splat_fixture import FIELD, PILLAR, index, write_pitch
from test_actors import geometry as geometry

EXAMPLE = PROJECT / "recipes/capture-example.yaml"


@pytest.fixture
def pitch(tmp_path: Path) -> Path:
    root = tmp_path / "pitch"
    write_pitch(root)
    return root


def test_lying_opponent_on_relief(pitch: Path, geometry: Geometry) -> None:
    inputs = resolve_inputs(EXAMPLE, [pitch])
    capture = inputs.captures["morning"][1]
    venue = Venue.measured(capture, inputs.assets.__getitem__)
    geometry.rig.robot_type = "T2"
    player = Player("b", "defender", "T2", "lying")
    robot, _ = _candidate(geometry, player, 0, "", np.zeros(2), 0.6, None, 6)
    body = geometry.body(robot, venue)
    links = geometry.rig.transforms(body.robot)
    for name in ("left_foot_link", "right_foot_link", "Trunk"):
        mesh = geometry.rig.meshes[name]
        frame = links[name]
        xyz = mesh.vertices @ frame[:3, :3].T + frame[:3, 3]
        gap = xyz[:, 2] - capture.survey.height_at(xyz[:, :2])
        assert gap.min() == pytest.approx(0, abs=1e-5)


def test_training_only(pitch: Path, tmp_path: Path) -> None:
    default = resolve_inputs(None, [pitch])
    preview = population.schedule(default, smoke=True)
    assert [f.condition.venue for f in preview] == [
        "stadium",
        "convention-hall",
        "capture",
        "capture",
    ]
    assert [spec.appearance for spec, _ in default.captures.values()] == [
        "day",
        "night",
    ]
    path = tmp_path / "recipe.yaml"
    text = EXAMPLE.read_text().replace("small", "medium", 1)
    path.write_text(text)
    inputs = resolve_inputs(path, [pitch])
    slots = population.schedule(inputs)
    assert len(slots) == 100
    assert {f.split for f in slots} == {"train"}
    assert {f.condition.venue for f in slots} == {"capture"}
    assert all(not f.close_play for f in slots)
    assert population.schedule(inputs, smoke=True) == (slots[0], slots[50])
    assert slots[0].division == "medium" and slots[0].seed == 1100000
    assert slots[50].division == "small"
    assert inputs.captures["morning"][1] is inputs.captures["evening"][1]
    assert inputs.captures["morning"][1].manifest.field == FIELD
    plan = Plan("fake", "", "", slots, volumes={f.name: "v" for f in slots})
    for f in slots[:2]:
        plan.history[f.name] = [{"failed": f.name}]
    assert population._reserve(plan, (slots[50].name,), slots[50].name) == 0
    with pytest.raises(RuntimeError, match="Too many"):
        population._reserve(plan, (slots[2].name,), slots[2].name)
    for bad in (
        text.replace("medium", "medium, split: val"),
        text.replace("medium", "medium, people: true"),
        text.replace("evening", "morning"),
        text.replace("2000000", "1100001"),
        text.replace("night", "day"),
    ):
        path.write_text(bad)
        with pytest.raises(ValueError):
            load_recipe(path)
    path.write_text(text.replace("night", "dawn"))
    with pytest.raises(ValueError, match="appearance"):
        resolve_inputs(path, [pitch])
    data = yaml.safe_load((pitch / "venue.yaml").read_text())
    data["field"]["ball_radius"] = 0.081
    index(pitch, data)
    with pytest.raises(ValueError, match="kicking"):
        resolve_inputs(EXAMPLE, [pitch])
    manifest = pitch / "manifest.tsv"
    rows = manifest.read_text().splitlines(keepends=True)
    manifest.write_text("".join(r for r in rows if "west.ply" not in r))
    with pytest.raises(ValueError, match=r"west\.ply"):
        resolve_inputs(EXAMPLE, [pitch])


def _empty(frame: Frame, x: float) -> Scene:
    pose = CameraPose((x, 0, 0.8), (1, 0, 0, 0), frame.seed, -1)
    return Scene(frame, pose, (), (), (), None, None)


def test_batch_partition(
    pitch: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    inputs = resolve_inputs(EXAMPLE, [pitch])
    frame = next(
        f for f in population.schedule(inputs) if f.mode == "background"
    )
    day = replace(frame, allocation="morning")
    draws = tuple(
        _empty(replace(day, index=i), x)
        for i, x in enumerate((-3.0, -2.0, -2.01, 0.0))
    )
    slots = tuple(s.frame for s in draws)
    monkeypatch.setattr(population, "schedule", lambda *_a, **_kw: slots)
    monkeypatch.setattr(scene, "place", lambda *_a, **_kw: draws)
    plan, pairs = population.open_plan(
        tmp_path, inputs, "fake", smoke=False, workers=1
    )
    full = list(_groups(plan, pairs, range(4)))
    west, east = full
    assert west == tuple(f.name for f in slots[::2])
    assert east == tuple(f.name for f in slots[1::2])
    resumed, _ = population.open_plan(
        tmp_path, inputs, "fake", smoke=False, workers=1
    )
    run = _Run(tmp_path, resumed, pairs, range(1))
    run.pending.remove(slots[0].name)
    job = run.batch(west)
    assert [path.name for path in job.assembly] == [
        plan.scenes[n] for n in west
    ]
    assert job.frames == slots[2:3]
    capture = inputs.captures["morning"]
    solids = capture[1].survey.solids
    solids["supports_display_panel"] = solids.pop("pillar")
    site = build(day, inputs.assets.__getitem__, capture)
    assert not site.floor.free(rectangle(-0.02, -0.02, 0.02, 0.02) + PILLAR)
    assert len(site.blockers()) == 3
    prepared = scene.assemble(draws[1::2], inputs, tmp_path)
    assert prepared.layout.capture == inputs.captures["morning"][1].select(
        "day", draws[1].camera.position
    )
    assert prepared.layout.field == FIELD and not prepared.layout.lighting
    parts = {s.part.name: s.part for s in prepared.layout.instances}
    assert all(s.mesh is None for s in prepared.layout.instances)
    assert set(parts) == {
        "ground",
        "markings",
        *inputs.captures["morning"][1].survey.solids,
    }
    assert parts["post_-1_1"].owner_link == "post"
    assert parts["crossbar_1"].owner == "goal_1"
    assert parts["supports_display_panel"].owner == "environment"
    with pytest.raises(ValueError, match="cross capture volumes"):
        scene.assemble(draws, inputs, tmp_path)
    population.save_inputs(tmp_path, inputs)
    name = slots[0].name
    monkeypatch.setattr(scene, "redraw", lambda *_: (_empty(slots[0], 0),))
    population.redraw(tmp_path, (name,), "retry")
    population.redraw(tmp_path, (name,), "move east")
    moved = Plan.load(tmp_path)
    assert moved.volumes[name] == moved.volumes[slots[1].name]
    # The east job may already be queued when the west camera moves.
    assert list(_groups(moved, pairs, range(1, 4))) == [east]
    assert list(_groups(moved, pairs, range(1))) == [(n,) for n in west]
    resumed.volumes[slots[0].name] = resumed.volumes[slots[1].name]
    resumed.save(tmp_path)
    with pytest.raises(ValueError, match="frozen cameras"):
        population.open_plan(tmp_path, inputs, "fake", smoke=False, workers=1)
    with pytest.raises(ValueError):
        scene.audit(
            [replace(draws[0], frame=replace(day, split="test"))],
            {"morning": FIELD},
        )


def test_resume_identity(pitch: Path, tmp_path: Path) -> None:
    data = yaml.safe_load((pitch / "venue.yaml").read_text())
    data["response"]["detail"] = {"pitch": 0.01, "contrast": 1}
    np.savez(pitch / "detail.npz", detail=np.zeros((4, 4), np.int8))
    index(pitch, data)
    original = resolve_inputs(EXAMPLE, [pitch])
    stamp = population.fingerprint(original)
    for name in ("venue.yaml", "survey.npz", "main.ply", "detail.npz"):
        root = copytree(pitch, tmp_path / name)
        assert population.fingerprint(resolve_inputs(EXAMPLE, [root])) == stamp
        path = root / name
        if name == "venue.yaml":
            changed = yaml.safe_load(path.read_text())
            changed["appearances"]["night"]["flux"] *= 2
        else:
            changed = data
            if name == "main.ply":
                path.write_bytes(
                    path.read_bytes()[:-4] + np.float32(0.1).tobytes()
                )
            else:
                with np.load(path) as arrays:
                    values = dict(arrays)
                values["heights" if name == "survey.npz" else "detail"] += 1
                np.savez(path, **values)
        index(root, changed)
        assert population.fingerprint(resolve_inputs(EXAMPLE, [root])) != stamp


def test_measured_placement(
    pitch: Path,
    tmp_path: Path,
    geometry: Geometry,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    inputs = resolve_inputs(EXAMPLE, [pitch])
    spec, capture = inputs.captures["morning"]
    spec = replace(spec, division="medium", people=1, companion=1, socks=1)
    frame = replace(
        population.schedule(inputs)[0],
        division="medium",
        template="pass",
        mode="positive",
        target=None,
        opponent="K1",
        team_size=3,
        ball_asset="classic",
    )
    venue = build(frame, inputs.assets.__getitem__, (spec, capture))
    asset = _visitor(tmp_path)
    friend = replace(
        asset,
        id="friend",
        measurements={
            **asset.measurements,
            "identity": "friend",
            "person": "visitor_2",
            "footwear": "sock",
        },
    )
    clothes = {a.id: a for a in (asset, friend)}
    monkeypatch.setattr(rig, "model", lambda *_: geometry.rig)
    planner = Planner(venue.lookup, {"K1": geometry}, clothes)
    request = Draw(frame, assign([frame], set())[frame.name], None)
    draw = planner.scene(request, venue)
    scene.audit([draw], {frame.allocation: FIELD})
    assert draw.observer and draw.ball and draw.robots[0].role == "kicker"
    assert draw.ball.radius == FIELD.ball_radius
    assert draw.ball.position[2] >= draw.ball.radius + venue.height_at(
        np.array(draw.ball.position[:2])
    )
    assert [p.asset_id for p in draw.people] == ["friend", "visitor"]
    assert not draw.neighbours and not draw.props
    for p in draw.people:
        delta = np.subtract(p.position[:2], draw.camera.position[:2])
        assert np.linalg.norm(delta) >= 1.15
        polygon = footprint(asset.bounds, p.position, p.yaw)
        assert venue.floor.free(polygon)
        assert (abs(polygon) < [FIELD.length / 2, FIELD.width / 2]).all()
        assert p.position[2] == pytest.approx(
            capture.survey.height_at(polygon).max()
        )
    for r in (*draw.robots, draw.observer):
        links = geometry.rig.transforms(r)
        cloud = np.vstack(
            [
                mesh.vertices @ links[k][:3, :3].T + links[k][:3, 3]
                for k, mesh in geometry.rig.meshes.items()
            ]
        )
        assert np.min(
            cloud[:, 2] - capture.survey.height_at(cloud[:, :2])
        ) == pytest.approx(0, abs=1e-8)
    np.testing.assert_allclose(
        (geometry.rig.links(draw.observer)["Head_2"] @ MOUNT)[:3, 3],
        draw.camera.position,
    )
    raised = replace(draw.camera, position=(0, 0, 1.995))
    assert feet._measured_eye(venue, geometry, None, raised) is None
    assert not venue.ball_clear(replace(draw.ball, position=(*PILLAR, 0.1)))
    mouth = (FIELD.length / 2, 0, FIELD.ball_radius + 0.03)
    assert venue.ball_clear(replace(draw.ball, position=mouth))
    goal = replace(frame, target="goal_mouth", template="open_play")
    attempts = [play(goal, venue, i).ball for i in range(60)]
    inside = [
        b for b in attempts if b and abs(b.position[0]) > FIELD.length / 2
    ]
    assert inside and all(venue.ball_clear(b) for b in inside)
    review = Mock()
    review.avoid.side_effect = lambda _v, _a, pose: pose == draw.camera
    monkeypatch.setitem(sys.modules, "robocup_synth.captures.review", review)
    capture.survey.doubts["line"] = np.zeros((2, 3))
    retry = planner.scene(request, venue)
    assert retry.camera != draw.camera
    review.avoid.assert_called_with(capture, spec.appearance, retry.camera)


def _visitor(tmp_path: Path) -> Asset:
    mesh = trimesh.creation.box(extents=[0.16, 0.24, 0.1])
    mesh.apply_translation([0, 0, 0.05])
    path = tmp_path / "visitor.glb"
    mesh.export(path)
    return Asset(
        "visitor",
        "human",
        path,
        "",
        "",
        {
            "bounds": mesh.bounds.tolist(),
            "identity": "visitor",
            "person": "visitor",
            "pose": "stand",
            "roles": ["crossing"],
            "detail": "near",
            "recipe": "walk",
            "footwear": "runner",
            "stoppage_only": False,
        },
    )


def test_linked_redraw(
    pitch: Path,
    tmp_path: Path,
    geometry: Geometry,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    inputs = resolve_inputs(EXAMPLE, [pitch])
    spec, capture = inputs.captures["morning"]
    spec = replace(spec, people=0)
    inputs = replace(
        inputs, allocations=(replace(inputs.allocations[0], venue=spec),)
    )
    asset = _visitor(tmp_path)
    planner = Planner(
        inputs.assets.__getitem__,
        {"K1": geometry},
        {asset.id: asset},
        inputs.captures,
    )
    placement = import_module("robocup_synth.scene.place")
    monkeypatch.setattr(placement, "_planner", lambda *_: planner)
    monkeypatch.setattr(rig, "model", lambda *_: geometry.rig)
    f = replace(
        population.schedule(inputs)[0],
        mode="positive",
        target=None,
        template="quiet",
        ball_asset="classic",
        opponent="K1",
    )
    empty = replace(f, mode="background", ball_asset=None)
    slots = (
        f,
        replace(empty, index=1, mode="no_ball"),
        *(replace(empty, index=i) for i in range(2, 25)),
    )
    monkeypatch.setattr(population, "schedule", lambda *_a, **_kw: slots)
    plan, pairs = population.open_plan(
        tmp_path, inputs, "fake", smoke=False, workers=1
    )
    population.save_inputs(tmp_path, inputs)
    first, partner, *_ = population.load_draws(tmp_path, plan)
    assert first.shoe_pair and first.ball and first.people == partner.people
    assert first.camera == partner.camera and not partner.ball
    xy = np.array(first.ball.position[:2])
    assert first.ball.position[2] == pytest.approx(
        first.ball.radius + capture.survey.height_at(xy)
    )
    assert first.shoe_pair.foot_m[2] >= first.people[0].position[2]
    names = pairs[f.name]
    population.redraw(tmp_path, (names[1],), "retry")
    x = 0 if first.camera.position[0] < -2 else -3
    eye = replace(first.camera, position=(x, 0, 0.8))
    monkeypatch.setattr(
        scene,
        "redraw",
        lambda group, *_: tuple(replace(s, camera=eye) for s in group),
    )
    with monkeypatch.context() as context:
        context.setattr(population, "_withdraw", lambda *_: None)
        population.redraw(tmp_path, (names[1],), "again")
        assert Plan.load(tmp_path).pending == names
    resumed, _ = population.open_plan(
        tmp_path, inputs, "fake", smoke=False, workers=1
    )
    assert not resumed.pending
    assert all(plan.volumes[n] != resumed.volumes[n] for n in names)
    groups = list(_groups(resumed, pairs, range(len(slots))))
    assert [set(g) for g in groups if names[0] in g] == [set(names)]


def test_capture_batches_amortize_scene_load(
    pitch: Path, tmp_path: Path
) -> None:
    recipe = tmp_path / "pairs.yaml"
    recipe.write_text(
        EXAMPLE.read_text().replace("per_field: 50", "per_field: 25")
    )
    slots = population.schedule(resolve_inputs(recipe, [pitch]))
    plan = Plan("fake", "", "", slots, volumes={f.name: "v" for f in slots})
    jobs = _groups(plan, {}, range(len(slots)))
    assert sorted(map(len, jobs)) == [8, 8, 8, 8, 9, 9]


def test_background_sees_survey(pitch: Path) -> None:
    inputs = resolve_inputs(EXAMPLE, [pitch])
    frame = replace(
        population.schedule(inputs)[0],
        mode="background",
        index=0,
        ball_asset=None,
    )
    venue = build(
        frame, inputs.assets.__getitem__, inputs.captures[frame.allocation]
    )
    pose, _ = next(options(frame, frame.seed, venue, [], None))
    view = camera(pose, 544, 448)
    bottom = view.rays(np.array([[272, 448]])) @ view.world_to_camera[:3, 2]
    assert bottom.item() < 0
