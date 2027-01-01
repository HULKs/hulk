"""Contract between the hall planner, crowd and renderer."""

import json
from dataclasses import replace
from pathlib import Path

import numpy as np
import pytest
import trimesh
from robocup_synth import gltf
from robocup_synth.assets import Asset
from robocup_synth.scene.hall.floor import (
    Floor,
    floor_for,
    footprint,
    rectangle,
    seat_people,
)
from robocup_synth.scene.hall.meshes import Kit
from robocup_synth.scene.hall.plan import plan_hall
from robocup_synth.scene.hall.structure import Structure, pose
from trimesh.visual import TextureVisuals
from trimesh.visual.material import PBRMaterial


def _record(name: str) -> Asset:
    half = 2 if name.startswith("hall_") else 0.25
    height = 0.015 if name == "cables_1" or name.startswith("floor_tape") else 1
    return Asset(
        name,
        "prop",
        Path(name),
        "fixture",
        "test",
        {
            "bounds": [[-half, -0.2, 0], [half, 0.2, height]],
            "triangles": 480,
            "emitter": {
                "size": [1, 0.5],
                "z": -0.1,
                "round": name.endswith("highbay"),
                "corners": [[-1, 0, 1], [1, 0, 1], [1, 0, 2], [-1, 0, 2]],
            },
        },
    )


def _plan(variant: int) -> dict:
    layout = {
        "field": "small",
        "split": "train",
        "variant": variant,
        "instances": [],
        "assets": {},
    }
    plan_hall(layout, 611000000, ["stadium_01", "park"], _record)
    return json.loads(json.dumps(layout["hall"]))


def test_layout_diversity_and_clearance() -> None:
    halls = [_plan(i) for i in range(8)]
    assert halls[0] == _plan(0)
    assert {h["type"] for h in halls} == {"tent", "trade", "columns"}
    assert any(h["neighbours"] for h in halls)
    assert any(h["screens"] for h in halls)
    for h in halls:
        assert h["sky"] == "park"
        assert h["dressing_triangles"] <= 160_000
        floor = Floor(h["rect"], margin=0)
        for center in [(0, 0), *h["neighbours"]]:
            floor.take(rectangle(-5.5, -4, 5.5, 4) + center)
        for _, box in h["structure"]:
            floor.take(np.array(box))
        for name, x, y, yaw in h["dressing"]:
            if _record(name).bounds[1][2] > 0.03:
                box = footprint(_record(name).bounds, [x, y], yaw)
                assert floor.free(box, -0.001)
                floor.take(box)
        for space in h["free_space"]:
            if space["kind"] == "standing":
                assert floor.free(np.array(space["polygon"]), 0.05)
            else:
                assert len(space["seats"]) == 21
                front = min(z for x, y, z in space["seats"])
                assert front - 0.4525 == pytest.approx(-0.005)
        room = Structure(h)
        assert all(z > 2.2 for _, _, z in room.light_grid())
        if h["day_side"]:
            ray = room.sunbeam(np.random.default_rng(42))
            assert ray[2] < 0
            assert np.linalg.norm(ray) == pytest.approx(1)


def test_walkable_floor_excludes_power_strips_and_neighbouring_pitches() -> (
    None
):
    hall = {
        "rect": [-30, -20, 30, 20],
        "neighbours": [[20, 0]],
        "structure": [],
        "dressing": [["cables_1", 8, 0, 0], ["cables_2", 10, 0, 0]],
    }
    layout = {"field": "small", "hall": hall, "instances": []}
    floor = floor_for(layout, _record)
    body = rectangle(-0.2, -0.2, 0.2, 0.2)
    assert floor.free(body + np.array([8, 0]))
    for x in (0, 10, 20, 29.6):
        assert not floor.free(body + np.array([x, 0]))


