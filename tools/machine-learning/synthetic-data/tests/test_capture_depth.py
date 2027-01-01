"""Gaussian visibility at sharp label rays, independent of the RGB renderer."""

from dataclasses import replace
from math import ceil, exp, sqrt
from pathlib import Path

import numpy as np
import pytest

pytest.importorskip("torch")
import torch
from robocup_synth.assets import load_assets
from robocup_synth.camera import Camera
from robocup_synth.captures import depth, light, tiles
from robocup_synth.captures.depth import resolve
from robocup_synth.captures.venue import Selection, load_venue
from robocup_synth.captures.visibility import Visibility
from robocup_synth.records import VIEWS, Part
from robocup_synth.render import raster
from robocup_synth.render.capture import Projection
from robocup_synth.scene.observer import _calibration
from scipy.spatial.transform import Rotation
from splat_fixture import ALIGNMENT, PILLAR, write_pitch


def _projection(camera: Camera, scale: int = 2) -> Projection:
    shape = camera.height, camera.width
    parts = {
        1: Part("ground", "", "turf", "field", None),
        2: Part("markings", "", "line_paint", "field", None),
        3: Part("post_1_1", "", "goal_post", "post_1_1", "post"),
        4: Part("crossbar_1", "", "goal_post", "goal_1", "crossbar"),
        5: Part("supports_1", "", "goal_post", "goal_1", "supports"),
        6: Part("ball", "", "ball", "ball", None),
    }
    return Projection(
        camera,
        scale,
        np.empty(0, np.uint8),
        np.full(shape, 4, np.float32),
        np.ones(shape, np.int32),
        parts,
    )


def test_deny_only_hidden_owners_and_unsupported_proxies() -> None:
    view = _projection(Camera(12, 1, 0.1, 10, np.eye(4), np.eye(3)))
    view.ids[:] = [0, 1, 2, 3, 4, 5, 6, 6, 6, 6, 3, 1]
    alpha = np.array([[1, 0, np.nan, 1, 0, 0, 0, 0.95, 1, 1, 0.95, 1]])
    front = np.array([[1, 0, 0, 0, 0, 0, 1, 0.95, 0.949, 1, 0.1, np.nan]])
    z = np.array([[1, 1, 1, 0, 1, 1, 1, 2, 1, 5, 1, 1]], np.float32)
    evidence = Visibility(alpha, front, z)
    result = resolve(view, evidence)
    np.testing.assert_array_equal(
        result.ids[0], [0, 7, 7, 7, 4, 5, 7, 7, 6, 7, 3, 7]
    )
    np.testing.assert_array_equal(result.depth[0], [4] * 7 + [2] + [4] * 4)
    assert result.parts[7] == Part(
        "splat_environment", "", "border_object", "environment", None
    )
    assert result.parts[3].owner == "post_1_1"
    assert result.rgb is view.rgb and result.camera is view.camera
    assert result.scale == view.scale and 7 not in view.parts
    assert view.ids[0, 7] == 6 and np.all(view.depth == 4)
    assert resolve(result, evidence).parts == result.parts
    # An unrelated surveyed obstacle can have a post-like name.
    sign = Part("post_sign", "", "border_object", "environment", None)
    other = replace(view, parts={**view.parts, 3: sign})
    assert resolve(other, evidence).ids[0, 3] == 3
    view.parts[65535] = view.parts[1]
    with pytest.raises(ValueError, match="segment ID"):
        resolve(view, evidence)
    with pytest.raises(ValueError, match="camera"):
        resolve(view, Visibility(alpha, front.T, z))


def _selection(root: Path) -> Selection:
    write_pitch(root)
    venue = load_venue(load_assets(root)[0].__getitem__, "test")
    return venue.select("day", (-2, 0, 1))


def test_resident_cloud(tmp_path: Path) -> None:
    write_pitch(tmp_path)
    venue = load_venue(load_assets(tmp_path)[0].__getitem__, "test")
    try:
        cloud = light._cloud(venue.select("day", (0, 0, 1)), "cpu")
        assert light._cloud(venue.select("night", (0, 0, 1)), "cpu") is cloud
        assert light._cloud(venue.select("day", (-3, 0, 1)), "cpu") is not cloud
    finally:
        light.release()
    assert light._resident is None


