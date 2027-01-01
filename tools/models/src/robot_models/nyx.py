"""Convert one packed Blender master to a Nyx mesh, in a fresh bpy process."""

import argparse
import sys
from pathlib import Path

import bpy
import numpy as np

from . import export_glb
from .controls import controls
from .models import CONTROLS, require


def mix_color(
    material: bpy.types.Material, mix: bpy.types.Node
) -> bpy.types.Node:
    """The mixture of two equal opaque lobes is linear in base colour."""
    tree = material.node_tree
    require(
        all(s.links for s in mix.inputs[1:]), f"{material.name}: missing shader"
    )
    a, b = (s.links[0].from_node for s in mix.inputs[1:])
    require(
        a.type == b.type == "BSDF_PRINCIPLED",
        f"{material.name}: mixed shader types",
    )
    for x, y in zip(a.inputs, b.inputs, strict=True):
        if x.name == "Base Color" or not hasattr(x, "default_value"):
            continue
        require(
            not (x.is_linked or y.is_linked)
            and np.array_equal(x.default_value, y.default_value),
            f"{material.name}: mixed {x.name} lobes cannot be baked exactly",
        )
    blend = tree.nodes.new("ShaderNodeMixRGB")
    for src, dst in zip(
        (mix.inputs[0], a.inputs["Base Color"], b.inputs["Base Color"]),
        blend.inputs,
        strict=True,
    ):
        if src.links:
            tree.links.new(src.links[0].from_socket, dst)
        else:
            dst.default_value = src.default_value
    tree.links.new(blend.outputs[0], a.inputs["Base Color"])
    tree.links.new(
        a.outputs[0], tree.get_output_node("CYCLES").inputs["Surface"]
    )
    return a


def shader(material: bpy.types.Material) -> bpy.types.Node:
    tree = material.node_tree
    output = tree.get_output_node("CYCLES")
    require(
        bool(output and output.inputs["Surface"].links),
        f"{material.name}: missing surface",
    )
    require(
        not any(
            output.inputs[key].is_linked for key in ("Volume", "Displacement")
        ),
        f"{material.name}: volume or displacement is unsupported",
    )
    node = output.inputs["Surface"].links[0].from_node
    if node.type == "MIX_SHADER":
        return mix_color(material, node)
    require(
        node.type == "BSDF_PRINCIPLED",
        f"{material.name}: expected Principled, got {node.type}",
    )
    return node


def validate(
    material: bpy.types.Material,
    *,
    bake_maps: bool,
    robot_grain: bool = False,
) -> None:
    inputs = shader(material).inputs
    defaults = {
        "Alpha": 1,
        "IOR": 1.5,
        "Thin Wall": False,
        "Diffuse Roughness": 0,
        "Specular Tint": (1, 1, 1, 1),
        "Subsurface Weight": 0,
        "Transmission Weight": 0,
        "Anisotropic": 0,
        "Coat Weight": 0,
        "Sheen Weight": 0,
        "Specular IOR Level": 0.5,
        "Thin Film Thickness": 0,
    }
    for key, default in defaults.items():
        socket = inputs[key]
        if socket.is_linked or not np.array_equal(
            socket.default_value, default
        ):
            message = f"{material.name}: unsupported {key}"
            if (
                not bake_maps
                and not socket.is_linked
                and key
                in {
                    "Coat Weight",
                    "Sheen Weight",
                    "Specular IOR Level",
                }
            ):
                print(f"Nyx ignores {material.name}: {key}", file=sys.stderr)
            else:
                raise ValueError(message)
    check_links(material, bake_maps=bake_maps, robot_grain=robot_grain)


def check_normal(material: bpy.types.Material, source: bpy.types.Node) -> None:
    # Nyx ignores glTF normalTexture.scale. Bake non-unit strength.
    strength = source.inputs["Strength"]
    require(
        source.space == "TANGENT"
        and not source.uv_map
        and not strength.is_linked
        and strength.default_value == 1,
        f"{material.name}: bake normal space and strength",
    )
    source = (
        source.inputs["Color"].links[0].from_node
        if source.inputs["Color"].links
        else None
    )
    require(
        bool(
            source
            and source.type == "TEX_IMAGE"
            and source.image
            and source.image.colorspace_settings.name == "Non-Color"
        ),
        f"{material.name}: expected linear normal texture",
    )


