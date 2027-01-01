"""Numerical checks with a generated pitch and a driver-free SDK boundary."""

import os
from dataclasses import replace
from pathlib import Path
from unittest.mock import Mock

import numpy as np
import pytest
import trimesh
from robocup_synth import gltf, staging
from robocup_synth.assets import Asset, load_assets
from robocup_synth.camera import Camera
from robocup_synth.captures import (
    detail,
    light,
    materials,
    probes,
    sensor,
    shadows,
)
from robocup_synth.captures.venue import Patch, Tile, Venue, load_venue
from robocup_synth.captures.visibility import Visibility
from robocup_synth.color import linear
from robocup_synth.prepared import Instance, Layout, PreparedScene
from robocup_synth.recipe import Allocation, Captured
from robocup_synth.records import Ball, CameraPose, Part, Robot, Scene
from robocup_synth.render import image, nyx
from robocup_synth.render.capture import Projection
from robocup_synth.scene.schedule import frames
from splat_fixture import ALIGNMENT, FIELD, write_pitch
from test_nyx import sdk as sdk
from trimesh.visual import TextureVisuals
from trimesh.visual.material import PBRMaterial


@pytest.fixture
def venue(tmp_path: Path) -> Venue:
    root = tmp_path / "pitch"
    write_pitch(root)
    assets, _ = load_assets(root)
    return load_venue(assets.__getitem__, "test")


def _batch(venue: Venue) -> PreparedScene:
    pose = CameraPose((0, 0, 1), (0, 1, 0, 0), 42, -1)
    site = Captured("test", "day", "small")
    frame = next(frames(Allocation("a", site, 42, 1, ("ball",))))
    scene = Scene(frame, pose, (), (), (), None, None)
    parts = (
        Instance(Part("ground", "", "turf", "field", None), None, 0),
        Instance(Part("a", "foot", "robot", "a", "foot"), Path("a.glb"), 0),
    )
    selection = venue.select("day", pose.position)
    layout = Layout(
        (scene,), FIELD, parts, light.lights(venue, selection), selection
    )
    return PreparedScene(
        layout,
        np.tile(np.eye(4), (1, 2, 1, 1)),
        np.ones((1, 2), bool),
        (np.array([[[0, 0, 0], [0.2, 0, 0], [0, 0.1, 0]]], float),),
    )


def test_background(venue: Venue, tmp_path: Path) -> None:
    batch = _batch(venue)
    floor, actor = batch.layout.instances
    ball = replace(actor, part=Part("ball", "", "ball", "ball", None))
    batch = replace(
        batch, layout=replace(batch.layout, instances=(floor, ball))
    )
    sdk = Mock()
    sdk.generate_uuid.return_value = 7
    sdk.float3.side_effect = lambda *xyz: xyz
    sdk.float3_z_up_to_y_up_a.side_effect = lambda v: (v[0], v[2], -v[1])
    sdk.quaternion.side_effect = lambda *q: q
    sdk.quaternion_wxyz_to_xyzw.side_effect = lambda q: (*q[1:], q[0])
    sdk.quaternion_z_up_to_y_up_a.side_effect = lambda q: (
        q[0],
        q[2],
        -q[1],
        q[3],
    )
    _, ids = nyx.Bindings(batch).export(sdk, batch, [], tmp_path)
    assert ids == {7: 2}
    scene = sdk.SceneAsset.return_value
    scene.env_map_resize.assert_called_once_with(0)
    sdk.MaterialAsset.return_value.set_properties.assert_not_called()
    scene.light_field_resize.assert_called_once_with(1)
    field = scene.set_light_field.call_args.args[1]
    assert field.uri == str(venue.splats["main.ply"].path)
    assert field.position == (-1, 0, -2)
    assert field.scale == (0.5,) * 3
    assert field.rotation == (
        0,
        ALIGNMENT.rotation[3],
        0,
        ALIGNMENT.rotation[0],
    )
    lamp = scene.set_light.call_args.args[1]
    assert lamp.point_position == (0, 4, 0)
    assert lamp.unit == sdk.ELightUnit.Candela
    assert lamp.color == (1, 1, 1)
    assert lamp.intensity == 20 and lamp.shadow
    night = venue.select("night", (0, 0, 1))
    assert light.lights(venue, night)["lights"][0]["intensity"] == 5
    # A background-only batch can consist entirely of raster proxies.
    empty = replace(
        batch,
        layout=replace(batch.layout, instances=batch.layout.instances[:1]),
    )
    _, ids = nyx.Bindings(empty).export(sdk, empty, [], tmp_path)
    assert ids == {}
    scene.instance_resize.assert_called_with(0)


