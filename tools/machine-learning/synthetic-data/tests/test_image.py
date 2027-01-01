"""Lighting and camera checks independent of native rendering."""

import json
from dataclasses import replace
from pathlib import Path

import cv2
import numpy as np
from robocup_synth.assets import Asset
from robocup_synth.camera import Camera
from robocup_synth.records import Condition
from robocup_synth.render.image import render_camera, sample_map
from robocup_synth.render.light import lights

DAY = Condition("stadium", 25, "harsh", "k1_dark", "stadium_01", "spray", 0, 0)


def _sky(name: str) -> Asset:
    return Asset(name, "hdri", Path(name), "", "", {})


def test_lamps_bounce_and_sun_through_windows(tmp_path: Path) -> None:
    hall = {
        "type": "trade",
        "rect": [-8, -8, 8, 8],
        "field": "small",
        "sky": "park",
        "lamp": "panel",
        "lamp_step": 4,
        "roof": "grid",
        "level_height": 4,
        "levels": 2,
        "seed": 51,
        "day_kind": "glass",
        "day_side": "x-",
        "walls": {"x-": [["window_glass"] * 4]},
    }
    setup = lights(replace(DAY, venue="convention-hall"), hall, _sky, tmp_path)
    json.dumps(setup, allow_nan=False)
    assert Path(setup["path"]).name == "park"
    assert min(setup["glow"]["hall/lamps"]) > 1
    spots, bounce, sun = (
        setup["lights"][:16],
        setup["lights"][16:-1],
        setup["lights"][-1],
    )
    assert all(s["type"] == "spot" and s["pos"][2] > 7 for s in spots)
    level = sum(s["intensity"] for s in spots) * 0.8 / 256
    assert len(bounce) == 4 and not any(b["shadow"] for b in bounce)
    np.testing.assert_allclose([b["intensity"] for b in bounce], level * 0.22)
    assert sun["shadow"] and sun["dir"][0] > 0 > sun["dir"][2]


def test_stadium_direct_beam_follows_panorama(tmp_path: Path) -> None:
    ordinary = replace(DAY, severity="ordinary")
    assert not lights(ordinary, None, _sky, tmp_path)["lights"]
    setup = lights(DAY, None, _sky, tmp_path)
    [sun] = setup["lights"]
    angle = np.deg2rad(-250 - setup["rotation"])
    np.testing.assert_allclose(
        sun["dir"], [np.cos(angle), np.sin(angle), -np.tan(np.deg2rad(23))]
    )
    assert 6 <= sun["intensity"] <= 10


def test_panorama_contributes_only_sky_fill(tmp_path: Path) -> None:
    # The Orlando disc is centred at longitude 216.1 and elevation 51.8.
    sky = np.ones((180, 360, 3), np.float32)
    sky[38, 216] = 50000
    sky[120, 35] = 8
    path = tmp_path / "source.hdr"
    assert cv2.imwrite(str(path), sky)
    asset = replace(_sky("orlando_stadium"), path=path)
    day = replace(DAY, sky=asset.id)
    for severity in ("ordinary", "challenging"):
        setup = lights(
            replace(day, severity=severity), None, lambda _: asset, tmp_path
        )
        assert len(setup["lights"]) == int(severity != "ordinary")
        fill = cv2.imread(setup["path"], cv2.IMREAD_UNCHANGED)
        assert fill is not None
        assert np.all(fill[38, 216] == 1)
        assert np.all(fill[120, 35] == 8)
    source = cv2.imread(str(path), cv2.IMREAD_UNCHANGED)
    assert source is not None and source[38, 216, 0] > 49000


def test_native_rays_meet_output_pixel_centres() -> None:
    camera = Camera(
        54,
        46,
        0.03,
        100,
        np.eye(4),
        np.array([[24, 0, 20], [0, 25, 24], [0, 0, 1]]),
    )
    native = render_camera(camera, 4)
    assert (native.width, native.height) == (384, 256)
    angle = 2 * np.arctan(native.height / (2 * native.intrinsics[1, 1]))
    assert np.isclose(angle, float(np.float16(angle)), atol=1e-10)
    for scale in (1, 4):
        x, y = sample_map(camera, 4, high=scale > 1)
        assert x.shape == y.shape == (46 * scale, 54 * scale)
        rays = native.rays(np.stack((x, y), axis=-1) + 0.5)
        v, u = np.indices(x.shape)
        target = camera.rays((np.stack((u, v), axis=-1) + 0.5) / scale)
        np.testing.assert_allclose(rays, target, atol=2e-7)


