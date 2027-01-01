"""GLB material properties and the bytes consumed by Nyx."""

import json
import struct
from pathlib import Path

import cv2
import numpy as np
import pytest
import trimesh
from PIL import Image
from robocup_synth.staging import (
    Staging,
    _write_glb,
    read_glb,
    write_dds,
)
from trimesh.creation import box
from trimesh.visual import TextureVisuals
from trimesh.visual.material import PBRMaterial


def test_srgb_and_alpha_mips(tmp_path: Path) -> None:
    pixels = np.zeros((2, 2, 4), np.uint8)
    pixels[0, 0] = pixels[1, 1] = 255
    pixels[:, :, 1] = 128  # A constant midtone checks the inverse transfer too.
    path = tmp_path / "emission.dds"
    write_dds(path, pixels)
    data = path.read_bytes()
    assert data[:4] == b"DDS " and data[84:88] == b"DX10"
    assert struct.unpack_from("<I", data, 128) == (29,)
    assert data[148:] == pixels.tobytes() + bytes([188, 128, 188, 128])


def test_external_pixels_and_sampler_are_part_of_identity(
    tmp_path: Path,
) -> None:
    source = tmp_path / "kit.glb"
    folder = tmp_path / "staged"
    texture = tmp_path / "kit.png"
    color = tmp_path / "color.png"
    assert cv2.imwrite(str(color), np.zeros((2, 2, 3), np.uint8))
    paths = []
    for value, wrap in ((10, 10497), (11, 10497), (11, 33071)):
        tree = {
            "images": [{"uri": texture.name}, {"uri": color.name}],
            "textures": [{"source": 0, "sampler": 0}],
            "samplers": [{"wrapS": wrap}],
            "materials": [{"name": "kit", "emissiveTexture": {"index": 0}}],
        }
        data = json.dumps(tree).encode()
        data += b" " * (-len(data) % 4)
        header = struct.pack(
            "<4s3I4s", b"glTF", 2, 32 + len(data), len(data), b"JSON"
        )
        source.write_bytes(
            header + data + struct.pack("<I4s", 4, b"BIN\0") + b"mesh"
        )
        assert cv2.imwrite(str(texture), np.full((5, 7, 3), value, np.uint8))
        target = Staging(folder).mesh(source, folder)
        staged, payload = read_glb(target)
        assert payload == b"mesh"
        copied = folder / staged["images"][1]["uri"]
        assert copied.read_bytes() == color.read_bytes()
        assert staged["materials"] == tree["materials"]
        assert staged["samplers"] == tree["samplers"]
        paths.append(target)
        assert Staging(folder).mesh(source, folder) == target
        assert (folder / staged["images"][0]["uri"]).is_file()
    assert len(set(paths)) == 3
    assert len(list(folder.glob("*.dds"))) == 2
    source.write_bytes(source.read_bytes()[:-1])
    with pytest.raises(ValueError, match="header"):
        Staging(folder).mesh(source, folder)


def test_one_finish_per_condition(tmp_path: Path) -> None:
    source = tmp_path / "link.glb"
    mesh = box()
    grain = Image.new("RGB", (4, 4), (0, 130, 210))
    mesh.visual = TextureVisuals(
        uv=mesh.vertices[:, :2],
        material=PBRMaterial(
            roughnessFactor=0.5, metallicRoughnessTexture=grain
        ),
    )
    mesh.export(source)
    staged = tmp_path / "frames"
    stage = Staging(staged)
    first = stage.mesh(source, staged, robot_seed=7)
    assert first == stage.mesh(source, staged, robot_seed=7)
    second = stage.mesh(source, staged, robot_seed=8)
    tree, binary = read_glb(first)
    assert len(binary) < len(read_glb(source)[1])
    assert read_glb(second)[0]["images"] == tree["images"]
    assert len(list(staged.glob("*.png"))) == 1
    np.testing.assert_array_equal(
        trimesh.load_mesh(first).triangles, mesh.triangles
    )
    pbr = tree["materials"][0]["pbrMetallicRoughness"]
    assert pbr["metallicRoughnessTexture"] == {"index": 0}
    other = read_glb(second)[0]["materials"][0]["pbrMetallicRoughness"]
    assert pbr["roughnessFactor"] != other["roughnessFactor"]
    assert 0.4 <= pbr["roughnessFactor"] <= 0.6


def test_embedded_screen_uses_srgb_emission(tmp_path: Path) -> None:
    # Without a colour space tag Nyx treats emissive PNG values as linear.
    mesh = box()
    pixels = Image.new("RGB", (4, 4), (30, 45, 80))
    mesh.visual = TextureVisuals(
        uv=mesh.vertices[:, :2],
        material=PBRMaterial(
            emissiveTexture=pixels, emissiveFactor=[1.0, 1.0, 1.0]
        ),
    )
    source, folder = tmp_path / "screen.glb", tmp_path / "staged"
    mesh.export(source)
    raw, binary = read_glb(source)
    assert "bufferView" in raw["images"][0]
    tree, payload = read_glb(Staging(folder).mesh(source, folder))
    assert len(payload) < len(binary)
    assert tree["materials"][0]["emissiveTexture"] == {"index": 0}
    texture = (folder / tree["images"][0]["uri"]).read_bytes()
    assert struct.unpack_from("<I", texture, 128) == (29,)
    assert texture[148:152] == bytes([30, 45, 80, 255])


def test_image_reuse_by_content_and_color_space(tmp_path: Path) -> None:
    mesh = box()
    pixels = Image.new("RGB", (4, 4), "red")
    mesh.visual = TextureVisuals(
        uv=mesh.vertices[:, :2], material=PBRMaterial(baseColorTexture=pixels)
    )
    source = tmp_path / "embedded.glb"
    mesh.export(source)
    stage = Staging(tmp_path / "cache")
    target = stage.mesh(source, tmp_path / "scratch")
    tree, binary = read_glb(target)
    uri = tree["images"][0]["uri"]
    raw, payload = read_glb(source)
    view = raw["bufferViews"][raw["images"][0]["bufferView"]]
    start = view.get("byteOffset", 0)
    data = payload[start : start + view["byteLength"]]
    assert data not in binary
    (tmp_path / "copy.png").write_bytes(data)
    tree["images"] = [{"uri": "copy.png"}]
    tree["materials"] = [
        {"normalTexture": {"index": 0}, "emissiveTexture": {"index": 0}}
    ]
    external = tmp_path / "external.glb"
    _write_glb(external, tree, binary)
    other, _ = read_glb(stage.mesh(external, target.parent))
    assert other["images"][0]["uri"] == uri
    assert other["images"][1]["uri"] != uri
    assert other["materials"][0]["normalTexture"]["index"] == 1
    assert len(stage.textures) == 2


def test_texture_limit(tmp_path: Path) -> None:
    stage = Staging(tmp_path)
    source = tmp_path / "input.glb"
    _write_glb(source, {"images": [{"uri": "image.png"}]}, b"")
    for value in range(512):
        (tmp_path / "image.png").write_bytes(value.to_bytes(2))
        stage.mesh(source, tmp_path)
    stage.mesh(source, tmp_path)
    (tmp_path / "image.png").write_bytes(b"one more")
    with pytest.raises(ValueError, match="512 distinct textures"):
        stage.mesh(source, tmp_path)
