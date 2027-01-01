"""One main-thread Nyx runtime per worker. Only this module imports its SDK."""

import ctypes
import errno
import math
import os
import re
import sys
import threading
from collections.abc import Generator, Iterable, Sequence
from contextlib import ExitStack, contextmanager, nullcontext
from importlib import import_module
from pathlib import Path
from tempfile import TemporaryDirectory, TemporaryFile
from typing import Any

import numpy as np
from scipy.spatial.transform import Rotation

from ..camera import Camera
from ..plan import RejectedView, RetryFrame
from ..prepared import Instance, PreparedScene

# The bridge accepts Z-up poses. A plain GLB is interpreted as Y-up even
# though our local vertices are Z-up. The optical camera looks down +Z.
_GLB = Rotation.from_euler("x", -math.pi / 2).as_matrix()
_OPTICAL = np.diag([1, -1, -1])
_ERROR = re.compile(
    rb"\[(ERROR|FATAL|ASSERT_FAILURE)\]|VK_ERROR_\w+|(?:CUDA|HIP) error:|"
    rb"unknown binding|"
    rb"Vulkan(?: API:)? Device lost|"
    rb"Vulkan API: Failed to submit command buffer",
    re.I,
)
_FATAL = re.compile(
    rb"out[ _-]of[ _-](?:host[ _-]|device[ _-])?memory|VK_ERROR_OUT_OF_|"
    rb"Vulkan API: (?:Failed to allocate (?:buffer|device|image) memory|"
    rb"Host allocation of [0-9]+ bytes failed)|"
    rb"bad_alloc|cannot allocate memory|(?:cuda|hip)ErrorMemoryAllocation|"
    rb"(?:CUDA|HIP) error: (?:memory )?allocation|disk full|\[ASSERT_FAILURE\]|"
    rb"no space left on device|disk quota exceeded|no such file or directory|"
    rb"\b(?:ENOMEM|ENOSPC|EDQUOT|OOM)\b",
    re.I,
)
_ANSI = re.compile(rb"\x1b\[[0-9;]*m")
_log: Path | None = None


@contextmanager
def diagnostics(scratch: Path) -> Generator[None]:
    """Keep the worker's native output available to its supervisor on death."""
    global _log
    _main()
    _log = scratch / "native.log"
    try:
        yield
        _log.unlink(missing_ok=True)
    finally:
        _log = None


def _main() -> None:
    if threading.current_thread() is not threading.main_thread():
        message = "Nyx requires the worker's main thread"
        raise RuntimeError(message)


def _flush() -> None:
    sys.stdout.flush()
    sys.stderr.flush()
    ctypes.CDLL(None).fflush(None)


def _fatal_cause(cause: BaseException | None) -> bool:
    return cause is not None and not isinstance(
        cause, (RetryFrame, RejectedView, GeneratorExit)
    )


def _check_log(lines: Iterable[bytes]) -> None:
    failure = fatal = None
    cause = sys.exception()
    for line in lines:
        line = _ANSI.sub(b"", line)
        message = line.decode(errors="replace")
        if _FATAL.search(line):
            fatal = fatal or message.strip()
        elif _ERROR.search(line):
            failure = failure or message.strip()
        else:
            sys.stderr.write(message)
    if _fatal_cause(cause):
        return
    if fatal:
        raise RuntimeError(fatal) from cause
    if failure:
        raise RetryFrame(failure) from cause


@contextmanager
def _native() -> Generator[None]:
    """A failed native submission can still return a valid-looking tensor."""
    _main()
    _flush()
    try:
        with (
            _log.open("a+b") if _log else TemporaryFile() as log,
            os.fdopen(os.dup(1), "wb") as output,
            os.fdopen(os.dup(2), "wb") as errors,
        ):
            start = log.tell()
            try:
                os.dup2(log.fileno(), 1)
                os.dup2(log.fileno(), 2)
                try:
                    yield
                finally:
                    _flush()
            finally:
                try:
                    os.dup2(output.fileno(), 1)
                finally:
                    os.dup2(errors.fileno(), 2)
                log.seek(start)
                _check_log(log)
    except OSError as error:
        if error.errno != errno.EBADF:
            raise
        message = "Lost a native stream during scene processing"
        raise RetryFrame(message) from error