def test_meter(venue: Venue, tmp_path: Path) -> None:
    day = venue.select("day", (0, 0, 1))
    room = probes.measured(venue, day, tmp_path)
    np.testing.assert_allclose(
        room.turf(np.zeros((1, 2))), [[0.2, 0.55, 0.18]], atol=1e-6
    )
    assert room.gain == pytest.approx(1.5 * (0.42 / 0.55) ** 0.5)
    loaded = probes.measured(venue, day, tmp_path)
    np.testing.assert_array_equal(room.carpet, loaded.carpet)
    west = probes.measured(venue, venue.select("day", (-3, 0, 1)), tmp_path)
    assert west.carpet[0, 0, 0] > room.carpet[0, 0, 0]
    response = venue.manifest.response.model_copy(
        update={"turf_direction_z": -0.5}
    )
    directional = replace(
        venue, manifest=venue.manifest.model_copy(update={"response": response})
    )
    with pytest.raises(ValueError, match="degree-three"):
        probes.measured(directional, day, tmp_path)


def _projection(batch: PreparedScene, size: int = 64) -> Projection:
    k = np.array(
        [[size, 0, size / 2 - 3], [0, size, size / 2 + 1], [0, 0, 1]], float
    )
    pose = np.diag([1.0, -1.0, -1.0, 1.0])
    pose[2, 3] = 1
    camera = Camera(size, size, 0.03, 100, pose, k)
    native = image.render_camera(camera, 2)
    rgb = np.full((native.height, native.width, 3), 96, np.uint8)
    depth = np.ones((size, size), np.float32)
    parts = {i: item.part for i, item in enumerate(batch.layout.instances, 1)}
    return Projection(
        camera, 2, rgb, depth, np.ones_like(depth, np.uint16), parts
    )


def test_sensor(venue: Venue) -> None:
    p = _projection(_batch(venue), 544)
    values = np.full((544, 544, 3), 100, np.float32)
    values[::2] += 5
    flat = sensor._tone(values, shoulder=False, sharpen=0.25)
    sharp = sensor._tone(values, shoulder=False, sharpen=1.5)
    assert sharp.std() > flat.std() > values.std()
    bright = sensor._tone(values * 2.4, shoulder=True, sharpen=None)
    assert bright.max() < (values * 2.4).max()
    close = sensor._defocus(values, p.camera, p.depth * 0.04)
    assert close.std() < values.std()
    assert sensor._defocus(values, p.camera, p.depth) is values
    neutral = sensor._encode(values)
    assert np.all(neutral[..., 0] == neutral[..., 1])
    swatch = np.zeros_like(values)
    swatch[::2] = [232, 32, 32]
    swatch[1::2] = [32, 32, 232]
    codes = sensor._encode(swatch).astype(float)
    assert np.all(np.abs(codes[0] - codes[1] - 28) < 2)
    assert codes[0, 0, 0] > 120 and codes[0, 0, 2] > 120