def _camera() -> Camera:
    pose = np.array(
        [[0, -1, 0, 1.5], [0, 0, -1, 0.75], [1, 0, 0, 0], [0, 0, 0, 1.0]]
    )
    k = np.array([[21, 0, 14.4], [0, 20, 7.2], [0, 0, 1.0]])
    return Camera(33, 19, 0.25, 8, pose, k)


def test_pillar_blocks_the_low_post(tmp_path: Path) -> None:
    cloud = depth.Cloud(_selection(tmp_path), "cpu")
    camera = _camera()
    view = _projection(camera)
    view.ids[:] = 3
    x, y = camera.project(np.array([4, PILLAR[1], 0.10]))[0].astype(int)
    assert depth._samples(view)[y, x, 3] == 1
    visibility = cloud.visibility(view)
    assert visibility.foreground[y, x] >= 0.95
    assert visibility.foreground.dtype == np.float32
    corrected = resolve(view, visibility)
    assert corrected.parts[corrected.ids[y, x]].owner == "environment"
    assert corrected.depth[y, x] == pytest.approx(PILLAR[0], abs=0.01)
    empty = cloud.visibility(replace(view, camera=replace(camera, near=6)))
    assert not (
        empty.alpha.any() or empty.foreground.any() or empty.expected_z.any()
    )


@pytest.mark.parametrize(("width", "height", "scale"), VIEWS)
def test_raster_texels(width: int, height: int, scale: int) -> None:
    k, _ = _calibration(width, height)
    camera = replace(_camera(), width=width, height=height, intrinsics=k)
    native, samples = raster._samples(camera)
    ij = samples[::43, ::37].copy()
    ij[..., 1] = native.height - 1 - ij[..., 1]
    uv = depth._samples(_projection(camera, scale))[::43, ::37, :2]
    np.testing.assert_allclose(
        camera.rays(uv), native.rays(ij + 0.5), atol=2e-7
    )
    assert np.abs(uv - np.floor(uv) - 0.5).max() > 0.1
    with pytest.raises(ValueError, match="camera"):
        depth._samples(_projection(camera, scale + 1))
    with pytest.raises(ValueError, match="camera"):
        depth._samples(_projection(replace(camera, far=np.inf), scale))


def _reference(camera: Camera, row: np.ndarray) -> tuple[np.ndarray, int]:
    transform = ALIGNMENT.matrix()
    xyz = transform[:3, :3] @ row[:3] + transform[:3, 3]
    x, y, z = camera.optical(xyz)
    k = camera.intrinsics
    center = (k @ [x, y, z])[:2] / z
    orientation = Rotation.from_quat(row[10:], scalar_first=True)
    axes = (
        camera.world_to_camera[:3, :3]
        @ transform[:3, :3]
        @ orientation.as_matrix()
    )
    covariance = axes @ np.diag(np.exp(2 * row[7:10])) @ axes.T
    size = np.array([camera.width, camera.height])
    limited = np.clip(center, -0.15 * size, 1.15 * size) - k[:2, 2]
    jacobian = np.column_stack((k[:2, :2], -limited)) / z
    ellipse = jacobian @ covariance @ jacobian.T + 0.3 * np.eye(2)
    b = ellipse.trace() / 2
    radius = ceil(3 * sqrt(b + sqrt(max(0.01, b * b - np.linalg.det(ellipse)))))
    conic = np.linalg.inv(ellipse)[np.triu_indices(2)]
    return np.r_[center, conic, 1 / (1 + exp(-row[6])), z, xyz[2]], radius


def _scalar(sample: np.ndarray, conics: np.ndarray) -> list[float]:
    px, py, target, floor = map(float, sample)
    total = front = 1.0
    moment = 0.0
    for u, v, a, b, c, opacity, z, h in conics:
        x, y = px - u, py - v
        q = 0.5 * (a * x * x + c * y * y) + b * x * y
        alpha = min(0.999, opacity * exp(-q))
        if q < 0 or alpha < 1 / 255:
            continue
        if total * (1 - alpha) <= 0.0001:
            break
        moment += total * alpha * z
        total *= 1 - alpha
        if z < target - 0.15 and (not floor or h > 0.2):
            front *= 1 - alpha
    return [1 - total, 1 - front, moment / max(1e-10, 1 - total)]