def _rotation(sdk: Any, wxyz: np.ndarray) -> Any:
    return sdk.quaternion_z_up_to_y_up_a(
        sdk.quaternion_wxyz_to_xyzw(sdk.quaternion(*wxyz))
    )


def _orientation(camera: Camera) -> np.ndarray:
    return Rotation.from_matrix(
        camera.world_to_camera[:3, :3].T @ _OPTICAL
    ).as_quat(scalar_first=True)


def _instance(
    sdk: Any,
    item: Instance,
    scale: float,
    glow: dict,
    *,
    target: bool,
) -> Any:
    asset = sdk.InstanceAsset()
    asset.uuid = sdk.generate_uuid()
    asset.name = ""
    asset.enabled = True
    asset.convertAxis = False
    asset.smooth = False
    asset.position = sdk.float3(0, 0, 0)
    asset.rotation = _rotation(sdk, np.array([1.0, 0.0, 0.0, 0.0]))
    asset.scale = sdk.float3_z_up_to_y_up_a(sdk.float3(scale, scale, scale))
    material = sdk.MaterialAsset()
    flags = sdk.EMaterialProperty
    if item.part.link == "blades":
        # Thin single-sided blades must preserve winding on all axes.
        asset.scale = sdk.float3(scale, scale, scale)
    if target:
        asset.type = sdk.EInstanceType.Primitive
        asset.primitive_type = sdk.EPrimitiveType.Sphere
        material.set_properties(flags.AlbedoColor)
        material.albedoColor = sdk.float4(0.02, 0.9, 0.02, 1.0)
    else:
        if item.mesh is None or item.mesh.suffix.lower() != ".glb":
            raise ValueError(item.mesh)
        asset.type = sdk.EInstanceType.Mesh
        asset.mesh_uri = str(item.mesh.resolve())
    if item.part.name in glow:
        material.set_properties(flags.Emission)
        material.emission = sdk.float3(*glow[item.part.name])
    asset.matOverride = material
    return asset


def _light(sdk: Any, source: dict) -> Any:
    light = sdk.LightAsset()
    # Survey lamps and ceiling spots are calibrated by on-axis intensity.
    if source["type"] == "point":
        light.type = sdk.ELightType.Point
        light.point_position = sdk.float3_z_up_to_y_up_a(
            sdk.float3(*source["pos"])
        )
        light.point_range = 100.0
        light.unit = sdk.ELightUnit.Candela
    elif source["type"] == "spot":
        light.type = sdk.ELightType.Spot
        light.spot_position = sdk.float3_z_up_to_y_up_a(
            sdk.float3(*source["pos"])
        )
        # Ceiling spots point straight down, the SDK default.
        light.spot_innerAngle = source["inner_angle"]
        light.spot_outerAngle = source["outer_angle"]
        light.spot_range = 100.0
        light.unit = sdk.ELightUnit.Candela
    elif source["type"] == "directional":
        light.type = sdk.ELightType.Directional
        light.directional_direction = sdk.float3_z_up_to_y_up_a(
            sdk.float3(*source["dir"])
        )
        light.unit = sdk.ELightUnit.Lux
    else:
        raise ValueError(source["type"])
    light.color = sdk.float3(*source["color"])
    light.intensity = source["intensity"]
    light.shadow = source["shadow"]
    return light


