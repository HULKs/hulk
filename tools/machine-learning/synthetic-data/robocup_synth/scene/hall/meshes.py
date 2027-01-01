"""Batch repeated modules by material. Keep emitters separate for metering."""

from collections import defaultdict
from collections.abc import Callable, Iterable, Iterator
from math import cos, pi, sin

import numpy as np
import trimesh

from ... import gltf
from ...assets import Lookup
from ...clothing.cast import SEAT
from .structure import Structure, pose


def _repeat(part: gltf.Primitive, matrices: np.ndarray) -> gltf.Primitive:
    """Preserve split vertices, UV seams and authored normals under scaling."""
    source = part.mesh
    linear = matrices[:, :3, :3]
    vertices = (
        np.einsum("kij,nj->kni", linear, source.vertices)
        + matrices[:, None, :3, 3]
    )
    normals = np.einsum(
        "kji,nj->kni", np.linalg.inv(linear), source.vertex_normals
    )
    normals /= np.linalg.norm(normals, axis=2, keepdims=True)
    offsets = np.arange(len(linear))[:, None, None] * len(source.vertices)
    tangent = None
    if part.tangent is not None:
        xyz = np.einsum("kij,nj->kni", linear, part.tangent[:, :3])
        xyz /= np.linalg.norm(xyz, axis=2, keepdims=True)
        tangent = np.column_stack(
            (xyz.reshape(-1, 3), np.tile(part.tangent[:, 3], len(linear)))
        )
    mesh = trimesh.Trimesh(
        vertices=vertices.reshape(-1, 3),
        faces=(source.faces + offsets).reshape(-1, 3),
        vertex_normals=normals.reshape(-1, 3),
        process=False,
    )
    return gltf.Primitive(
        mesh,
        part.material,
        np.tile(part.coordinates(), (len(linear), 1)),
        tangent,
    )


def _glow(quads: list, texture: dict | None = None) -> gltf.Primitive:
    """Each screen uses one quarter of the atlas. Lamps use plain white."""
    positions, windows = zip(*quads, strict=True)
    corners = np.array(positions)
    uv = np.array(windows)[:, [[0, 1], [2, 1], [2, 3], [0, 3]]]
    normals = np.cross(
        corners[:, 1] - corners[:, 0], corners[:, 3] - corners[:, 0]
    )
    normals /= np.linalg.norm(normals, axis=1, keepdims=True)
    indices = np.arange(len(quads))[:, None, None] * 4
    material = {
        "name": "hall_lamps_plain" if texture is None else "hall_screens",
        "pbrMetallicRoughness": {
            "baseColorFactor": [0, 0, 0, 1],
            "metallicFactor": 1,
            "roughnessFactor": 1,
        },
        "emissiveFactor": [1.0, 1.0, 1.0],
        "doubleSided": True,
    }
    if texture is not None:
        material["emissiveTexture"] = texture
    mesh = trimesh.Trimesh(
        vertices=corners.reshape(-1, 3),
        faces=(indices + np.array([[0, 1, 2], [0, 2, 3]])).reshape(-1, 3),
        vertex_normals=np.repeat(normals, 4, axis=0),
        process=False,
    )
    return gltf.Primitive(mesh, material, uv.reshape(-1, 2))


def _lamp_faces(emitter: dict) -> list:
    w, h = np.array(emitter["size"]) / 2
    z = emitter["z"]
    if not emitter.get("round"):
        return [[(-w, h, z), (w, h, z), (w, -h, z), (-w, -h, z)]]
    ring = [(w * cos(a), w * sin(a), z) for a in np.arange(12) * -2 * pi / 12]
    return [[ring[0], *ring[i : i + 3]] for i in range(1, 10, 2)]


def _transform(face: list, matrix: np.ndarray) -> np.ndarray:
    return np.c_[face, np.ones(4)] @ matrix[:3].T


class Kit:
    """Reuse verified asset records and source meshes across venues."""

    def __init__(self, record: Lookup) -> None:
        self.record = record
        self.sources: dict[str, gltf.Primitive] = {}

    def module(self, name: str) -> gltf.Primitive:
        if name not in self.sources:
            [part] = gltf.parts(self.record(name).path).values()
            mesh = part.mesh
            if name == "bleacher":
                # Thicken the front plank so soles clear the floor.
                normals = mesh.vertex_normals.copy()
                mesh.vertices[np.isclose(mesh.vertices[:, 2], 0.4375), 2] = SEAT
                mesh.vertex_normals = normals
            self.sources[name] = part
        return self.sources[name]

    def merge(
        self, parts: Iterable[tuple[str, np.ndarray]]
    ) -> dict[str, gltf.Primitive]:
        groups = defaultdict(list)
        for name, matrix in parts:
            groups[name].append(matrix)
        scene = {}
        for name, group in sorted(groups.items()):
            mesh = _repeat(self.module(name), np.array(group))
            scene[name] = mesh
        return scene

    def build(
        self, hall: dict, dress_prints: Callable[[dict, dict], None]
    ) -> Iterator[tuple[str, dict[str, gltf.Primitive] | gltf.Primitive]]:
        """Emit named meshes in label order for the shared exporter and cache.

        Event artwork is applied to merged boards, benches and tables before
        export. Lighting supplies radiance per instance at render time.
        """
        room = Structure(hall)
        shell, lamps = list(room.structure()), list(room.lamps())
        yield "hall/shell", self.merge([*shell, *lamps])
        props = self.merge(
            (name, pose(x, y, yaw=yaw)) for name, x, y, yaw in hall["dressing"]
        )
        if "sponsors" in hall:
            dress_prints(props, hall)
        yield "hall/dressing", props

        lamps.extend(part for part in shell if part[0] == "hall_lamp_flood")
        yield (
            "hall/lamps",
            _glow(
                [
                    (_transform(face, m), (0.0, 0.0, 1.0, 1.0))
                    for name, m in lamps
                    for face in _lamp_faces(
                        self.record(name).measurements["emitter"]
                    )
                ]
            ),
        )
        if hall["screens"]:
            corners = self.record("screen_stand").measurements["emitter"][
                "corners"
            ]
            texture = self.module("hall_screens").pbr.get("baseColorTexture")
            yield (
                "hall/screens",
                _glow(
                    [
                        (
                            _transform(corners, pose(x, y, yaw=yaw)),
                            (i / 4, 0, (i + 1) / 4, 1),
                        )
                        for i, x, y, yaw in hall["screens"]
                    ],
                    texture,
                ),
            )
        yield "surround/floor_000", self.merge(room.tiles())