def test_metric_conics_tile_keys_and_rays(tmp_path: Path) -> None:
    selection = _selection(tmp_path)
    camera = _camera()
    rng = np.random.default_rng(42)
    rows = selection.splat.rows()[:32].copy()
    rows[:, :3] = rng.uniform([0, -1, -1], [2, 11, 3], (32, 3))
    rows[:, 6:10] = rng.uniform(-3, 0, (32, 4))
    rows[:, 10:] = rng.normal(size=(32, 4))
    # Exact near and far, one off-axis giant and a depth tie.
    rows[:4, 1] = [2.5, 18, 4, 4]
    rows[2, 7:10] = 4
    path = tmp_path / "rows"
    rows.tofile(path)
    splat = replace(selection.splat, path=path, offset=0, count=len(rows))
    cloud = depth.Cloud(replace(selection, splat=splat), "cpu")
    data, radius = next(cloud._runs(camera))
    ref = [_reference(camera, row) for row in rows[2:].astype(float)]
    ref = [(r, d) for r, d in ref if camera.near < r[6] < camera.far]
    ref.sort(key=lambda pair: pair[0][6])
    expected = np.stack([r for r, _ in ref])
    # Expand the squared terms to compare with the full inverse covariance.
    expanded = data.numpy().astype(float)
    a, b, c = expanded[:, 2:5].T
    expanded[:, 3:5] = np.column_stack((a * b, a * b**2 + c))
    np.testing.assert_allclose(expanded, expected, rtol=2e-5, atol=2e-6)
    np.testing.assert_array_equal(radius, [r for _, r in ref])

    keys, indices = next(tiles.intersections(data[:, :2], radius, 33, 19))
    samples = depth._samples(_projection(camera))
    evidence = cloud.visibility(_projection(camera))
    actual = np.dstack(
        (evidence.alpha, evidence.foreground, evidence.expected_z)
    )
    for key in range(6):
        x, y = key % 3 * 16, key // 3 * 16
        selected = [
            i
            for i, (r, d) in enumerate(ref)
            if r[0] + d > x
            and r[0] - d < min(x + 16, 33)
            and r[1] + d > y
            and r[1] - d < min(y + 16, 19)
        ]
        np.testing.assert_array_equal(indices[keys == key], selected)
        region = np.s_[y : y + 16, x : x + 16]
        result = np.array(
            [
                _scalar(p, expected[selected])
                for p in samples[region].reshape(-1, 4)
            ]
        )
        observed = actual[region].reshape(-1, 3)
        np.testing.assert_allclose(observed, result, atol=8e-6)
        np.testing.assert_array_equal(
            observed[:, :2] >= 0.95, result[:, :2] >= 0.95
        )


def test_floor_band_and_target_margin() -> None:
    camera = Camera(6, 1, 0.01, 10, np.eye(4), np.eye(3))
    view = _projection(camera)
    view.depth[:] = [1, 1, 0.2, 0.21, 0.1, 0.1]
    view.ids[:] = [1, 2, 3, 3, 4, 6]
    np.testing.assert_array_equal(
        depth._samples(view)[0, :, 3], [1, 1, 1, 0, 0, 0]
    )
    # Exactly on the margin, then one centimetre beyond it. Both .8 blockers
    # are needed to deny the elevated target.
    samples = torch.tensor(
        [[[0.5, 0.5, 1.15, 0], [0.5, 0.5, 1.16, 0], [0.5, 0.5, 1.16, 1]]]
    )
    conics = torch.tensor(
        [
            [0.5, 0.5, 1, 0, 1, 0.8, 1, 0.2],
            [0.5, 0.5, 1, 0, 1, 0.8, 1, 0.21],
        ]
    )
    result = tiles.render(samples, iter([(conics, torch.ones(2))]))
    np.testing.assert_allclose(result[0, :, 1], [0, 0.96, 0.8], atol=1e-6)