def _cameras(
    sdk: Any,
    scene: Any,
    folder: Path,
    cameras: Sequence[Camera],
    *,
    hall: bool,
    targets: bool,
) -> None:
    scene.camera_resize(len(cameras))
    for i, camera in enumerate(cameras):
        asset = scene.get_camera(i)
        asset.uuid = sdk.generate_uuid()
        asset.position = sdk.float3_z_up_to_y_up_a(sdk.float3(*camera.pos))
        inverse = sdk.quaternion_conjugate(_rotation(sdk, _orientation(camera)))
        asset.rotation = sdk.quaternion_mul(
            sdk.quaternion(0.5, 0.5, 0.5, 0.5), inverse
        )
        asset.resolution = sdk.uint2(camera.width, camera.height)
        asset.nearPlane = camera.near
        asset.farPlane = camera.far
        asset.spp = 64 if targets else 256
        # The denoiser introduces band boundaries above its tile limit.
        asset.denoise = hall and camera.width * camera.height <= 2**24
        asset.antiAliasing = sdk.EAntiAliasing.SMAA
        profile = sdk.CameraProfileAsset()
        profile.set_fov_y(
            2 * math.atan(camera.height / (2 * camera.intrinsics[1, 1]))
        )
        # Unit exposure before Reinhard. Our sensor model meters the result.
        # Nyx defaults to f/4 and 1/24 s. Invert its ISO 100 exposure scale.
        profile.sensor.exposure.iso = 100 * 1.2 * 24 * 4**2
        profile.colorManagement.toneMapper = sdk.EToneMapper.Reinhard
        path = str(folder / f"profile_{i}.json")
        sdk.export_camera_profile_file(path, profile)
        asset.cameraProfileURI = path
        scene.set_camera(i, asset)


class Bindings:
    """Map dense SDK references to one-based prepared IDs, including gaps."""

    def __init__(
        self, prepared: PreparedScene, radius: float | None = None
    ) -> None:
        self.targets = radius is not None
        self.sky_enabled = not self.targets and prepared.layout.capture is None
        self.indices = np.array(
            [
                i
                for i, item in enumerate(prepared.layout.instances)
                if self.targets or item.mesh is not None
            ],
            dtype=int,
        )
        if not len(self.indices) and prepared.layout.capture is None:
            message = "No visible meshes"
            raise ValueError(message)
        active = prepared.active[:, self.indices]
        # An instance scale lives in the asset, never in a pose quaternion.
        matrices = prepared.transforms[:, self.indices]
        matrices[~active] = np.eye(4)
        matrices[~active, 2, 3] = -1000.0
        linear = matrices[:, :, :3, :3]
        scales = np.linalg.norm(linear, axis=-2)
        self.scales = scales[
            active.argmax(axis=0), np.arange(len(self.indices)), 0
        ]
        if radius is not None:
            self.scales[:] = radius
        gram = linear.swapaxes(-1, -2) @ linear
        expected = np.eye(3) * self.scales[:, None, None] ** 2
        if radius is None and (
            not np.allclose(
                gram[active],
                np.broadcast_to(expected, gram.shape)[active],
                rtol=1e-5,
                atol=1e-6,
            )
            or np.any(np.linalg.det(linear[active]) <= 0)
        ):
            message = "Nyx requires fixed positive uniform scale per instance"
            raise ValueError(message)
        self.positions = matrices[:, :, :3, 3].astype(np.float32)
        basis = (linear / scales[..., None, :]).reshape(-1, 3, 3)
        rotation = Rotation.from_matrix(basis if self.targets else basis @ _GLB)
        self.rotations = (
            rotation.as_quat(scalar_first=True)
            .reshape(*active.shape, 4)
            .astype(np.float32)
        )

    def export(
        self,
        sdk: Any,
        prepared: PreparedScene,
        cameras: Sequence[Camera],
        folder: Path,
    ) -> tuple[Any, dict[int, int]]:
        scene = sdk.SceneAsset()
        scene.rootFolder = str(folder)
        lighting = prepared.layout.lighting
        capture = prepared.layout.capture if not self.targets else None
        instances = prepared.layout.instances
        scene.instance_resize(len(self.indices))
        ids = {}
        for i, index in enumerate(self.indices):
            asset = _instance(
                sdk,
                instances[index],
                float(self.scales[i]),
                lighting["glow"],
                target=self.targets,
            )
            ids[int(asset.uuid)] = int(index) + 1
            scene.set_instance(i, asset)
        if len(ids) != len(self.indices):
            message = "Duplicate Nyx UUID"
            raise RuntimeError(message)
        # Outdoor advertising boards can emit light too.
        hall = (
            not self.targets
            and bool(prepared.layout.scenes)
            and prepared.layout.scenes[0].frame.condition.venue
            == "convention-hall"
        )
        _cameras(sdk, scene, folder, cameras, hall=hall, targets=self.targets)
        scene.light_resize(len(lighting["lights"]))
        for i, light in enumerate(lighting["lights"]):
            scene.set_light(i, _light(sdk, light))
        scene.env_map_resize(int(self.sky_enabled))
        if self.sky_enabled:
            sky = sdk.EnvironmentMapAsset()
            sky.texture = lighting["path"]
            # The pinned bridge reads panorama rotation in degrees.
            sky.rotation = lighting["rotation"]
            sky.multiplier = lighting["intensity"]
            scene.set_env_map(0, sky)
        scene.light_field_resize(int(capture is not None))
        if capture:
            pose = capture.source_to_field
            field = sdk.LightFieldAsset()
            field.type = sdk.ELightFieldType.GaussianField
            field.uri = str(capture.splat.path.resolve())
            field.position = sdk.float3_z_up_to_y_up_a(
                sdk.float3(*pose.translation)
            )
            field.rotation = _rotation(sdk, np.asarray(pose.rotation))
            field.scale = sdk.float3(pose.scale, pose.scale, pose.scale)
            scene.set_light_field(0, field)
        return scene, ids


