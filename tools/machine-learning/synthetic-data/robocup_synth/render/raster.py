"""Sharp depth and part IDs at the native texels nearest each output ray."""

import threading
from collections.abc import Generator
from contextlib import ExitStack, contextmanager
from functools import lru_cache
from pathlib import Path
from typing import Any

import numpy as np
import trimesh

from ..camera import Camera
from ..prepared import PreparedScene
from ..records import VIEWS
from ..staging import read_glb

# Two low bits of the internal label distinguish surfaces on the same
# person. The exported IDs still identify whole people.
SKIN, SHOE = 1, 2


@lru_cache(maxsize=32)
def outfit(path: Path) -> list[tuple[str, np.ndarray, int]]:
    """Recover garment boundaries from the staged mesh without its texture."""
    tree, _ = read_glb(path)
    scene = trimesh.load_scene(path, process=False, skip_materials=True)
    parts = {}
    # Outfit meshes may be unnamed. Trimesh assigns keys in primitive order.
    for key, entry in zip(scene.geometry, tree["meshes"], strict=True):
        (primitive,) = entry["primitives"]
        name = tree["materials"][primitive["material"]]["name"]
        parts[key] = name.rsplit("_", 1)[-1]
    # Match the node order and transforms of load_mesh in scene.assemble.
    return [
        (
            parts[mesh.metadata["name"]],
            np.asarray(mesh.vertices),
            len(mesh.faces),
        )
        for mesh in scene.dump()
        if isinstance(mesh, trimesh.Trimesh)
    ]


_VERTEX = """
#version 430
in vec3 position;
in mat4 instance_matrix;
uniform mat4 projection;
uniform mat4 view;
layout(std430,binding=1) readonly buffer World { mat4 model[]; };
uniform int part;
void main() {
    gl_Position = (projection * view) * model[(part >> 2)-1]
                  * instance_matrix * vec4(position, 1.0);
}
"""
_FRAGMENT = """
#version 430
uniform int part;
layout(location=0) out int label;
void main() { label = part; }
"""
# Read only the sparse samples. The same texel gives both ID and optical Z.
_GATHER = """
#version 430
layout(local_size_x=16, local_size_y=16) in;
uniform sampler2D depths;
uniform isampler2D labels;
uniform isampler2D texels;
uniform float near_plane;
uniform float far_plane;
layout(std430, binding=0) writeonly buffer Evidence { uvec2 pixels[]; };
void main() {
    ivec2 p = ivec2(gl_GlobalInvocationID.xy);
    ivec2 size = textureSize(texels, 0);
    if (any(greaterThanEqual(p, size))) return;
    ivec2 q = texelFetch(texels, p, 0).xy;
    precise float z = texelFetch(depths, q, 0).r * 2.0 - 1.0;
    precise float divisor = far_plane + near_plane
                           - z * (far_plane - near_plane);
    precise float depth = (near_plane * far_plane) / divisor * 2.0;
    int part = texelFetch(labels, q, 0).r;
    // Float32 cancellation in the last depth bin can put a hit past far.
    if (part != 0) depth = clamp(depth, near_plane, far_plane);
    pixels[p.y * size.x + p.x] = uvec2(floatBitsToUint(depth), part);
}
"""


def _projection(camera: Camera) -> np.ndarray:
    near, far = camera.near, camera.far
    focal = camera.intrinsics[1, 1]
    # Optical coordinates have positive Z forward and positive Y down.
    return np.array(
        [
            [2 * focal / camera.width, 0, 0, 0],
            [0, -2 * focal / camera.height, 0, 0],
            [0, 0, (far + near) / (far - near), -2 * far * near / (far - near)],
            [0, 0, 1, 0],
        ],
        dtype=np.float32,
    )


def _samples(camera: Camera) -> tuple[Camera, np.ndarray]:
    from .image import render_camera, sample_map

    scale = next(
        s for w, h, s in VIEWS if (w, h) == (camera.width, camera.height)
    )
    native = render_camera(camera, scale)
    x, y = sample_map(camera, scale)
    samples = np.rint(np.stack((x, y), axis=-1)).astype(np.int32)
    samples[:, :, 1] = native.height - 1 - samples[:, :, 1]
    if (
        samples.min() < 0
        or samples[:, :, 0].max() >= native.width
        or samples[:, :, 1].max() >= native.height
    ):
        message = "Label rays outside padded colour buffer"
        raise ValueError(message)
    return native, samples


