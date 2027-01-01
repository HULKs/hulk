"""Exercise the native boundary without importing a driver or renderer."""

import errno
import os
import struct
import subprocess
import sys
from collections.abc import Generator
from contextlib import contextmanager
from dataclasses import replace
from itertools import count
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

import numpy as np
import pytest
import trimesh
from robocup_synth.camera import Camera
from robocup_synth.fields import FIELDS
from robocup_synth.plan import RetryFrame
from robocup_synth.prepared import Instance, Layout, PreparedScene
from robocup_synth.recipe import Allocation
from robocup_synth.records import VIEWS, CameraPose, Part, Scene
from robocup_synth.render import (
    calibration,
    capture,
    device,
    image,
    nyx,
    raster,
)
from robocup_synth.render.capture import Projection
from robocup_synth.scene.schedule import frames
from scipy.spatial.transform import Rotation


def _scene(path: Path, *, stadium: bool = False) -> PreparedScene:
    triangle = trimesh.creation.box()
    triangle.export(path)
    parts = (
        Instance(Part("ball", "", "ball", "ball", None), path, 0),
        Instance(Part("markings", "", "paint", None, None), None, 0),
        Instance(Part("hall/lamps", "", "prop", None, None), path, None),
    )
    pose = CameraPose((1, 2, 3), (1, 0, 0, 0), 1, -1)
    venue = "stadium" if stadium else "convention-hall"
    scenes = tuple(
        Scene(f, pose, (), (), (), None, None)
        for f in frames(Allocation("a", venue, 42, 2, ("ball",)))
        if f.division == "small"
    )
    lighting = {
        "lights": [
            calibration.LIGHT,
            dict(
                calibration.LIGHT,
                type="spot",
                pos=[1, 2, 3],
                inner_angle=45,
                outer_angle=88,
            ),
        ],
        "glow": {"hall/lamps": [1, 2, 3]},
        "path": "sky.hdr",
        "rotation": 23.5,
        "intensity": 0.4,
    }
    matrices = np.tile(np.eye(4), (2, len(parts), 1, 1))
    matrices[0, 0, :3, :3] *= 0.11
    matrices[:, 0, :3, 3] = [1, 2, 3]
    active = np.ones((2, len(parts)), bool)
    active[1, 0] = False
    return PreparedScene(
        Layout(scenes, FIELDS["small"], parts, lighting),
        matrices,
        active,
        (triangle.triangles,),
    )


class Tensor:
    def __init__(self, array: np.ndarray) -> None:
        self.values = array

    def copy_(self, array: np.ndarray) -> None:
        self.values[:] = array

    def cpu(self) -> "Tensor":
        return Tensor(self.values.copy())

    def numpy(self) -> np.ndarray:
        return self.values


@pytest.fixture
def sdk(monkeypatch: pytest.MonkeyPatch) -> Mock:
    # Model the shared colour buffer and separate writable pose buffers.
    sdk = Mock()
    sdk.generate_uuid.side_effect = count(100)
    sdk.InstanceAsset.side_effect = SimpleNamespace
    sdk.CameraProfileAsset.side_effect = Mock
    sdk.LightAsset.side_effect = SimpleNamespace
    sdk.SceneReference.side_effect = SimpleNamespace
    sdk.MaterialAsset.side_effect = Mock
    sdk.float3.side_effect = lambda x, y, z: SimpleNamespace(x=x, y=y, z=z)
    sdk.float3_z_up_to_y_up_a.side_effect = lambda v: (v.x, v.z, -v.y)
    sdk.float3_y_up_a_to_z_up.side_effect = lambda v: SimpleNamespace(
        x=v.x, y=-v.z, z=v.y
    )
    sdk.uint2.side_effect = lambda x, y: (x, y)
    sdk.SceneAsset.return_value.get_camera.side_effect = lambda _i: (
        SimpleNamespace()
    )
    sdk.from_numpy.side_effect = lambda array: array
    sdk.uint8 = np.uint8
    renderer = sdk.NyxRenderer.return_value
    renderer.export_buffer.side_effect = lambda kind: kind
    memory = sdk.NyxExternalMemoryImporter.create.return_value

    def mapped(kind: Mock) -> Mock:
        buffer = Mock()
        buffer.tensor.side_effect = lambda shape, dtype=np.float32: Tensor(
            np.zeros(shape, dtype=dtype)
        )
        buffer.release.side_effect = lambda: sdk.released(kind)
        return buffer

    memory.import_buffer.side_effect = mapped
    monkeypatch.setattr(nyx, "import_module", lambda _name: sdk)
    return sdk