class Runtime:
    def __init__(self, cameras: Sequence[Camera]) -> None:
        _main()
        self.torch = import_module("torch")
        interop = import_module("gs_nyx.nyx_external_memory")
        self.sdk = import_module("gs_nyx.nyx_py_sdk")
        self.bridge = import_module("gs_nyx.nyx_py_renderer")
        self.loaded: Loaded | None = None
        with ExitStack() as cleanup:
            with _native():
                self.sdk.startup()
                cleanup.callback(self.sdk.shutdown)
                self.renderer = self.bridge.NyxRenderer()
                params = self.bridge.BridgeStartupParams()
                params.devicePickOptions = interop.torch_device_pick_options()
                params.renderMode = self.bridge.ERenderMode.FastPathTracer
                params.maxViewportWidth = max(c.width for c in cameras)
                params.maxViewportHeight = max(c.height for c in cameras)
                params.openWindow = False
                self.renderer.startup(params)
                cleanup.pop_all()
                cleanup.callback(self.renderer.shutdown)
                self.memory = interop.NyxExternalMemoryImporter.create(
                    self.renderer.device_identity(),
                    self.renderer.external_memory_handle_type(),
                )
                cleanup.callback(self.memory.close)
            cleanup.pop_all()

    def shutdown(self) -> None:
        _main()
        if self.loaded:
            message = "Unload the Nyx scene before shutdown"
            raise RuntimeError(message)
        # Idle shutdown has no batch scratch. Leave the worker's stderr live.
        with _native() if _log else nullcontext():
            # The renderer also shuts down the global SDK allocators.
            try:
                self.memory.close()
            finally:
                self.renderer.shutdown()

    def _unload(self) -> None:
        cause = sys.exception()
        try:
            with _native():
                if not self.renderer.unload_scene() and not _fatal_cause(cause):
                    message = "Nyx scene unload failed"
                    raise RetryFrame(message)
        finally:
            self.loaded = None

    @contextmanager
    def load(
        self,
        prepared: PreparedScene,
        cameras: Sequence[Camera],
        *,
        target_radius: float | None = None,
    ) -> Generator["Loaded"]:
        _main()
        if self.loaded:
            message = "Only one Nyx scene can be loaded at a time"
            raise RuntimeError(message)
        bindings = Bindings(prepared, target_radius)
        with TemporaryDirectory() as tmp, ExitStack() as cleanup:
            with _native():
                scene, ids = bindings.export(
                    self.sdk, prepared, cameras, Path(tmp).resolve()
                )
                desc = self.bridge.BridgeSceneDesc()
                desc.reference_resize(len(ids))
                for i, uuid in enumerate(ids):
                    ref = self.bridge.SceneReference()
                    ref.targetUUID = uuid
                    desc.set_reference(i, ref)
                if not self.renderer.load_scene(scene, desc):
                    message = "Nyx scene load failed"
                    raise RetryFrame(message)
                cleanup.callback(self._unload)
                del scene, desc
                self.loaded = Loaded(self, bindings, ids, cameras, cleanup)
            yield self.loaded