def check_links(
    material: bpy.types.Material, *, bake_maps: bool, robot_grain: bool
) -> None:
    inputs = shader(material).inputs
    direct = {
        "Base Color": "TEX_IMAGE",
        "Roughness": "SEPARATE_COLOR",
        "Metallic": "SEPARATE_COLOR",
        "Normal": "NORMAL_MAP",
    }
    for socket in inputs:
        if not socket.is_linked:
            continue
        source = socket.links[0].from_node
        if bake_maps and socket.name in direct:
            continue
        if (
            robot_grain
            and inputs["Normal"].is_linked
            and socket.name in {"Roughness", "Normal"}
        ):
            require(
                inputs["Normal"].links[0].from_node.type == "BUMP",
                f"{material.name}: expected procedural robot grain",
            )
            continue
        require(
            source.type == direct.get(socket.name),
            f"{material.name}: {socket.name} needs a bake UV and bake_size",
        )
        if socket.name == "Normal":
            check_normal(material, source)
        if socket.name in {"Metallic", "Roughness"}:
            color = source.inputs[0]
            require(
                bool(
                    color.links and color.links[0].from_node.type == "TEX_IMAGE"
                ),
                f"{material.name}: bake metallic and roughness",
            )
    if bake_maps:
        require(
            inputs["Emission Strength"].default_value == 0,
            f"{material.name}: cannot fold emission into base color",
        )
    check_images(material, bake_maps=bake_maps)


def check_images(material: bpy.types.Material, *, bake_maps: bool) -> None:
    for n in material.node_tree.nodes:
        if n.type == "TEX_IMAGE":
            require(
                bool(n.image and n.image.packed_file),
                f"{material.name}: pack textures before conversion",
            )
            if not bake_maps:
                require(
                    n.extension == "REPEAT"
                    and n.interpolation == "Linear"
                    and not n.inputs["Vector"].is_linked,
                    f"{material.name}: bake the texture mapping and sampler",
                )


