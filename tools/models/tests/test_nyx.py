"""Small CPU probes for the Blender to Nyx material boundary."""

import json
import struct
from pathlib import Path

import bpy
import pytest
from robot_models.nyx import convert, validate


def material() -> bpy.types.Material:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    return bpy.data.materials.new("Paint")


def test_unbaked_noise() -> None:
    mat = material()
    tree = mat.node_tree
    noise = tree.nodes.new("ShaderNodeTexNoise")
    shader = tree.nodes["Principled BSDF"]
    tree.links.new(noise.outputs["Color"], shader.inputs["Base Color"])
    with pytest.raises(ValueError, match="Paint: Base Color"):
        validate(mat, bake_maps=False)


def test_no_transparency() -> None:
    mat = material()
    mat.node_tree.nodes["Principled BSDF"].inputs["Alpha"].default_value = 0.5
    with pytest.raises(ValueError, match="Paint: unsupported Alpha"):
        validate(mat, bake_maps=True)


def test_baked_mix(tmp_path: Path) -> None:
    mat = material()
    tree = mat.node_tree
    mix = tree.nodes.new("ShaderNodeMixShader")
    for i in [1, 2]:
        shader = tree.nodes.new("ShaderNodeBsdfPrincipled")
        shader.inputs["Base Color"].default_value = (i - 1, 0, 2 - i, 1)
        tree.links.new(shader.outputs[0], mix.inputs[i])
    tree.links.new(
        mix.outputs[0], tree.nodes["Material Output"].inputs["Surface"]
    )
    bpy.ops.mesh.primitive_plane_add()
    obj = bpy.context.object
    obj["bake_size"] = 32
    obj.data.materials.append(mat)
    source = tmp_path / "test.blend"
    dest = tmp_path / "test.glb"
    bpy.ops.wm.save_as_mainfile(filepath=str(source))
    convert(source, dest)
    data = dest.read_bytes()
    size = struct.unpack_from("<I", data, 12)[0]
    doc = json.loads(data[20 : 20 + size])
    assert len(doc["images"]) == 3
    assert "normalTexture" in doc["materials"][0]
    attributes = doc["meshes"][0]["primitives"][0]["attributes"]
    assert {"TANGENT", "TEXCOORD_0"} <= attributes.keys()
    pixels = bpy.context.scene.objects["Plane"].active_material.node_tree.nodes
    image = next(
        n.image
        for n in pixels
        if n.type == "TEX_IMAGE" and n.image.colorspace_settings.name == "sRGB"
    )
    assert tuple(image.pixels[:3]) == pytest.approx((0.735, 0, 0.735), abs=0.01)


def test_normal_strength() -> None:
    mat = material()
    tree = mat.node_tree
    normal = tree.nodes.new("ShaderNodeNormalMap")
    normal.inputs["Strength"].default_value = 0.5
    tree.links.new(
        normal.outputs[0], tree.nodes["Principled BSDF"].inputs["Normal"]
    )
    with pytest.raises(ValueError, match="bake normal space and strength"):
        validate(mat, bake_maps=False)