class Loaded:
    """Map Nyx buffers into PyTorch until just before scene unload."""

    def __init__(
        self,
        runtime: Runtime,
        bindings: Bindings,
        ids: dict[int, int],
        cameras: Sequence[Camera],
        cleanup: ExitStack,
    ) -> None:
        self.runtime = runtime
        self.bindings = bindings
        self.ids = ids
        self.cameras = cameras
        buffers = runtime.bridge.EBridgeBuffer

        def mapped(kind: Any) -> Any:
            exported = runtime.renderer.export_buffer(kind)
            if exported is None:
                message = f"Missing Nyx buffer: {kind}"
                raise RetryFrame(message)
            buffer = runtime.memory.import_buffer(exported)
            cleanup.callback(buffer.release)
            return buffer

        self.eyes = mapped(buffers.CamPos).tensor((len(cameras), 3))
        self.directions = mapped(buffers.CamRot).tensor((len(cameras), 4))
        if ids:
            self.positions = mapped(buffers.RigidGeomPos).tensor((len(ids), 3))
            self.rotations = mapped(buffers.RigidGeomRot).tensor((len(ids), 4))
        color = mapped(buffers.CameraColor)
        self.images = [
            color.tensor((c.height, c.width, 3), runtime.torch.uint8)
            for c in cameras
        ]

    def _check(self) -> None:
        _main()
        if self.runtime.loaded is not self:
            message = "Nyx scene has been unloaded"
            raise RuntimeError(message)

    def upload(self, index: int, cameras: Sequence[Camera]) -> None:
        self._check()
        for original, camera in zip(self.cameras, cameras, strict=True):
            if (
                original.width,
                original.height,
                original.near,
                original.far,
            ) != (
                camera.width,
                camera.height,
                camera.near,
                camera.far,
            ) or not np.array_equal(original.intrinsics, camera.intrinsics):
                message = "Camera profile changed inside a batch"
                raise ValueError(message)
        with _native():

            def write(tensor: Any, values: Any) -> None:
                data = np.ascontiguousarray(values, dtype=np.float32)
                tensor.copy_(self.runtime.torch.from_numpy(data))

            write(self.eyes, [c.pos for c in cameras])
            write(self.directions, [_orientation(c) for c in cameras])
            if self.ids:
                write(self.positions, self.bindings.positions[index])
                write(self.rotations, self.bindings.rotations[index])
            self.runtime.memory.synchronize()
            if not self.runtime.renderer.update_scene():
                message = "Nyx pose update failed"
                raise RetryFrame(message)

    def render(self, view: int) -> np.ndarray:
        self._check()
        with _native():
            # Each camera render advances a frame, even for an unchanged pose.
            renderer = self.runtime.renderer
            if not renderer.update() or not renderer.render_frame(view):
                message = "Nyx render failed"
                raise RetryFrame(message)
            # render_frame writes each camera at offset zero in the same buffer.
            return self.images[view].cpu().numpy()

    def pick(self, view: int, x: int, y: int) -> tuple[int, np.ndarray] | None:
        self._check()
        with _native():
            return self._pick(view, x, y)

    def _pick(self, view: int, x: int, y: int) -> tuple[int, np.ndarray] | None:
        sdk = self.runtime.sdk
        pos = sdk.float3(0, 0, 0)
        ref = self.runtime.bridge.SceneReference()
        if not self.runtime.renderer.pick_pixel(
            view, sdk.uint2(x, y), pos, ref
        ):
            return None
        point = sdk.float3_y_up_a_to_z_up(pos)
        return self.ids.get(int(ref.targetUUID), 0), np.array(
            [point.x, point.y, point.z]
        )