class Raster:
    """One EGL context and one upload per distinct local triangle array."""

    def __init__(
        self, prepared: PreparedScene, ctx: Any, resources: ExitStack
    ) -> None:
        self.owner = threading.current_thread()
        self.ctx = ctx
        self.resources = resources
        self.scene = prepared
        self.program = self._keep(
            ctx.program(vertex_shader=_VERTEX, fragment_shader=_FRAGMENT)
        )
        self.gather = self._keep(ctx.compute_shader(_GATHER))
        self.matrices = self._keep(
            ctx.buffer(reserve=64 * len(prepared.layout.instances))
        )
        self.arrays = []
        # Keep the per-instance multiply. Omitting it changes shader
        # rounding at silhouette edges and equal-depth intersections.
        identity = self._keep(ctx.buffer(np.eye(4, dtype=np.float32)))
        for triangles in prepared.triangles:
            buffer = self._keep(
                ctx.buffer(np.ascontiguousarray(triangles, dtype=np.float32))
            )
            self.arrays.append(
                self._keep(
                    ctx.vertex_array(
                        self.program,
                        [
                            (buffer, "3f", "position"),
                            (identity, "16f /i", "instance_matrix"),
                        ],
                    )
                )
            )
        self.targets = {}

    def _keep(self, resource: Any) -> Any:
        self.resources.callback(resource.release)
        return resource

    def _target(self, camera: Camera) -> tuple:
        key = (
            camera.width,
            camera.height,
            camera.intrinsics.tobytes(),
            camera.near,
            camera.far,
        )
        if key not in self.targets:
            native, samples = _samples(camera)
            size = native.width, native.height
            labels = self._keep(self.ctx.texture(size, 1, dtype="i4"))
            depths = self._keep(self.ctx.depth_texture(size))
            depths.compare_func = ""
            fbo = self._keep(self.ctx.framebuffer([labels], depths))
            texels = self._keep(
                self.ctx.texture(
                    (camera.width, camera.height), 2, samples, dtype="i4"
                )
            )
            output = self._keep(self.ctx.buffer(reserve=samples.nbytes))
            x, y = samples.min(axis=(0, 1))
            w, h = samples.max(axis=(0, 1)) - (x, y) + 1
            fbo.scissor = tuple(map(int, (x, y, w, h)))
            self.targets[key] = (
                _projection(native),
                fbo,
                depths,
                labels,
                texels,
                output,
            )
        return self.targets[key]

    def draw(
        self, index: int, camera: Camera
    ) -> tuple[np.ndarray, np.ndarray, np.ndarray | None]:
        import moderngl as gl

        if threading.current_thread() is not self.owner:
            message = "EGL draw on a different thread"
            raise RuntimeError(message)
        projection, fbo, depths, labels, texels, output = self._target(camera)
        fbo.use()
        fbo.clear(depth=1.0)
        self.ctx.depth_func = "<"
        self.ctx.enable_only(gl.DEPTH_TEST | gl.CULL_FACE)
        self.program["projection"].write(projection.T.tobytes())
        # Round the camera pose at the same precision as the render upload.
        pose = np.linalg.inv(camera.world_to_camera).astype(np.float32)
        self.program["view"].write(np.linalg.inv(pose).T.tobytes())
        self.matrices.write(
            self.scene.transforms[index]
            .astype("f4")
            .transpose(0, 2, 1)
            .tobytes()
        )
        self.matrices.bind_to_storage_buffer(1)
        for i, item in enumerate(self.scene.layout.instances):
            if item.raster is None or not self.scene.active[index, i]:
                continue
            # Only the observing robot can straddle the near clipping plane.
            if item.part.kind == "own_body":
                self.ctx.disable(gl.CULL_FACE)
            else:
                self.ctx.enable(gl.CULL_FACE)
            label = (i + 1) << 2
            array = self.arrays[item.raster]
            if (
                self.scene.layout.capture
                and item.part.kind == "person"
                and item.mesh
            ):
                first = 0
                for name, _, faces in outfit(item.mesh):
                    tag = {"skin": SKIN, "shoe": SHOE}.get(name, 0)
                    self.program["part"].value = label | tag
                    count = 3 * faces
                    array.render(gl.TRIANGLES, vertices=count, first=first)
                    first += count
                if first != array.vertices:
                    raise ValueError(item.mesh)
            else:
                self.program["part"].value = label
                array.render(gl.TRIANGLES)

        for unit, (name, texture) in enumerate(
            (("depths", depths), ("labels", labels), ("texels", texels))
        ):
            texture.use(unit)
            self.gather[name].value = unit
        self.gather["near_plane"].value = camera.near
        self.gather["far_plane"].value = camera.far
        output.bind_to_storage_buffer(0)
        self.gather.run((camera.width + 15) // 16, (camera.height + 15) // 16)
        self.ctx.memory_barrier()
        pixels = np.empty((camera.height, camera.width, 2), dtype=np.int32)
        output.read_into(pixels)
        labels = pixels[:, :, 1]
        surfaces = (
            (labels & 3).astype(np.uint8) if self.scene.layout.capture else None
        )
        return pixels[:, :, 0].view(np.float32).copy(), labels >> 2, surfaces


@contextmanager
def batch(prepared: PreparedScene) -> Generator[Raster]:
    import moderngl as gl

    create: Any = gl.create_standalone_context
    ctx = create(require=430, backend="egl")
    try:
        with ctx, ExitStack() as resources:
            yield Raster(prepared, ctx, resources)
    finally:
        ctx.release()


def draw(
    prepared: PreparedScene, index: int, camera: Camera
) -> tuple[np.ndarray, np.ndarray]:
    """Draw a single independent view, as used for calibration."""
    with batch(prepared) as raster:
        return raster.draw(index, camera)[:2]