def test_meter_lifts_dark_scene_and_spreads_clipped_light() -> None:
    from robocup_synth.render.image import _expose, _meter

    raw = np.zeros((128, 128, 3), np.uint8)
    raw[56:72, 56:72] = 255
    meter = _meter(raw, DAY, [1, 1, 1], {})
    result = _expose(raw, meter)
    assert meter["gain"] > 1
    assert result[64, 64, 0] == 255
    assert 0 < result[64, 80, 0] < 255
    assert result[0, 0, 0] == 0


def test_moving_layers_leave_nearer_solids_sharp() -> None:
    from robocup_synth.render.image import _translate

    rgb = np.zeros((32, 48, 3), np.uint8)
    mask = np.zeros(rgb.shape[:2], bool)
    mask[10:20, 16:24] = True
    rgb[mask] = (230, 60, 10)
    rgb[:, 25] = (0, 255, 0)
    depth = np.full(mask.shape, 4.0, np.float32)
    depth[mask] = 2
    # The post is nearer by less than one ball radius.
    depth[:, 25] = 1.96
    for rolling in (True, False):
        blurred = _translate(
            rgb, mask, depth, np.array([12, 0]), rolling=rolling
        )
        np.testing.assert_array_equal(blurred[:, 25], rgb[:, 25])
        assert blurred[15, 26, 0] > 0
        assert blurred[15, 13, 0] > 0
        assert blurred[15, 16, 0] < rgb[15, 16, 0]


def test_motion_near_a_crop_has_no_reflected_copy() -> None:
    from robocup_synth.render.image import _translate

    rgb = np.zeros((32, 64, 3), np.uint8)
    rgb[10:20, 18:22] = 255
    mask = rgb[..., 0] > 0
    depth = np.where(mask, 1, 2).astype(np.float32)
    path = np.array([16, 0])
    full = _translate(rgb, mask, depth, path, rolling=False)
    crop = _translate(
        rgb[:, 16:], mask[:, 16:], depth[:, 16:], path, rolling=False
    )
    np.testing.assert_array_equal(crop, full[:, 16:])


def test_development_is_repeatable_across_paired_crops() -> None:
    from robocup_synth.records import (
        Ball,
        CameraPose,
        FootView,
        Frame,
        Part,
        Scene,
    )
    from robocup_synth.render.image import _moving, develop

    pose = CameraPose((0, 0, 0), (1, 0, 0, 0), 42, 11)
    ball = Ball("classic", (0, 0, 1), (1, 0, 0, 0), 0.1, (4, 0, 0))
    foot = FootView(
        "kicker",
        accepted=True,
        link="Left_Ankle_Cross",
        center_m=(0, 0, 1),
        velocity_mps=(2, 0, 0),
    )
    parts = {
        1: Part("ball", "", "ball", None, None),
        2: Part("kicker", "left_foot_link", "robot", None, None),
    }
    reports = []
    for seed, codec in ((25, "nv12"), (26, "jpeg"), (29, None)):
        frame = Frame(
            "a",
            "small",
            0,
            1,
            "train",
            replace(DAY, seed=seed),
            "positive",
            "shot",
            2,
            1,
            "",
            "classic",
            None,
        )
        scene = Scene(frame, pose, (), (), (), ball, None, foot_view=foot)
        # The large view is twice as wide with a 2.5 times longer lens.
        for size, focal, scale in ((64, 64, 4), (128, 160, 2)):
            k = np.array(
                [[focal, 0, size / 2], [0, focal, size / 2], [0, 0, 1]]
            )
            camera = Camera(size, size, 0.03, 100, np.eye(4), k)
            native = render_camera(camera, scale)
            raw = np.full((native.height, native.width, 3), 80, np.uint8)
            if size == 64:
                raw[:, :55] = (
                    255  # Bright periphery outside the smaller native FOV.
                )
            ids = np.zeros((size, size), np.uint16)
            ids[20:28, 20:30] = 1
            ids[32:36, 20:30] = 2
            depth = np.where(ids > 0, 1, 2).astype(np.float32)

            colors = np.zeros((size, size, 3), np.uint8)
            colors[ids == 2] = 255
            blurred, _ = _moving(scene, camera, colors, depth, ids, parts, 12)
            assert blurred[33, 19, 0] > 0
            inputs = (scene, camera, scale, raw, depth, ids, parts)

            result, exposure = develop(*inputs)
            assert result.shape == (size, size, 3) and result.dtype == np.uint8
            np.testing.assert_array_equal(result, develop(*inputs)[0])
            assert exposure["isp"].get("output") == codec
            assert np.isclose(exposure["ball_blur"], 2 * exposure["foot_blur"])
            json.dumps(exposure, allow_nan=False)
            reports.append(exposure)
        low, high = reports[-2:]
        assert low["meter"]["gain"] < high["meter"]["gain"]
        for key in (
            "exposure_ms",
            "white_balance",
            "exposure",
            "focal_544",
        ):
            assert low[key] == high[key]
        assert np.isclose(low["ball_blur"] * 2.5, high["ball_blur"])
        if codec:
            assert (
                2 * low["optics"]["blur_sigma_px"]
                == high["optics"]["blur_sigma_px"]
            )
            assert low["optics"]["motion_length_px"] > 0
            assert np.isclose(
                low["optics"]["motion_length_px"] * 2.5,
                high["optics"]["motion_length_px"],
            )