def test_seats_and_named_reservations() -> None:
    layout = {
        "field": "small",
        "instances": [
            {
                "kind": "table",
                "side": 0,
                "id": "desk",
                "position": [0.0, -5.0, 0.0],
                "footprint": rectangle(-0.7, -5.3, 0.7, -4.7).tolist(),
            },
            {
                "kind": "person",
                "side": 0,
                "position": [0.0, -6.0, 0.0],
                "yaw": 0.0,
            },
        ],
    }
    slots, kept = seat_people(layout, _record)
    official = slots[0]
    assert official["table_id"] == "desk"
    assert kept[1]["id"] == official["seat_id"]
    assert kept[1]["position"] == official["position"]
    assert [s["role"] for s in slots[1:]] == ["team_b", "team_b"]
    floor = Floor([-10, -10, 10, 10])
    seat = np.array(official["position"])
    body = rectangle(-0.3, -0.3, 0.3, 0.3) + seat[:2]
    floor.take(
        np.array(kept[1]["footprint"]), official["seat_id"], support=True
    )
    assert not floor.free(body)
    assert floor.free(body, ignore=(official["seat_id"],))
    assert floor.free(body, seat=seat)
    floor.take(body)
    assert not floor.free(body, seat=seat)


def test_textured_batches_and_emitters(tmp_path: Path) -> None:
    mesh = trimesh.creation.box(extents=[4.0, 0.30, 0.035])
    mesh.apply_translation([0, 0.55, 0.42])
    mesh.visual = TextureVisuals(
        uv=np.zeros((len(mesh.vertices), 2)), material=PBRMaterial()
    )
    path = tmp_path / "box.glb"
    mesh.export(path)
    kit = Kit(lambda name: replace(_record(name), path=path))
    assert kit.module("bleacher").mesh.bounds[1, 2] == pytest.approx(0.4525)
    h = _plan(0)
    h["screens"] = [[2, 0, 0, 0]]
    parts = dict(
        kit.build(h, lambda *_: pytest.fail("Unexpected event artwork"))
    )
    assert list(parts) == [
        "hall/shell",
        "hall/dressing",
        "hall/lamps",
        "hall/screens",
        "surround/floor_000",
    ]
    shell, dressing = parts["hall/shell"], parts["hall/dressing"]
    assert isinstance(shell, dict) and isinstance(dressing, dict)
    assert all(np.isfinite(p.mesh.bounds).all() for p in shell.values())
    assert sum(len(p.mesh.faces) for p in dressing.values()) == 12 * len(
        h["dressing"]
    )
    lamps, screens = parts["hall/lamps"], parts["hall/screens"]
    assert isinstance(lamps, gltf.Primitive) and isinstance(
        screens, gltf.Primitive
    )
    assert (lamps.mesh.vertex_normals[:, 2] < 0).all()
    uv = screens.coordinates()
    assert (uv[:, 0].min(), uv[:, 0].max()) == (0.5, 0.75)
    m = pose(2, 3, 4, yaw=0.2, height=7, pitch=0.3)
    batch = kit.merge([("chair", m)])["chair"].mesh
    source = kit.module("chair").mesh
    np.testing.assert_allclose(
        batch.vertices, source.vertices @ m[:3, :3].T + m[:3, 3]
    )
    normals = source.vertex_normals @ np.linalg.inv(m[:3, :3])
    normals /= np.linalg.norm(normals, axis=1, keepdims=True)
    np.testing.assert_allclose(batch.vertex_normals, normals)


def test_large_pitch_and_blocked_power_strip(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from robocup_synth.scene.hall.furniture import Furniture, furnish

    hall = _plan(0)
    hall.update(
        field="large", neighbours=[], structure=[], rect=[-30, -20, 30, 20]
    )
    layout = {"field": "large", "hall": hall, "instances": []}
    floor = floor_for(layout, _record)
    assert not floor.free(rectangle(12.01, 0, 12.05, 0.2))
    assert floor.free(rectangle(12.15, 0, 12.2, 0.2))

    def obstacle(props: Furniture) -> None:
        assert props.put("cables_2", (15, 0), 0)
        assert props.put("chair", (15, 0), 0)

    monkeypatch.setattr(Furniture, "goal_backs", obstacle)
    furnish(layout, Structure(hall), _record, np.random.default_rng(42))
    cable, chair = hall["dressing"][:2]
    assert cable[0] == "cables_2" and chair[0] == "chair"
    assert np.linalg.norm(np.subtract(cable[1:3], chair[1:3])) >= 0.4