def test_cast_and_contact(venue: Venue) -> None:
    batch = _batch(venue)
    batch.transforms[0, 1, :3, 3] = [1, 0, 1]
    floor = shadows.Floor(batch, venue.survey)
    xy = np.array([[1.38, 0.04], [1.05, 0.04]])
    lifted = floor.render(0).sample(xy)
    assert lifted[0] > 0.3 and lifted[1] < 0.01
    batch.transforms[0, 1, 2, 3] = 0.013
    touching = floor.render(0).sample(xy)
    assert touching[1] > 0.7 and touching[0] < 0.01
    batch.active[0, 1] = False
    assert not floor.render(0).amount.any()
    contact = []
    for z in (0.1, 0.2, 0.4, 1.0):
        ball = Ball("test", (0, 0, z), (1, 0, 0, 0), 0.1, (0, 0, 0))
        contact.append(shadows._ball_contact(ball, np.zeros((1, 3)))[0])
    assert np.all(np.diff(contact) < 0) and contact[-1] == 0
    with pytest.raises(ValueError, match=r"Shadow lamp 1.*4.000 m.*4.100 m"):
        floor._cast([np.array([[0, 0, 4.1]])])


def test_transmission(venue: Venue) -> None:
    batch = _batch(venue)
    p = _projection(batch)
    atlas = shadows.Atlas(np.array([-1, -1]), np.full((192, 192), 0.6))
    vis = Visibility(p.depth.copy(), np.zeros_like(p.depth), p.depth.copy())
    vis.foreground[:, 1] = 0.5
    vis.foreground[:, 2] = 1
    vis.alpha[:, 3] = 0.94
    vis.expected_z[:, 4] = np.nan
    room = probes.fit(venue, venue.select("day", (0, 0, 1)))
    rgb = light.composite(
        p, vis, atlas, venue, batch, 0, room, venue.manifest.appearances["day"]
    )
    y = linear(rgb[20, :5, 0] / 255)
    np.testing.assert_allclose(y / y[-1], [0.4, 0.7, 1, 1, 1], atol=0.012)
    assert (p.rgb == 96).all() and (p.depth == 1).all()


def test_dressed_surfaces(tmp_path: Path, venue: Venue) -> None:
    meshes = []
    for i, name in enumerate(("skin", "top", "shoe", "shoe")):
        mesh = trimesh.creation.box(extents=[0.1] * 3)
        mesh.apply_translation([i, 0, 0])
        mesh.visual = TextureVisuals(
            material=PBRMaterial(name=f"kit_{name}", roughnessFactor=i / 4)
        )
        meshes.append(mesh)
    path = tmp_path / "figure.glb"
    trimesh.Scene(meshes).export(path)
    from robocup_synth.render import raster

    assert sorted(name for name, _, _ in raster.outfit(path)) == [
        "shoe",
        "shoe",
        "skin",
        "top",
    ]
    batch = _batch(venue)
    person = Instance(Part("p", "", "person", "p", None), path, 0)
    batch = replace(
        batch,
        layout=replace(
            batch.layout, instances=(person, batch.layout.instances[1])
        ),
    )
    ids = np.array([1, 2, 1, 1])
    labels, _, _ = materials._finishes(
        batch, 0, ids, np.array([0, 0, raster.SKIN, raster.SHOE])
    )
    assert labels.tolist() == [
        materials.FABRIC,
        materials.MATTE,
        materials.SKIN,
        materials.MATTE,
    ]
    rgb = np.full((2, 3), 0.3)
    finish = np.array([materials.SKIN, materials.FABRIC])
    args = (rgb, finish, np.zeros((2, 1)), np.empty((0, 1)), 0.42, None)
    a = materials._response(*args, 1, np.zeros((2, 1)))
    b = materials._response(*args, 1.5, np.zeros((2, 1)))
    assert a[0].max() < a[1].min()
    np.testing.assert_allclose(b, a * [[1.5], [1]])
    batch = _batch(venue)
    p = _projection(batch)
    p.ids[:, 32:] = 2
    p.depth[:, 32:] = 0.7
    y, x = np.indices(p.ids.shape).reshape(2, -1)
    rays = p.camera.rays(np.column_stack((x, y)) + 0.5)
    world = p.camera.pos + p.depth[y, x, None] * (
        rays @ p.camera.world_to_camera[:3, :3]
    )
    normals = materials._normals(p, y, x, world)
    np.testing.assert_allclose(normals[:, 2], 1, atol=1e-5)


