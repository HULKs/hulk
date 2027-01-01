"""Dress authored bodies and yield each posed scene with its catalogue entry."""

from collections.abc import Iterator
from copy import deepcopy
from math import radians
from typing import NamedTuple

import cv2
import numpy as np
import trimesh
from PIL import Image
from scipy.sparse import coo_matrix
from scipy.sparse.csgraph import connected_components

from .. import gltf
from ..assets import Asset
from . import paint
from .cast import SEAT
from .shoes import shoe
from .wardrobe import OUTFITS

# Roughness and maximum distant texture size for each material.
SURFACES = {
    "skin": (0.55, 256),
    "hair": (0.42, 128),
    "top": (0.88, 512),
    "bottom": (0.86, 256),
    "sock": (0.95, 32),
    "gear": (0.45, 64),
    "shoe": (0.68, 256),
}
GAZES = (-radians(30), 0.0, radians(30))


class Region(NamedTuple):
    image: Image.Image
    roughness: float
    scale: tuple[float, float]
    offset: float

    def dress(
        self, source: gltf.Primitive, mesh: trimesh.Trimesh
    ) -> gltf.Primitive:
        part = gltf.Primitive(
            mesh,
            deepcopy(source.material),
            source.coordinates() * self.scale + (0, self.offset),
            source.tangent,
        )
        part.pbr.update(
            roughnessFactor=self.roughness, baseColorFactor=[1, 1, 1, 1]
        )
        return part