def test_nv12_shares_chroma_within_each_block() -> None:
    from robocup_synth.render.image import _process, _response

    rgb = np.zeros((32, 32, 3), np.uint8)
    rgb[:, ::2, 0] = 180
    rgb[:, 1::2, 2] = 180
    result = _process(
        rgb,
        {"blur_sigma_px": 0.2, "vignette": 0, "motion_length_px": 0},
        _response(DAY, 1),
        42,
    )
    assert result[:, 1::2, 0].mean() > result[:, 1::2, 2].mean() + 80


def test_thin_stripe_stays_continuous_through_a_fast_pan() -> None:
    from robocup_synth.render.image import _kernel

    # A one-pixel vertical stripe integrates the kernel down each column.
    for length in (16, 49):
        profile = _kernel(length, 0).sum(axis=0)
        np.testing.assert_allclose(profile[3:-3], 1 / length, rtol=0.03)
        np.testing.assert_allclose(profile.sum(), 1, atol=1e-6)


def test_sharpening_does_not_split_a_smeared_stripe() -> None:
    from robocup_synth.render.image import _process, _response

    rgb = np.full((32, 64, 3), 50, np.uint8)
    rgb[:, 32] = 230
    optics = {
        "blur_sigma_px": 0.25,
        "motion_length_px": 13.2,
        "motion_angle": 0,
        "vignette": 0,
    }
    isp = _response(DAY, 1)
    isp.update(gamma=1, gain=1, sharpen=2, noise_sigma=0, shot_noise=0)
    row = _process(rgb, optics, isp, 0)[16, :, 1].astype(float)
    assert row[32] > row[0] + 8
    assert row.max() - row[32] <= 2


def test_fast_turn_redraws_only_excessive_sweeps_in_both_views() -> None:
    from robocup_synth.recipe import Allocation
    from robocup_synth.records import CameraPose, Scene
    from robocup_synth.render.image import _head_motion
    from robocup_synth.scene.observer import camera
    from robocup_synth.scene.schedule import frames

    frame = next(frames(Allocation("stadium", "stadium", 1, 1, ("match",))))
    # Same turn. Seed 4 keeps its first exposure. Seed 2 needs four draws.
    for seed, expected in ((4, 6.08507), (2, 6.34427)):
        pose = CameraPose((0, 0, 0), (1, 0, 0, 0), seed, 151)
        scene = Scene(frame, pose, (), (), (), None, None)
        small = camera(pose, 544, 448)
        large = camera(pose, 1280, 1088)
        low, angle = _head_motion(scene, small)
        high, other = _head_motion(scene, large)
        assert np.isclose(low, expected)
        assert angle == other
        assert np.isclose(
            low / small.intrinsics[0, 0], high / large.intrinsics[0, 0]
        )


def test_sensor_round_trip_preserves_interior_pixel_centres() -> None:
    from robocup_synth.render.image import lens

    grid = np.indices((1088, 1280), dtype=np.float32).transpose(1, 2, 0)
    restored = lens(lens(grid), rectify=True)
    np.testing.assert_allclose(
        restored[3:-3, 3:-3], grid[3:-3, 3:-3], atol=0.15
    )


def test_large_sensor_softens_corners_without_moving_edges() -> None:
    from robocup_synth.render.image import _process, _response

    rgb = np.full((1088, 1280, 3), 40, np.uint8)
    rgb[:, 640:800] = rgb[:, 1200:] = 200
    isp = _response(DAY, 1280 / 544)
    isp.update(gamma=1, gain=1, sharpen=0, noise_sigma=0, shot_noise=0)
    optics = {"blur_sigma_px": 0.6, "vignette": 0, "motion_length_px": 0}
    out = _process(rgb, optics, isp, 0)
    peaks = []
    for x, y in ((640, 544), (1200, 80)):
        profile = out[y - 16 : y + 16, x - 12 : x + 12, 1].mean(axis=0)
        slope = np.diff(profile)
        assert abs(np.average(np.arange(-11, 12), weights=slope)) < 0.15
        peaks.append(slope.max())
    assert peaks[1] < 0.75 * peaks[0]