def test_panels(venue: Venue) -> None:
    room = probes.fit(venue, venue.select("day", (0, 0, 1)))
    np.testing.assert_allclose(room.panels[0, 5:], 0.11 * 20 / 0.2)
    point = np.zeros((3, 3))
    n = np.array([[0, 0, 1], [1, 0, 0], [0, 0, 1]], float)
    bib = Part("kit", "jersey", "robot", "a", "trunk")
    fabric = materials._finish(bib, "K1")
    trunk = materials._finish(replace(bib, link="Trunk"), "K1")
    assert trunk == materials.MATTE and fabric == materials.BIB
    finish = np.array([materials.HEAD, materials.HEAD, fabric])
    light = materials._reflection(
        room, point, n, np.array([0, 0, 1]), finish, point, 42
    )
    assert light[0].min() > 0 and not light[1:].any()
    xy = np.mgrid[-4:5, -4:5].reshape(2, -1).T * 0.05
    xy = np.vstack([xy, xy + 2])
    xyz = np.column_stack((xy, np.full(len(xy), 4)))
    detected = probes._panels(
        xyz, np.full_like(xyz, 1.2), 4, 8, venue.survey.fixtures
    )
    np.testing.assert_allclose(detected, [[-0.2, 0.2, -0.2, 0.2, 4, 1, 1, 1]])


def test_nearest_room_hit(venue: Venue) -> None:
    room = probes.fit(venue, venue.select("day", (0, 0, 1)))
    xyz = np.array([[1, 0, 0.8], [2, 0, 0.8], [-1, 0, 0.8]])
    maps = probes._maps(xyz, np.eye(3), room.half)
    room = replace(room, maps=maps)
    rays = np.array([[1, 1e-5, 0], [1, -1e-5, 0], [-1, 0, 0]])
    rgb = room.sample(np.zeros_like(xyz), rays)
    np.testing.assert_allclose(rgb, np.eye(3)[[0, 0, 2]], atol=1e-5)


def test_registered_footprint(tmp_path: Path, venue: Venue) -> None:
    p = _projection(_batch(venue))
    pitch = 0.01
    patch = Patch(
        file="window.npz",
        pitch=pitch,
        origin=(1, 2),
        center=(1, 2),
        half_size=(0.4, 0.4),
    )
    point = np.array([[1.01, 2.01, 0]])
    swatch = np.zeros((11, 11, 3), np.float32)
    swatch[4, 6, 0] = 1
    rgb = detail._filtered(p.camera, patch, swatch, point, np.array([0.001]))
    assert rgb[0, 0] > 0.99
    wide = detail._filtered(p.camera, patch, swatch, point, np.array([3.0]))
    assert wide[0, 0] == pytest.approx(1 / 9)
    np.savez(tmp_path / patch.file, rgb=np.full((11, 11, 3), 255, np.uint8))
    np.savez(tmp_path / "detail.npz", detail=np.full((4, 4), 32, np.int8))
    for file in ("detail.npz", patch.file):
        venue.assets[file] = Asset(
            file, "test", tmp_path / file, "digest", "", {}
        )
    response = venue.manifest.response.model_copy(
        update={"patches": (patch,), "detail": Tile(pitch=0.002, contrast=0.1)}
    )
    venue = replace(
        venue, manifest=venue.manifest.model_copy(update={"response": response})
    )
    room = probes.fit(venue, venue.select("day", (0, 0, 1)))
    xyz = np.array([[1, 2, 0], [1.5, 2, 0], [1.5, 2, 0]])
    lit = np.full((3, 3), 0.1)
    codes = np.tile([20, 120, 25], (3, 1))
    detail.apply(
        venue,
        room,
        p.camera,
        xyz,
        np.full(3, 3),
        np.array([False, False, True]),
        codes,
        lit,
    )
    np.testing.assert_allclose(lit[:2, 0], [0.856, 0.1])
    # The fixture has 8 mm capped tufts even with a 2 mm tile grid.
    coverage = 0.008 * 64 / 3**1.5
    assert lit[2, 0] == pytest.approx(0.1 * (1 + 1.85 * 0.1 * coverage) ** 2)