def test_native_scene_and_pose_lifetime(sdk: Mock, tmp_path: Path) -> None:
    scene = _scene(tmp_path / "mesh.glb")
    cameras = calibration.cameras()
    runtime = nyx.Runtime(cameras)
    renderer = sdk.NyxRenderer.return_value
    with runtime.load(scene, cameras) as loaded:
        description = sdk.SceneAsset.return_value
        assert loaded.ids == {100: 1, 101: 3}
        params = renderer.startup.call_args.args[0]
        assert (
            params.devicePickOptions
            is sdk.torch_device_pick_options.return_value
        )
        desc = sdk.BridgeSceneDesc.return_value
        renderer.load_scene.assert_called_once_with(description, desc)
        assert [
            ref.args[1].targetUUID for ref in desc.set_reference.call_args_list
        ] == [100, 101]
        assets = [
            call.args[1] for call in description.set_instance.call_args_list
        ]
        assert assets[0].scale[0] == pytest.approx(0.11)
        assert all(not a.convertAxis for a in assets)
        assert assets[1].matOverride.emission.z == 3
        assert assets[1].matOverride.set_properties.call_count == 1
        sky = description.set_env_map.call_args.args[1]
        assert (sky.texture, sky.rotation, sky.multiplier) == (
            "sky.hdr",
            23.5,
            0.4,
        )
        lights = [call.args[1] for call in description.set_light.call_args_list]
        assert lights[0].unit == sdk.ELightUnit.Lux
        assert lights[1].unit == sdk.ELightUnit.Candela
        assert lights[1].spot_position == (1, 3, -2)
        assert lights[1].spot_outerAngle == 88
        for i, call in enumerate(description.set_camera.call_args_list):
            camera = call.args[1]
            assert camera.spp == 256 and camera.denoise
            assert camera.resolution == VIEWS[i][:2]
            exports = sdk.export_camera_profile_file.call_args_list
            path, profile = exports[i].args
            assert camera.cameraProfileURI == path
            f = cameras[i].intrinsics[1, 1]
            profile.set_fov_y.assert_called_once_with(
                pytest.approx(2 * np.arctan(cameras[i].height / (2 * f)))
            )
            assert (
                profile.colorManagement.toneMapper == sdk.EToneMapper.Reinhard
            )
            assert profile.sensor.exposure.iso == 46080
        loaded.upload(0, cameras)
        memory = sdk.NyxExternalMemoryImporter.create.return_value
        memory.synchronize.assert_called_once()
        np.testing.assert_array_equal(loaded.positions.values[0], [1, 2, 3])
        np.testing.assert_allclose(
            loaded.rotations.values[0], np.array([1, -1, 0, 0]) / np.sqrt(2)
        )
        expected = cameras[0].world_to_camera[:3, :3].T @ np.diag([1, -1, -1])
        actual = Rotation.from_quat(
            loaded.directions.values[0], scalar_first=True
        )
        np.testing.assert_allclose(actual.as_matrix(), expected, atol=1e-6)
        first = loaded.render(0)
        renderer.update_scene.assert_called_once_with()
        assert first.shape == (448, 544, 3) and first.dtype == np.uint8
        loaded.images[0].values[:] = 30
        assert not first.any()

        def pick(view: int, pixel: tuple, point: Mock, ref: Mock) -> bool:
            assert (view, pixel) == (0, (3, 5))
            point.x, point.y, point.z = (1, 3, -2)
            ref.targetUUID = 101
            return True

        renderer.pick_pixel.side_effect = pick
        hit = loaded.pick(0, 3, 5)
        assert hit is not None and hit[0] == 3
        np.testing.assert_array_equal(hit[1], [1, 2, 3])
        loaded.upload(1, cameras)
        assert loaded.positions.values[0, 2] < -100
        with pytest.raises(ValueError, match="profile"):
            loaded.upload(1, [replace(cameras[0], width=9), cameras[1]])
        with (
            pytest.raises(RuntimeError, match="one Nyx scene"),
            runtime.load(scene, cameras),
        ):
            pytest.fail()
    renderer.unload_scene.assert_called_once()
    with pytest.raises(RuntimeError, match="unloaded"):
        loaded.render(0)
    buffers = sdk.EBridgeBuffer
    assert sdk.released.call_args_list == [
        call(buffers.CameraColor),
        call(buffers.RigidGeomRot),
        call(buffers.RigidGeomPos),
        call(buffers.CamRot),
        call(buffers.CamPos),
    ]
    sdk.released.reset_mock()
    renderer.export_buffer.side_effect = [buffers.CamPos, None]
    renderer.unload_scene.side_effect = lambda: sdk.released.call_count == 1
    with (
        pytest.raises(RetryFrame, match="Missing Nyx buffer"),
        runtime.load(scene, cameras),
    ):
        pytest.fail()
    sdk.released.assert_called_once_with(buffers.CamPos)
    assert renderer.unload_scene.call_count == 2
    runtime.shutdown()
    renderer.shutdown.assert_called_once()


