"""Stage trusted GLB textures and robot finishes for Nyx."""

import base64
import json
import os
import struct
from collections.abc import Iterator
from pathlib import Path

import cv2
import numpy as np

from . import color
from .storage import checksum, content_key, publish


def read_glb(path: Path) -> tuple[dict, bytes]:
    """Read the JSON and optional binary chunk of a GLB 2.0 asset."""
    with path.open("rb") as stream:
        if path.stat().st_size < 20:
            message = f"Truncated GLB header in {path}"
            raise ValueError(message)
        magic, version, total, size, kind = struct.unpack(
            "<4s3I4s", stream.read(20)
        )
        if (magic, version, total, kind) != (
            b"glTF",
            2,
            path.stat().st_size,
            b"JSON",
        ):
            message = f"Invalid GLB header in {path}"
            raise ValueError(message)
        tree = json.loads(stream.read(size))
        if stream.tell() == total:
            return tree, b""
        if stream.tell() + 8 > total:
            message = f"Truncated GLB payload in {path}"
            raise ValueError(message)
        length, kind = struct.unpack("<I4s", stream.read(8))
        if kind != b"BIN\0" or stream.tell() + length != total:
            message = f"Invalid GLB payload in {path}"
            raise ValueError(message)
        return tree, stream.read(length)


def _write_glb(path: Path, tree: dict, binary: bytes) -> None:
    data = json.dumps(tree, separators=(",", ":")).encode()
    data += b" " * (-len(data) % 4)
    with publish(path) as output:
        output.write(
            struct.pack("<4sII", b"glTF", 2, 28 + len(data) + len(binary))
        )
        for kind, chunk in ((b"JSON", data), (b"BIN\0", binary)):
            output.write(struct.pack("<I4s", len(chunk), kind))
            output.write(chunk)


def _pixels(source: Path, tree: dict, binary: bytes, image: dict) -> bytes:
    if uri := image.get("uri"):
        if uri.startswith("data:"):
            return base64.b64decode(uri.split(",", 1)[1])
        return (source.parent / uri).read_bytes()
    view = tree["bufferViews"][image["bufferView"]]
    start = view.get("byteOffset", 0)
    return binary[start : start + view["byteLength"]]