def test_actor_response_stops_at_link_edges(venue: Venue) -> None:
    batch = _batch(venue)
    actor = Robot(
        "a",
        "K1",
        "team",
        "player",
        "",
        "",
        None,
        (0, 0, 0),
        (1, 0, 0, 0),
        (),
        "navy/plain/1",
    )
    scene = replace(batch.layout.scenes[0], robots=(actor,))
    batch = replace(batch, layout=replace(batch.layout, scenes=(scene,)))
    p = _projection(batch)
    p.ids[:, 20:40] = 2
    p.depth[:, 20:40] = 0.7
    vis = Visibility(p.depth.copy(), np.zeros_like(p.depth), p.depth.copy())
    atlas = shadows.Atlas(np.array([-1, -1]), np.zeros((192, 192)))
    day = venue.manifest.appearances["day"]
    dark = day.model_copy(update={"shadow_return": 0.2})
    room = probes.fit(venue, venue.select("day", (0, 0, 1)))
    args = (p, vis, atlas, venue, batch, 0, room)
    base = light.composite(*args, day)
    lower = light.composite(*args, dark)
    assert (lower[:, 20:40] < base[:, 20:40]).all()
    assert base[32, 20].mean() > base[32, 30].mean()
    assert (base[p.ids == 1] == 96).all() and (lower[p.ids == 1] == 96).all()
    assert (p.ids[:, 20:40] == 2).all()
    lit = replace(room, carpet=room.carpet * 1.3)
    brighter = light.composite(p, vis, atlas, venue, batch, 0, lit, day)
    assert brighter[32, 30].mean() > base[32, 30].mean()
    bib = np.array([materials.BIB])
    colour = np.array([[0.01, 0.02, 0.12]])
    cloth = (colour, bib, np.ones((1, 1)), np.empty((0, 1)), 0.42)
    assert (
        materials._response(*cloth, 2, 1, np.zeros((1, 1)))[0, 2]
        > materials._response(*cloth, 0.5, 1, np.zeros((1, 1)))[0, 2]
    )


def test_splat_render_without_sky(venue: Venue, sdk: Mock) -> None:
    batch = _batch(venue)
    batch = replace(
        batch,
        layout=replace(batch.layout, instances=batch.layout.instances[:1]),
    )
    camera = _projection(batch).camera
    renderer = sdk.NyxRenderer.return_value
    runtime = nyx.Runtime([camera])
    with runtime.load(batch, [camera]) as loaded:
        loaded.upload(0, [camera])
        loaded.render(0)
    sdk.SceneAsset.return_value.env_map_resize.assert_called_once_with(0)
    buffers = sdk.EBridgeBuffer
    assert [c.args[0] for c in renderer.export_buffer.call_args_list] == [
        buffers.CamPos,
        buffers.CamRot,
        buffers.CameraColor,
    ]
    runtime.shutdown()


def test_dense_caster_above_raised_receiver(venue: Venue) -> None:
    batch = _batch(venue)
    triangles = np.zeros((6000, 3, 3), np.float32)
    triangles[-1] = batch.triangles[0][0]
    batch = replace(batch, triangles=(triangles,))
    batch.transforms[0, 1, 2, 3] = 1
    survey = replace(
        venue.survey,
        heights=venue.survey.heights + 0.3,
        lamps=np.array([[0, -3, 3, 1, 1, 1, 1, 1]]),
    )
    floor = shadows.Floor(batch, survey)
    # The lamp ray through the origin at z=1 reaches z=0.31 at y=1.035.
    xy = np.array([[0.08, 1.08], [0.08, 1.55]])
    cast = floor.render(0).sample(xy)
    assert cast[0] > 0.4 and cast[1] < 0.01
    batch.transforms[0, 1, 0, 3] = 1
    assert not floor.render(0).sample(xy).any()