def test_stadium_emitters_do_not_enable_hall_denoising(
    sdk: Mock, tmp_path: Path
) -> None:
    scene = _scene(tmp_path / "mesh.glb", stadium=True)
    nyx.Bindings(scene).export(sdk, scene, calibration.cameras(), tmp_path)
    cameras = sdk.SceneAsset.return_value.set_camera.call_args_list
    assert len(cameras) == 2 and all(not c.args[1].denoise for c in cameras)


def test_native_cleanup_on_failure(sdk: Mock, tmp_path: Path) -> None:
    cameras = calibration.cameras()
    renderer = sdk.NyxRenderer.return_value
    renderer.startup.side_effect = RuntimeError("driver")
    with pytest.raises(RuntimeError, match="driver"):
        nyx.Runtime(cameras)
    sdk.shutdown.assert_called_once()
    renderer.startup.side_effect = lambda _: os.write(2, b"[ERROR] launch")
    with pytest.raises(RetryFrame, match="launch"):
        nyx.Runtime(cameras)
    renderer.shutdown.assert_called_once()
    renderer.startup.side_effect = None
    runtime = nyx.Runtime(cameras)
    renderer.unload_scene.return_value = False
    with (
        pytest.raises(RetryFrame, match="unload"),
        runtime.load(_scene(tmp_path / "mesh.glb"), cameras),
    ):
        pass
    runtime.shutdown()
    assert renderer.shutdown.call_count == 2


def test_reject_distorted_or_changing_mesh_scale(tmp_path: Path) -> None:
    scene = _scene(tmp_path / "mesh.glb")
    scene.active[1, 0] = True
    for matrix in (2 * np.eye(3), np.diag([1, 1, -1]), np.diag([1, 2, 3])):
        scene.transforms[1, 0, :3, :3] = matrix
        with pytest.raises(ValueError, match="scale"):
            nyx.Bindings(scene)


def test_native_streams_and_crash_log(tmp_path: Path) -> None:
    code = """
import os, sys
from pathlib import Path
from robocup_synth.render.nyx import diagnostics, _native

scratch = Path(sys.argv[1])
before = set(os.listdir("/proc/self/fd"))
with diagnostics(scratch), _native():
    os.write(2, b"native diagnostic")
assert set(os.listdir("/proc/self/fd")) == before
os.write(1, b"restored")
assert not (scratch / "native.log").exists()
with diagnostics(scratch), _native():
    os.write(2, b"fatal submission")
    os._exit(47)
"""
    result = subprocess.run(  # noqa: S603 - fixed child fixture
        [sys.executable, "-c", code, str(tmp_path)],
        check=False,
        capture_output=True,
    )
    assert result.returncode == 47, result.stderr
    assert (tmp_path / "native.log").read_bytes() == b"fatal submission"
    assert result.stdout == b"restored"
    assert result.stderr == b"native diagnostic"


def test_native_error_preserves_full_disk() -> None:
    with pytest.raises(OSError, match="full"), nyx._native():
        os.write(2, b"[ERROR] writing scene")
        raise OSError(errno.ENOSPC, "full")


def test_native_log_overrides_success(sdk: Mock, tmp_path: Path) -> None:
    cameras = calibration.cameras()
    runtime = nyx.Runtime(cameras)
    renderer = sdk.NyxRenderer.return_value

    def failure(_view: int) -> bool:
        os.write(2, b"\x1b[31m[ERROR]\x1b[0m invalid upload")
        return True

    renderer.render_frame.side_effect = failure
    with (
        pytest.raises(RetryFrame, match="invalid upload"),
        runtime.load(_scene(tmp_path / "mesh.glb"), cameras) as scene,
    ):
        scene.render(0)
    renderer.unload_scene.assert_called_once()
    runtime.shutdown()


