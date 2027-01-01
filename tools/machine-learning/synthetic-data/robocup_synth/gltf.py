"""Keep glTF materials intact when posing, batching or dressing geometry."""

from collections.abc import Callable, Iterable, Iterator
from copy import deepcopy
from dataclasses import dataclass
from io import BytesIO
from pathlib import Path

import numpy as np
import trimesh
from PIL import Image

from .staging import _pixels, _write_glb, read_glb


@dataclass
class Primitive:
    mesh: trimesh.Trimesh
    material: dict
    uv: np.ndarray | None = None
    tangent: np.ndarray | None = None

    @property
    def pbr(self) -> dict:
        return self.material.setdefault("pbrMetallicRoughness", {})

    def coordinates(self) -> np.ndarray:
        if self.uv is None:
            message = f"Missing UVs on {self.material.get('name')}"
            raise ValueError(message)
        return self.uv

    def dye(self, image: Image.Image | Path) -> None:
        slot = self.pbr.setdefault("baseColorTexture", {"index": {}})
        slot["index"]["source"] = texture(image)["index"]["source"]

    def color(self) -> Image.Image:
        data = self.pbr["baseColorTexture"]["index"]["source"]
        return Image.open(BytesIO(data))


def texture(image: Image.Image | Path) -> dict:
    if isinstance(image, Path):
        return {"index": {"source": image}}
    stream = BytesIO()
    image.save(stream, "PNG", compress_level=1)
    return {"index": {"source": stream.getvalue()}}


def _slots(doc: dict) -> Iterator[dict]:
    for key, value in doc.items():
        if isinstance(value, dict):
            if key.endswith("Texture") and "index" in value:
                yield value
            else:
                yield from _slots(value)


def load(path: Path) -> tuple[trimesh.Scene, dict[str, Primitive]]:
    """Read only geometry with Trimesh. Resolve material indices in the JSON."""
    scene = trimesh.load_scene(path, process=False, skip_materials=True)
    tree, binary = read_glb(path)
    textures = tree.get("textures", [])
    for tex in textures:
        tex["source"] = _pixels(
            path, tree, binary, tree["images"][tex["source"]]
        )
        if "sampler" in tex:
            tex["sampler"] = tree["samplers"][tex["sampler"]]
    for mat in tree.get("materials", []):
        for slot in _slots(mat):
            slot["index"] = textures[slot["index"]]

    def vectors(index: int, width: int) -> np.ndarray:
        acc = tree["accessors"][index]
        view = tree["bufferViews"][acc["bufferView"]]
        if acc["componentType"] != 5126:
            raise ValueError(path)
        return np.ndarray(
            (acc["count"], width),
            "<f4",
            buffer=binary,
            offset=view.get("byteOffset", 0) + acc.get("byteOffset", 0),
            strides=(view.get("byteStride", 4 * width), 4),
        ).astype(float)

    # The loader emits one geometry per primitive, in buffer declaration order.
    entries = (p for m in tree["meshes"] for p in m["primitives"])
    parts = {}
    for (name, mesh), entry in zip(
        scene.geometry.items(), entries, strict=True
    ):
        attrs = entry["attributes"]
        if not isinstance(mesh, trimesh.Trimesh) or set(attrs) - {
            "POSITION",
            "NORMAL",
            "TANGENT",
            "TEXCOORD_0",
        }:
            message = f"Unsupported glTF primitive in {path}: {name}"
            raise ValueError(message)
        mat = (
            tree["materials"][entry["material"]] if "material" in entry else {}
        )
        uv = None
        if "TEXCOORD_0" in attrs:
            uv = vectors(attrs["TEXCOORD_0"], 2)
            uv[:, 1] = 1 - uv[:, 1]
        tangent = vectors(attrs["TANGENT"], 4) if "TANGENT" in attrs else None
        parts[name] = Primitive(mesh, deepcopy(mat), uv, tangent)
    return scene, parts


def parts(path: Path) -> dict[str, Primitive]:
    """Static masters export their vertices in local Z-up coordinates."""
    scene, items = load(path)
    return {
        name: items[str(scene.graph[name][1])]
        for name in scene.graph.nodes_geometry
    }


def _image(data: bytes | Path, view: Callable[[bytes], int]) -> dict:
    if isinstance(data, Path):
        return {"uri": data.name}
    mime = "image/jpeg" if data.startswith(b"\xff\xd8") else "image/png"
    return {"bufferView": view(data), "mimeType": mime}


def _material(
    source: dict,
    add: Callable[[str, dict], int],
    view: Callable[[bytes], int],
    images: dict,
    extensions: set,
) -> int:
    mat = deepcopy(source)
    extensions.update(mat.get("extensions", {}))
    for slot in _slots(mat):
        extensions.update(slot.get("extensions", {}))
        tex = dict(slot["index"])
        data = tex["source"]
        if data not in images:
            images[data] = add("images", _image(data, view))
        tex["source"] = images[data]
        if "sampler" in tex:
            tex["sampler"] = add("samplers", tex["sampler"])
        slot["index"] = add("textures", tex)
    return add("materials", mat)


def write(path: Path, parts: Iterable[Primitive]) -> None:
    """Write local triangles, preserving all material fields and maps."""
    tree: dict = {
        "asset": {"version": "2.0"},
        "scenes": [{"nodes": []}],
        "scene": 0,
    }
    binary = bytearray()
    images = {}
    extensions = set()

    def add(key: str, val: dict) -> int:
        values = tree.setdefault(key, [])
        values.append(val)
        return len(values) - 1

    def view(data: bytes) -> int:
        index = add(
            "bufferViews",
            {"buffer": 0, "byteOffset": len(binary), "byteLength": len(data)},
        )
        binary.extend(data)
        binary.extend(bytes(-len(data) % 4))
        return index

    def array(a: np.ndarray, *, position: bool = False) -> int:
        scalar = a.ndim == 1
        data = np.asarray(a, dtype="<u4" if scalar else "<f4")
        acc = {
            "bufferView": view(data.tobytes()),
            "componentType": 5125 if scalar else 5126,
            "count": len(a),
            "type": "SCALAR" if scalar else f"VEC{a.shape[1]}",
        }
        if position:
            acc.update(
                min=data.min(axis=0).tolist(), max=data.max(axis=0).tolist()
            )
        return add("accessors", acc)

    for part in parts:
        mesh = part.mesh
        attrs = {
            "POSITION": array(mesh.vertices, position=True),
            "NORMAL": array(mesh.vertex_normals),
        }
        if part.uv is not None:
            uv = part.uv.copy()
            uv[:, 1] = 1 - uv[:, 1]
            attrs["TEXCOORD_0"] = array(uv)
        if part.tangent is not None:
            attrs["TANGENT"] = array(part.tangent)
        primitive = {
            "attributes": attrs,
            "indices": array(mesh.faces.ravel()),
            "material": _material(part.material, add, view, images, extensions),
        }
        index = add("meshes", {"primitives": [primitive]})
        tree["scenes"][0]["nodes"].append(
            add("nodes", {"mesh": index, "name": f"part_{index}"})
        )
    if extensions:
        tree["extensionsUsed"] = sorted(extensions)
    tree["buffers"] = [{"byteLength": len(binary)}]
    _write_glb(path, tree, bytes(binary))