def test_dark_carpet_return() -> None:
    rgb = np.full((4, 3), 0.4)
    finish = np.array([materials.BIB, materials.MATTE] * 2)
    up = np.array([[0], [0], [1], [1]])
    gain = materials._response(
        rgb, finish, np.zeros_like(up), up[:0], 0.16, None, 1, up
    )
    np.testing.assert_allclose(gain[:2] / gain[2:], 0.16 / 0.41)


def test_staged_highlight(tmp_path: Path, venue: Venue) -> None:
    mesh = trimesh.creation.box()
    mesh.visual = TextureVisuals(material=PBRMaterial(roughnessFactor=0.5))
    source = tmp_path / "robot.glb"
    mesh.export(source)
    room = probes.fit(venue, venue.select("day", (0, 0, 1)))
    room = replace(room, maps=np.zeros_like(room.maps))
    point, up = np.zeros((1, 3)), np.array([[0.0, 0, 1]])
    for seed in (2, 42):
        tree, _ = staging.read_glb(
            staging.Staging(tmp_path).mesh(source, tmp_path, robot_seed=seed)
        )
        pbr = tree["materials"][0]["pbrMetallicRoughness"]
        gain = pbr["roughnessFactor"] / 0.5
        width = np.array([0.17 * gain**2])
        panel = materials._ceiling(room.panels, point, up, width)
        light = materials._reflection(
            room, point, up, up[0], np.array([materials.HEAD]), point, seed
        )
        np.testing.assert_allclose(light, panel * 0.055 * 1.90)


def test_warm_ball() -> None:
    lamps = np.array([[0, 0, 3, 1, 0.8, 0.6, 1, 0]])
    up = np.array([[0.0, 0, 1]])
    lit = materials._irradiance(
        np.full_like(up, 0.42), 0.42, up * 0, up, np.array([True]), lamps
    )
    np.testing.assert_allclose(lit / lit.mean(), [[1.1625, 1, 0.8375]])


def test_height_return(venue: Venue) -> None:
    batch = _batch(venue)
    room = probes.fit(venue, venue.select("day", (0, 0, 1)))
    p = _projection(batch)
    y, x = np.array([4, 6]), np.array([1, 1])
    p.ids[y, x] = 2
    world = np.array([[0.0, 0, 0], [0, 0, 1.65]])
    black = np.zeros_like(world)
    day = venue.manifest.appearances["day"]
    lit = materials.shade(batch, 0, venue, room, day, p, y, x, world, black)
    assert lit[0, 1] / lit[1, 1] == pytest.approx(0.65, abs=0.001)
    turf = np.array([[0.0, 0.42, 0]] * 2)
    bounce = materials._irradiance(
        turf, 0.42, world, black, np.zeros(2, bool), np.empty((0, 8))
    )
    assert bounce[1, 0] / bounce[1, 1] > 0.98


def test_captured_optics_at_high_resolution(
    venue: Venue, monkeypatch: pytest.MonkeyPatch
) -> None:
    batch = _batch(venue)
    scene = batch.layout.scenes[0]
    p = _projection(batch, 1280)
    base, _ = image.optics(scene, p.camera)
    response = venue.manifest.response.model_copy(update={"tone": "shoulder"})
    blur = Mock(wraps=sensor.cv2.GaussianBlur)
    monkeypatch.setattr(sensor.cv2, "GaussianBlur", blur)
    sensor.develop(
        scene,
        p,
        np.full((1280, 1280, 3), 100, np.uint8),
        1,
        response,
        venue.manifest.appearances["day"],
    )
    scale = (1280 / 544) ** 0.5
    radii = [
        call.args[2] for call in blur.call_args_list if call.args[1] == (0, 0)
    ]
    np.testing.assert_allclose(
        radii,
        [
            np.hypot(base["blur_sigma_px"], 0.28 * scale),
            0.92 * scale,
            1.75 * scale,
            1.75 * scale,
        ],
    )