@pytest.mark.parametrize("scan", [tiles._CPU_SCAN, tiles._GPU_SCAN])
def test_dense_ties_bands_and_exclusive_stop(
    monkeypatch: pytest.MonkeyPatch,
    scan: tuple[int, int],
) -> None:
    monkeypatch.setattr(tiles, "_CPU_SCAN", scan)
    samples = torch.zeros((17, 33, 4))
    samples[:, :, 2:] = torch.tensor([4.0, 1.0])
    # One clear ray keeps its tile active after its neighbours have stopped.
    samples[0, 0, 0] = 10
    # Stop in the second scan. Later elevated rows cannot be accepted, even
    # if another pixel keeps the tile active across scan and run boundaries.
    stop = scan[0] + 1
    opacity = max(0.004, 3 / stop)  # Under 10% transmission before the stop.
    count = stop + 800
    conics = torch.tensor([[0, 0, 1, 0, 1, opacity, 2, 0.0]]).repeat(count, 1)
    conics[stop, 5] = 1
    conics[stop + 1 :, 7] = 1
    radius = torch.full((len(conics),), 10000.0)
    for cap in (6 * count, 1024, 192):
        monkeypatch.setattr(tiles, "_MAX_HITS", cap)
        hits = list(tiles.intersections(conics[:, :2], radius, 33, 17))
        assert max(len(keys) for keys, _ in hits) <= cap
        for key in range(6):
            np.testing.assert_array_equal(
                torch.cat([ids[keys == key] for keys, ids in hits]),
                np.arange(count),
            )
        image = tiles.render(samples, iter([(conics, radius)]))
        np.testing.assert_array_equal(image[0, 0], 0)
        np.testing.assert_allclose(
            image[1:, :, 0], 1 - (1 - opacity) ** stop, atol=5e-6
        )
        np.testing.assert_array_equal(image[:, :, 1], 0)
        np.testing.assert_allclose(image[1:, :, 2], 2, atol=5e-6)
    # A tie in the opposite order must actually include elevated samples.
    reversed_image = tiles.render(samples, iter([(conics.flip(0), radius)]))
    assert (reversed_image[1:, :, 1] >= 0.95).all()


def test_bad_quaternion(tmp_path: Path) -> None:
    selection = _selection(tmp_path)
    path = tmp_path / "zero"
    np.zeros(14, "<f4").tofile(path)
    splat = replace(selection.splat, path=path, offset=0, count=1)
    with pytest.raises(ValueError, match="Gaussian"):
        depth.Cloud(replace(selection, splat=splat), "cpu")


def test_orientation_is_independent_of_quaternion_magnitude(
    tmp_path: Path,
) -> None:
    selection = _selection(tmp_path)
    rows = selection.splat.rows()[:2].copy()
    rows[:, 10:] = [[1e30, 1e30, 0, 0], [1e-30, 1e-30, 0, 0]]
    path = tmp_path / "rotations"
    rows.tofile(path)
    splat = replace(selection.splat, path=path, offset=0, count=2)
    cloud = depth.Cloud(replace(selection, splat=splat), "cpu")
    expected = np.array([[1, 1, 0, 0]] * 2) / sqrt(2)
    np.testing.assert_allclose(cloud.rows[:, 3:7], expected)


def test_sort_workspace_with_a_long_tie(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(depth, "_SORT_ROWS", 4)
    monkeypatch.setattr(depth, "_CHUNK", 3)
    z = torch.tensor([3, 5, 4, 3, 2, 1, 3, 5, 4, 1, 3, 3, 4, 2, 3, 3, 3.0])
    runs = list(depth._ordered(z, torch.arange(len(z))))
    assert max(map(len, runs)) <= 3
    np.testing.assert_array_equal(
        torch.cat(runs), np.argsort(z.numpy(), stable=True)
    )


def test_long_diagonal_gaussian_near_camera() -> None:
    # Along the major axis the two large terms of the expanded conic nearly
    # cancel. The 5 cm and 10 cm offsets straddle the occlusion threshold.
    k = np.array([[800, 0, 0.5], [0, 800, 0.5], [0, 0, 1.0]])
    camera = Camera(16, 16, 0.03, 10, np.eye(4), k)
    axes = torch.tensor([[[0.25, 1e-5, 0], [0.25, -1e-5, 0], [0, 0, 1e-5]]])
    sample = torch.tensor([[[0.5, 0.5, 2.0, 0.0]]])
    for offset in (0.05, 0.1):
        xy = torch.full((1, 2), offset)
        uv, conic, radius = depth._project(
            camera, xy, torch.tensor([0.05]), axes
        )
        row = torch.cat((uv, conic, torch.tensor([[0.999, 0.05, 0.05]])), 1)
        result = tiles.render(sample, iter([(row, radius)]))
        expected = 0.999 * exp(-0.5 * (offset / 0.25) ** 2)
        assert result[0, 0, 1].item() == pytest.approx(expected, abs=1e-6)