def test_pair_order_and_early_close(
    sdk: Mock, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    prepared = _scene(tmp_path / "sample.glb")
    renderer = sdk.NyxRenderer.return_value
    runtime = nyx.Runtime(calibration.cameras())
    monkeypatch.setattr(device, "runtime", lambda _device: runtime)
    closed = []

    @contextmanager
    def batch(scene: PreparedScene) -> Generator[Mock]:
        assert scene is prepared
        sharp = Mock()
        sharp.draw.side_effect = lambda _i, _c: (
            np.full((2, 2), 1.0),
            np.full((2, 2), 3),
            None,
        )
        try:
            yield sharp
        finally:
            closed.append(True)

    monkeypatch.setattr(raster, "batch", batch)

    def develop(
        _scene: Scene,
        _camera: Camera,
        scale: int,
        rgb: np.ndarray,
        _depth: np.ndarray,
        _ids: np.ndarray,
        _parts: dict,
    ) -> tuple:
        return rgb, {"scale": scale}

    monkeypatch.setattr(image, "develop", develop)

    def measured(_scene: Scene, projection: Projection) -> tuple:
        corrected = replace(
            projection, depth=projection.depth / 2, ids=projection.ids - 1
        )
        return corrected.view(projection.rgb), {"meter": {}}

    sequence = capture(prepared, 0, develop=measured)
    first = next(sequence)
    assert first[1].parts[3].name == "hall/lamps"
    assert np.all(first[1].depth == 0.5) and np.all(first[1].ids == 2)
    sequence.close()
    assert closed == [True]
    renderer.unload_scene.assert_called_once()
    result = list(capture(prepared, 0))
    assert [(i, v.camera.width, e["scale"]) for i, v, e in result] == [
        (0, 544, 4),
        (0, 1280, 2),
        (1, 544, 4),
        (1, 1280, 2),
    ]
    assert renderer.unload_scene.call_count == 2 and len(closed) == 2
    assert renderer.update.call_count == renderer.render_frame.call_count
    assert renderer.update_scene.call_count == 3
    assert [call.args[0] for call in renderer.render_frame.call_args_list] == [
        0,
        0,
        1,
        0,
        1,
    ]
    runtime.shutdown()


@pytest.mark.parametrize("library", ["", "custom-egl.so"])
def test_egl_enumeration_uses_context_loader(
    monkeypatch: pytest.MonkeyPatch, library: str
) -> None:
    monkeypatch.setenv("GLCONTEXT_LINUX_LIBEGL", library)
    load = Mock(side_effect=OSError("no driver"))
    monkeypatch.setattr(device.ct, "CDLL", load)
    with pytest.raises(OSError, match="no driver"):
        device._egl("0000:01:00.0")
    load.assert_called_once_with(library or "libEGL.so.1")
    assert os.environ["GLCONTEXT_LINUX_LIBEGL"] == load.call_args.args[0]


def test_device_identity(monkeypatch: pytest.MonkeyPatch) -> None:
    egl = Mock(return_value=2)
    monkeypatch.setattr(device, "_egl", egl)
    monkeypatch.setenv("GLCONTEXT_DEVICE_INDEX", "1")
    device._align(struct.pack("<4I", 0, 0x4B, 0, 0))
    egl.assert_called_once_with("0000:4b:00.0")
    assert os.environ["GLCONTEXT_DEVICE_INDEX"] == "2"


def test_binding_warning_retries_batch() -> None:
    with pytest.raises(RetryFrame, match="unknown binding"), nyx._native():
        os.write(2, b"[WARNING] unknown binding _VertexBuffer")


def test_target_gate() -> None:
    camera = Camera(
        180,
        120,
        0.03,
        100,
        np.eye(4),
        np.array([[200, 0, 90], [0, 200, 60], [0, 0, 1]]),
    )
    centers = calibration._targets(camera).transforms[0, :, :3, 3]
    ids = np.zeros((120, 180), np.int32)
    depth = np.zeros(ids.shape)
    rgb = np.zeros((*ids.shape, 3), np.uint8)
    hits = []
    for i, point in enumerate(centers, 1):
        x, y = camera.project(point)[0].astype(int)
        ids[y, x] = i
        depth[y, x] = point[2]
        rgb[y, x, 1] = 255
        hits.append((i, point))

    def check() -> None:
        calibration._check(camera, camera, centers, rgb, depth, ids, hits)

    check()
    rgb[:] = np.roll(rgb, 2, axis=1)
    with pytest.raises(RuntimeError, match="errors"):
        check()
    rgb[:] = np.roll(rgb, -2, axis=1)
    for bad in (np.nan, 0.011):
        depth[ids == 9] = centers[-1, 2] + bad
        with pytest.raises(RuntimeError, match="errors"):
            check()
    depth[ids == 9] = centers[-1, 2]
    hits[0] = (2, centers[0])
    with pytest.raises(RuntimeError, match="Wrong Nyx pick"):
        check()


def test_worker_calibrates_once_before_use(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    align, runtime, verify = Mock(), Mock(), Mock()
    torch = Mock()
    monkeypatch.setattr(device, "import_module", lambda _name: torch)
    monkeypatch.setattr(device, "_worker", None)
    monkeypatch.setattr(device, "_align", align)
    monkeypatch.setattr(nyx, "Runtime", runtime)
    monkeypatch.setattr(calibration, "verify", verify)
    verify.side_effect = RuntimeError("calibration failed")
    with pytest.raises(RuntimeError, match="calibration failed"):
        device.check_device(1)
    runtime.return_value.shutdown.assert_called_once()
    verify.side_effect = None
    device.check_device(1)
    assert device.runtime(1) is runtime.return_value
    with pytest.raises(RuntimeError, match="switch"):
        device.runtime(0)
    torch.cuda.set_device.assert_called_with(1)
    assert align.call_count == verify.call_count == runtime.call_count == 2
    _, views, native = verify.call_args.args
    assert [c.width for c in views] == [544, 1280]
    assert runtime.call_args.args[0] is native
    device.shutdown()
    device.shutdown()
    assert runtime.return_value.shutdown.call_count == 2


@pytest.mark.parametrize(
    ("code", "expected"), [(errno.EBADF, RetryFrame), (errno.ENOSPC, OSError)]
)
def test_lost_native_stream(
    monkeypatch: pytest.MonkeyPatch, code: int, expected: type[Exception]
) -> None:
    streams = Mock(wraps=os)
    streams.dup2.return_value = None
    monkeypatch.setattr(nyx, "os", streams)
    with pytest.raises(expected), nyx._native():
        streams.dup2.side_effect = [OSError(code, "restore stdout"), None]
    assert streams.dup2.call_args.args[1] == 2


def test_native_log_cannot_hide_a_fatal_error() -> None:
    with pytest.raises(MemoryError, match="meter"), nyx._native():
        os.write(2, b"[ERROR] upload failed")
        raise MemoryError("meter")
    with (
        pytest.raises(RuntimeError, match="CUDA error: out of memory"),
        nyx._native(),
    ):
        os.write(2, b"CUDA error: out of memory")


def test_failed_native_load(sdk: Mock, tmp_path: Path) -> None:
    cameras = calibration.cameras()
    runtime = nyx.Runtime(cameras)
    sdk.NyxRenderer.return_value.load_scene.return_value = False
    with (
        pytest.raises(RetryFrame, match="load failed"),
        runtime.load(_scene(tmp_path / "mesh.glb"), cameras),
    ):
        pass
    runtime.shutdown()


@pytest.mark.parametrize(
    "reason",
    [
        b"std::bad_alloc",
        b"CUDA_ERROR_OUT_OF_MEMORY",
        b"CUDA error: allocation",
        b"VK_ERROR_OUT_OF_HOST_MEMORY",
        b"Vulkan API: Failed to allocate device memory.",
        b"Vulkan API: Host allocation of 8192 bytes failed",
        b"No space left on device",
    ],
)
def test_fatal_diagnostic_after_transient_error(reason: bytes) -> None:
    with pytest.raises(RuntimeError, match=reason.decode()), nyx._native():
        os.write(2, b"[ERROR] upload failed\n" + reason + b"\n")
        message = "buffer allocation failed"
        raise RetryFrame(message)


def test_unload_failure_preserves_fatal_cause(
    sdk: Mock, tmp_path: Path
) -> None:
    cameras = calibration.cameras()
    runtime = nyx.Runtime(cameras)
    sdk.NyxRenderer.return_value.unload_scene.return_value = False
    with (
        pytest.raises(MemoryError, match="meter"),
        runtime.load(_scene(tmp_path / "mesh.glb"), cameras),
    ):
        raise MemoryError("meter")
    runtime.shutdown()


def test_unprefixed_submission_failure() -> None:
    with (
        pytest.raises(RetryFrame, match="submit command buffer"),
        nyx._native(),
    ):
        os.write(2, b"Vulkan API: Failed to submit command buffer.\n")