def test_near_wall_on_rays_without_meshes(
    venue: Venue, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from robocup_synth.plan import RejectedView

    pytest.importorskip("torch")
    batch = _batch(venue)
    view = _projection(batch)
    view.ids[:, :32] = 0
    full = np.ones_like(view.depth)
    cloud = Mock()
    cloud.visibility.return_value = Visibility(full, full, full * 0.25)
    monkeypatch.setattr(light, "_cloud", lambda *_: cloud)
    develop = light.developer(batch, venue, "cpu", tmp_path)
    with pytest.raises(RejectedView, match="blocked"):
        develop(batch.layout.scenes[0], view)


def test_captured_stripe_remains_one_band_during_a_pan() -> None:
    stripe = np.full((32, 544, 3), 50, np.float32)
    stripe[:, 272] = 230
    optics = {"motion_length_px": 16, "motion_angle": 0}
    swept = image.sweep(stripe, optics)
    result = sensor._tone(
        swept,
        shoulder=False,
        sharpen=1.05,
        motion_gain=image.sharpening(optics),
    )
    row = result[16, :, 1]
    assert row[272] > row[0] + 8
    assert row.max() - row[272] <= 1


@pytest.mark.skipif(
    os.environ.get("LIBGL_ALWAYS_SOFTWARE") != "true",
    reason="Requires software Mesa EGL",
)
def test_cloth_over_skin(
    tmp_path: Path, venue: Venue, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A covered vertex can be much closer than any corner of the shirt."""
    from robocup_synth.render import raster
    from robocup_synth.scene.assemble import Draws

    monkeypatch.setenv("GLCONTEXT_DEVICE_INDEX", "0")
    batch = _batch(venue)
    camera = Camera(
        8, 4, 0.03, 20, np.eye(4), np.array([[6, 0, 4], [0, 6, 2], [0, 0, 1]])
    )
    x, y = np.meshgrid(np.arange(8), np.arange(3, -1, -1))
    texels = np.stack([x, y], axis=-1).astype("i4")
    monkeypatch.setattr(raster, "_samples", lambda cam: (cam, texels))
    meshes = []
    for name, center, size in [
        ("skin", (0, 0, 1.10), (1.5, 1, 0.1)),
        ("top", (0, 0, 1.0), (1, 1, 0.09)),
        ("skin", (0.08, 0.08, 1.03), (0.02, 0.02, 0.02)),
        ("shoe", (-0.55, 0, 1.0), (0.12, 1, 0.1)),
    ]:
        mesh = trimesh.creation.box(extents=size)
        mesh.apply_translation(center)
        meshes.append(gltf.Primitive(mesh, {"name": f"kit_{name}"}))
    path = tmp_path / "figure.glb"
    gltf.write(path, meshes)
    draws = Draws(batch.layout.scenes, tmp_path, tmp_path)
    draws.add(Part("p", "", "person", "p", None), path, np.eye(4))
    prepared = replace(
        batch,
        layout=replace(batch.layout, instances=tuple(draws.poses)),
        triangles=tuple(draws.geometry),
        transforms=batch.transforms[:, :1],
        active=batch.active[:, :1],
    )
    with raster.batch(prepared) as sharp:
        depth, ids, surfaces = sharp.draw(0, camera)
    assert np.all(ids == 1)
    assert depth[2, 4] == pytest.approx(0.955, abs=1e-4)
    assert surfaces is not None
    labels, _, _ = materials._finishes(prepared, 0, ids[2], surfaces[2])
    assert labels.tolist() == [
        materials.MATTE,
        *([materials.FABRIC] * 6),
        materials.SKIN,
    ]