def atlas(maps: dict[str, np.ndarray]) -> dict[str, Region]:
    """Pack one shared image. Repeat in U and pad in V for wrapping and mips."""
    width = max(m.shape[1] for m in maps.values())
    top = 0
    bounds = {}
    strips = []
    for part, pixels in maps.items():
        h, w = pixels.shape[:2]
        if width % w:
            message = f"{part} does not tile across the atlas"
            raise ValueError(message)
        pad = max(32, h // 2 if part in {"hair", "sock"} else h // 8)
        tile = (pixels * 255 + 0.5).astype(np.uint8)
        strips.append(
            np.pad(tile, ((pad, pad), (0, width - w), (0, 0)), mode="wrap")
        )
        bounds[part] = (w, h, top + pad + h)
        top += h + 2 * pad
    image = Image.fromarray(np.concatenate(strips))
    result = {}
    for part, (w, h, bottom) in bounds.items():
        result[part] = Region(
            image, SURFACES[part][0], (w / width, h / top), 1 - bottom / top
        )
    return result


def _materials(
    body: dict, look: dict, skin: Image.Image, seed: int
) -> dict[str, dict[str, Region]]:
    rng = np.random.default_rng([31, seed])
    maps = {
        "skin": paint.skin(skin),
        "hair": paint.hair(rng, body["hair_color"]),
        "top": paint.shirt(rng, body["top"], look["top"], 1024),
        "bottom": paint.trousers(rng, body["bottom"], look["bottom"], 1024),
        "sock": paint.sock(rng, look["sock"]),
        "gear": paint.gear(look["strap"]),
        "shoe": shoe(rng, look["shoe_style"], look["shoe"], 1024),
    }
    near = atlas(maps)
    for part, (_, size) in SURFACES.items():
        if len(maps[part]) > size:
            maps[part] = cv2.resize(
                maps[part], (size, size), interpolation=cv2.INTER_AREA
            )
    return {"near": near, "far": atlas(maps)}


def fit_shoe(source: trimesh.Trimesh, fit: dict, side: str) -> trimesh.Trimesh:
    """Roll the toe, mirror for the left foot, and compress the sole at Z=0."""
    points = np.array(source.vertices)
    normals = np.array(source.vertex_normals)
    faces = source.faces
    angle = fit["bend"] * np.clip((points[:, 1] - 0.128 + 0.0175) / 0.035, 0, 1)
    c, s = np.cos(angle), np.sin(angle)
    if fit["bend"]:
        for vectors, y0, z0 in ((points, 0.128, 0.012), (normals, 0, 0)):
            y, z = vectors[:, 1] - y0, vectors[:, 2] - z0
            vectors[:, 1] = y0 + y * c - z * s
            vectors[:, 2] = z0 + y * s + z * c
    if side == "L":
        points[:, 0] *= -1
        normals[:, 0] *= -1
        faces = faces[:, ::-1]
    frame = np.array(fit["frame"])
    basis = frame[:3, :3]
    points = points @ basis.T + frame[:3, 3]
    points[:, 2] = np.maximum(points[:, 2], 0)
    normals = normals @ np.linalg.inv(basis)
    normals /= np.linalg.norm(normals, axis=1, keepdims=True)
    return trimesh.Trimesh(
        points,
        faces,
        vertex_normals=normals,
        process=False,
    )


def _tuck(
    mesh: trimesh.Trimesh, base: np.ndarray, axis: np.ndarray
) -> np.ndarray:
    """Pull the shoulder rim under the collar, leaving nearby hands alone."""
    offset = mesh.vertices - base
    along = offset @ axis
    across = offset - along[:, None] * axis
    distance = np.linalg.norm(offset, axis=1)
    # Weld UV seams to find the connected component through the neck.
    _, index = np.unique(mesh.vertices, axis=0, return_inverse=True)
    edges = index[mesh.edges]
    graph = coo_matrix((np.ones(len(edges)), edges.T))
    _, labels = connected_components(graph, directed=False)
    skin = labels[index]
    collar = skin == skin[distance.argmin()]
    below = np.clip((-along - 0.012) / 0.048, 0, 1)
    shoulder = np.clip((np.linalg.norm(across, axis=1) - 0.05) / 0.035, 0, 1)
    fade = np.clip((0.23 - distance) / 0.05, 0, 1)
    return (below * shoulder * fade * collar)[:, None] * (
        0.18 * across + 0.028 * axis
    )


def _pose(mesh: trimesh.Trimesh, part: str, neck: list, turn: float) -> None:
    base, head = np.asarray(neck, float)
    length = np.linalg.norm(head - base)
    axis = (head - base) / length
    points = np.asarray(mesh.vertices)
    normals = np.asarray(mesh.vertex_normals)
    if turn:
        along = (points - base) @ axis
        center = base + along[:, None] * axis
        near = np.linalg.norm(points - center, axis=1) < 0.22
        angle = turn * (np.clip(along / length + 0.15, 0, 1) * near)
        c, s = np.cos(angle)[:, None], np.sin(angle)[:, None]

        def rotate(v: np.ndarray) -> np.ndarray:
            return (
                v * c
                + np.cross(axis, v) * s
                + (v @ axis)[:, None] * axis * (1 - c)
            )

        normals = rotate(normals)
        mesh.vertices = base + rotate(points - base)
    if part == "skin":
        mesh.vertices = mesh.vertices - _tuck(mesh, base, axis)
    mesh.vertex_normals = normals


def read_landmarks(asset: Asset, definitions: dict) -> dict[str, dict]:
    """Join numeric body measurements to pose names and permitted roles."""
    with np.load(asset.path, allow_pickle=False) as data:
        rows = {key: data[key] for key in data.files}
    people = {}
    for i, name in enumerate(rows["names"]):
        person, recipe = str(name).split(".")
        pose = definitions[recipe]
        supports = {
            key: rows[key][i].tolist() for key in ("head", "hands", "knees")
        }
        if pose["posture"] == "sit":
            supports["seat_height"] = float(rows["seat_height"][i])
        people.setdefault(person, {})[recipe] = {
            "posture": pose["posture"],
            "roles": pose["roles"],
            "stoppage_only": pose.get("stoppage_only", False),
            "neck": rows["neck"][i].tolist(),
            "supports": supports,
            "shoes": {
                side: {
                    "frame": rows["feet"][i, j].tolist(),
                    "bend": float(rows["bend"][i, j]),
                }
                for j, side in enumerate("LR")
            },
        }
    return people


def _figure(
    parts: dict, last: gltf.Primitive, regions: dict, pose: dict, turn: float
) -> list[gltf.Primitive]:
    meshes = []
    for part, source in parts.items():
        mesh = source.mesh.copy(include_cache=True)
        if part in {"skin", "hair", "gear"}:
            _pose(mesh, part, pose["neck"], turn)
        meshes.append(regions[part].dress(source, mesh))
    for side, fit in pose["shoes"].items():
        meshes.append(
            regions["shoe"].dress(last, fit_shoe(last.mesh, fit, side))
        )
    return meshes


def _supports(pose: dict) -> dict:
    supports = pose["supports"].copy()
    if pose["posture"] == "sit":
        if not -0.01 < supports["seat_height"] - SEAT < 0.04:
            raise ValueError(supports["seat_height"])
        supports["seat_height"] = SEAT
    return supports


def dress(
    person: Asset,
    footwear: Asset,
    body: dict,
    poses: dict,
    look: dict,
    outfit: int,
) -> Iterator[tuple[dict, list[gltf.Primitive], Image.Image]]:
    """One outfit shares two atlases across all field and crowd poses."""
    if footwear.id != "shoe_" + look["shoe_style"]:
        raise ValueError(footwear.id)
    meshes = gltf.parts(person.path)
    lasts = gltf.parts(footwear.path)
    groups = {}
    for name, mesh in sorted(meshes.items()):
        recipe, detail, part = name.split(".")
        if part != "shoe":
            groups.setdefault((recipe, detail), {})[part] = mesh
    number = int(person.id.split("_")[-1]) * OUTFITS + outfit
    skin = next(m for name, m in meshes.items() if name.endswith(".skin"))
    materials = _materials(body, look, skin.color(), number)
    rng = np.random.default_rng([37, number])
    identity = f"{person.id}_o{outfit}"
    for recipe, pose in poses.items():
        common = {
            "kind": "human",
            "identity": identity,
            "person": person.id,
            "recipe": recipe,
            "pose": pose["posture"],
            "roles": pose["roles"],
            "stoppage_only": pose["stoppage_only"],
            "supports": _supports(pose),
            "feet": [
                [row[3] for row in fit["frame"][:3]]
                for fit in pose["shoes"].values()
            ],
            "footwear": look["shoe_style"],
            "footwear_color": look["shoe_color"],
            "trousers": look["trousers"],
            "credit": person.credit,
        }
        for detail in (
            ("near", "far") if (recipe, "near") in groups else ("far",)
        ):
            for gaze in GAZES if detail == "far" else (0.0,):
                turn = (
                    gaze if detail == "far" else radians(rng.uniform(-14, 14))
                )
                scene = _figure(
                    groups[recipe, detail],
                    lasts[detail],
                    materials[detail],
                    pose,
                    turn,
                )
                key = f"{identity}_{recipe}_{detail}"
                yield (
                    {
                        **common,
                        "id": f"{key}_g{GAZES.index(gaze)}",
                        "gaze": gaze,
                        "detail": detail,
                        "triangles": sum(len(m.mesh.faces) for m in scene),
                        "bounds": np.array(
                            [
                                np.min(
                                    [m.mesh.bounds[0] for m in scene], axis=0
                                ),
                                np.max(
                                    [m.mesh.bounds[1] for m in scene], axis=0
                                ),
                            ]
                        ).tolist(),
                    },
                    scene,
                    materials[detail]["skin"].image,
                )