def mip_chain(pixels: np.ndarray) -> Iterator[np.ndarray]:
    """Average light in float32 and alpha in bytes."""
    if pixels.dtype != np.uint8 or pixels.ndim != 3 or pixels.shape[2] != 4:
        message = "Expected 8-bit RGBA"
        raise ValueError(message)
    yield pixels
    x = np.arange(256, dtype=np.float32) / 255
    light = color.linear(x)[pixels[:, :, :3]]
    pixels = pixels[:, :, 3]
    height, width = pixels.shape[:2]
    while max(width, height) > 1:
        width, height = max(1, width // 2), max(1, height // 2)
        pixels = cv2.resize(
            pixels, (width, height), interpolation=cv2.INTER_AREA
        )
        light = cv2.resize(light, (width, height), interpolation=cv2.INTER_AREA)
        encoded = color.srgb(light)
        yield np.dstack(
            (np.rint(encoded * 255).clip(0, 255).astype(np.uint8), pixels)
        )


def write_dds(path: Path, pixels: np.ndarray) -> None:
    """Write all RGBA8 levels with the DX10 header required by Nyx."""
    h, w = pixels.shape[:2]
    count = max(w, h).bit_length()
    with publish(path) as output:
        output.write(
            struct.pack(
                "<4s7I44x", b"DDS ", 124, 0x2100F, h, w, 4 * w, 0, count
            )
        )
        output.write(struct.pack("<2I4s20x", 32, 4, b"DX10"))
        output.write(struct.pack("<I16x", 0x401008))
        output.write(struct.pack("<5I", 29, 3, 0, 1, 0))
        for level in mip_chain(pixels):
            output.write(np.ascontiguousarray(level).data)


def _texture(data: bytes, target: Path) -> None:
    if target.exists():
        return
    pixels = cv2.imdecode(np.frombuffer(data, np.uint8), cv2.IMREAD_UNCHANGED)
    if pixels is None or pixels.dtype != np.uint8:
        message = f"Unsupported texture for {target}"
        raise ValueError(message)
    channels = 1 if pixels.ndim == 2 else pixels.shape[2]
    code = {
        1: cv2.COLOR_GRAY2RGBA,
        3: cv2.COLOR_BGR2RGBA,
        4: cv2.COLOR_BGRA2RGBA,
    }
    write_dds(target, cv2.cvtColor(pixels, code[channels]))


def _geometry(tree: dict, binary: bytes, removed: set[int]) -> bytes:
    """Repack the remaining views without the externalized image bytes."""
    if not removed:
        return binary
    data = bytearray()
    indices = {}
    views = []
    for i, view in enumerate(tree["bufferViews"]):
        if i in removed:
            continue
        indices[i] = len(views)
        start = view.get("byteOffset", 0)
        views.append(dict(view, byteOffset=len(data)))
        data.extend(binary[start : start + view["byteLength"]])
        data.extend(bytes(-len(data) % 4))
    for accessor in tree["accessors"]:
        accessor["bufferView"] = indices[accessor["bufferView"]]
    tree["bufferViews"] = views
    tree["buffers"][0]["byteLength"] = len(data)
    return bytes(data)


def _color_images(tree: dict) -> set[int]:
    """One image may be used for both colour and linear material data."""
    textures = tree.get("textures", [])
    images = tree.get("images", [])
    color = set()
    linear = []
    for material in tree.get("materials", []):
        pbr = material.get("pbrMetallicRoughness", {})
        if base := pbr.get("baseColorTexture"):
            color.add(textures[base["index"]]["source"])
        if light := material.get("emissiveTexture"):
            color.add(textures[light["index"]]["source"])
        linear.extend(
            (
                pbr.get("metallicRoughnessTexture"),
                material.get("normalTexture"),
                material.get("occlusionTexture"),
            )
        )
    for slot in filter(None, linear):
        texture = textures[slot["index"]]
        if texture["source"] in color:
            slot["index"] = len(textures)
            textures.append(dict(texture, source=len(images)))
            images.append(images[texture["source"]])
    return color


def roughness_gain(seed: int) -> float:
    return float(np.random.default_rng([seed, 428]).uniform(0.8, 1.2))


class Staging:
    """One scene's texture inventory, backed by the shared run cache."""

    def __init__(self, folder: Path) -> None:
        self.folder = folder
        self.textures: set[Path] = set()

    def mesh(
        self, source: Path, folder: Path, *, robot_seed: int | None = None
    ) -> Path:
        tree, binary = read_glb(source)
        if not tree.get("images") and robot_seed is None:
            return source
        if robot_seed is not None:
            gain = roughness_gain(robot_seed)
            for material in tree["materials"]:
                pbr = material.setdefault("pbrMetallicRoughness", {})
                pbr["roughnessFactor"] = min(
                    1.0, pbr.get("roughnessFactor", 1.0) * gain
                )
        color = _color_images(tree)
        removed = {
            img["bufferView"]
            for img in tree.get("images", [])
            if "bufferView" in img
        }
        for i, image in enumerate(tree.get("images", [])):
            data = _pixels(source, tree, binary, image)
            space = "srgb" if i in color else "linear"
            suffix = "jpg" if data.startswith(b"\xff\xd8") else "png"
            if i in color:
                # The same map can light an LED and colour a printed board.
                # Nyx reads untagged emissive maps as linear.
                suffix = "dds"
            path = self.folder / f"{checksum(data)}-{space}.{suffix}"
            self.textures.add(path)
            # genesis-nyx#35: larger scenes can abort or render streaks.
            if len(self.textures) > 512:
                message = "Scene exceeds Nyx's limit of 512 distinct textures"
                raise ValueError(message)
            if i in color:
                _texture(data, path)
            elif not path.exists():
                with publish(path) as output:
                    output.write(data)
            tree["images"][i] = {"uri": os.path.relpath(path, folder)}
        binary = _geometry(tree, binary, removed)
        target = folder / f"{content_key(tree, checksum(binary))}.glb"
        if not target.exists():
            _write_glb(target, tree, binary)
        return target