def bake(obj: bpy.types.Object, size: int, channel: str) -> np.ndarray:
    """Bake linear inputs without lighting, including metal surfaces."""
    image = bpy.data.images.new(channel, size, size, float_buffer=True)
    image.colorspace_settings.name = "Non-Color"
    undo = []
    for material in obj.data.materials:
        tree = material.node_tree
        target = tree.nodes.new("ShaderNodeTexImage")
        target.image = image
        tree.nodes.active = target
        surface = tree.get_output_node("CYCLES").inputs["Surface"]
        original = surface.links[0].from_socket
        added = [target]
        if channel != "Normal":
            source = shader(material).inputs[channel]
            emit = tree.nodes.new("ShaderNodeEmission")
            added.append(emit)
            if source.links:
                tree.links.new(
                    source.links[0].from_socket, emit.inputs["Color"]
                )
            else:
                value = source.default_value
                emit.inputs["Color"].default_value = (
                    (value, value, value, 1)
                    if isinstance(value, float)
                    else tuple(value)
                )
            tree.links.new(emit.outputs[0], surface)
        undo.append((tree, added, original, surface))
    kind = "NORMAL" if channel == "Normal" else "EMIT"
    require(
        bpy.ops.object.bake(type=kind, margin=size // 64) == {"FINISHED"},
        f"{obj.name}: failed to bake {channel}",
    )
    for tree, added, original, surface in undo:
        tree.links.new(original, surface)
        for node in added:
            tree.nodes.remove(node)
    pixels = np.empty((size, size, 4), dtype=np.float32)
    image.pixels.foreach_get(pixels.ravel())
    bpy.data.images.remove(image)
    return pixels[..., :3]


def finish(
    obj: bpy.types.Object,
    material: bpy.types.Material,
    size: int,
    *,
    grain: bool = False,
) -> None:
    bpy.ops.object.select_all(action="DESELECT")
    obj.select_set(state=True)
    bpy.context.view_layer.objects.active = obj
    tree = material.node_tree
    inputs = shader(material).inputs
    if not grain:
        color = bake(obj, size, "Base Color").clip(0, 1)
        encoded = np.where(
            color <= 0.0031308,
            12.92 * color,
            1.055 * color ** (1 / 2.4) - 0.055,
        )
        texture = export_glb.texture(tree, material.name, encoded, srgb=True)
        tree.links.new(texture, inputs["Base Color"])
    roughness = bake(obj, size, "Roughness")[..., 0]
    metallic = bake(obj, size, "Metallic")[..., 0]
    normal = bake(obj, size, "Normal")
    packed = np.stack((np.ones_like(roughness), roughness, metallic), axis=-1)
    split = tree.nodes.new("ShaderNodeSeparateColor")
    tree.links.new(
        export_glb.texture(tree, material.name + " MR", packed), split.inputs[0]
    )
    tree.links.new(split.outputs[1], inputs["Roughness"])
    tree.links.new(split.outputs[2], inputs["Metallic"])
    bump = tree.nodes.new("ShaderNodeNormalMap")
    tree.links.new(
        export_glb.texture(tree, material.name + " normal", normal),
        bump.inputs["Color"],
    )
    tree.links.new(bump.outputs[0], inputs["Normal"])


def static() -> None:
    for collection in bpy.data.collections:
        collection.hide_viewport = collection.hide_render = False
    bpy.context.view_layer.update()
    for obj in bpy.context.scene.objects:
        require(
            obj.type == "MESH" and bool(obj.data.materials),
            f"{obj.name}: expected a mesh with materials",
        )
        obj.name = obj.get("export_name", obj.name)
        size = obj.get("bake_size")
        for material in obj.data.materials:
            validate(material, bake_maps=bool(size))
        if size:
            require(bool(obj.data.uv_layers), f"{obj.name}: missing bake UVs")
            material = bpy.data.materials.new(obj.data.name)
            finish(obj, material, size)
            obj.data.materials.clear()
            obj.data.materials.append(material)
            while len(obj.data.uv_layers) > 1:
                obj.data.uv_layers.remove(obj.data.uv_layers[-1])
        if obj.get("export_name"):
            obj.data.name = obj.name


def robot(root: bpy.types.Object) -> None:
    # Sample the original 3D noise at physical scale once per finish.
    scene = bpy.context.scene
    bpy.ops.scene.new(type="NEW")
    temporary = bpy.context.scene
    setup(temporary)
    bpy.ops.mesh.primitive_plane_add(size=export_glb.tile)
    plane = bpy.context.object
    textured = set()
    for material in list(bpy.data.materials):
        if not material.users:
            continue
        validate(material, bake_maps=False, robot_grain=True)
        inputs = shader(material).inputs
        if not inputs["Normal"].is_linked:
            continue
        plane.data.materials.clear()
        plane.data.materials.append(material)
        finish(plane, material, export_glb.size, grain=True)
        textured.add(material)
    bpy.data.objects.remove(plane, do_unlink=True)
    bpy.context.window.scene = scene
    bpy.data.scenes.remove(temporary)
    export_glb.snapshot(root, textured)


def setup(scene: bpy.types.Scene) -> None:
    scene.render.threads_mode = "FIXED"
    scene.render.threads = 1
    scene.render.engine = "CYCLES"
    scene.cycles.device = "CPU"
    scene.cycles.samples = 1


def convert(source: Path, dest: Path) -> None:
    bpy.ops.wm.open_mainfile(filepath=str(source.resolve()))
    setup(bpy.context.scene)
    dest.parent.mkdir(parents=True, exist_ok=True)
    articulated = source.stem in CONTROLS
    if articulated:
        root = bpy.data.objects[source.stem.upper()]
        controls(root, dest.with_suffix(".json"))
        robot(root)
    else:
        static()
    result = bpy.ops.export_scene.gltf(
        filepath=str(dest.resolve()),
        export_format="GLB",
        export_apply=True,
        export_animations=False,
        export_skins=False,
        export_yup=articulated,
        use_selection=articulated,
        export_tangents=True,
    )
    require(result == {"FINISHED"}, f"Export failed: {dest}")
    export_glb.repair_tangents(dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("dest", type=Path)
    args = parser.parse_args()
    convert(args.source, args.dest)
