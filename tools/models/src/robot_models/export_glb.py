"""Export posed, rigid robot hierarchies. Source scenes are never saved."""

import json
import struct
from pathlib import Path

import bpy
import numpy as np

from .models import OUTPUT, require

tile = 0.032
size = 256


def grain_map() -> np.ndarray:
    # Periodic noise at the same physical scale as the workshop's 3D grain.
    rng = np.random.default_rng(42)
    height = np.zeros((size, size))
    for level in range(3):
        n = round(tile * 2700) * 2**level
        grid = rng.normal(0, 0.13 / 2**level, (n, n))
        p = np.arange(size) * n / size
        a = p.astype(int)
        b = (a + 1) % n
        t = p - a
        t = t * t * (3 - 2 * t)
        row = grid[:, a] * (1 - t) + grid[:, b] * t
        height += row[a, :] * (1 - t[:, None]) + row[b, :] * t[:, None]
    return height


def texture(
    tree: bpy.types.NodeTree, name: str, rgb: np.ndarray, *, srgb: bool = False
) -> bpy.types.NodeSocket:
    size = rgb.shape[0]
    image = bpy.data.images.new(name, size, size, alpha=False)
    image.colorspace_settings.name = "sRGB" if srgb else "Non-Color"
    pixels = np.ones((size, size, 4), dtype=np.float32)
    pixels[:, :, :3] = rgb
    image.pixels.foreach_set(pixels.ravel())
    image.update()
    image.pack()
    node = tree.nodes.new("ShaderNodeTexImage")
    node.image = image
    return node.outputs["Color"]


def portable_material(mat: bpy.types.Material, height: np.ndarray) -> bool:
    tree = mat.node_tree
    bump = next((n for n in tree.nodes if n.type == "BUMP"), None)
    if not bump:
        return False
    bsdf = tree.nodes["Principled BSDF"].inputs
    rough = bsdf["Roughness"].default_value
    metal = bsdf["Metallic"].default_value
    packed = np.stack(
        (
            np.ones_like(height),
            rough + 0.15 * height,
            np.full_like(height, metal),
        ),
        axis=-1,
    )
    split = tree.nodes.new("ShaderNodeSeparateColor")
    tree.links.new(texture(tree, mat.name + " ORM", packed), split.inputs[0])
    tree.links.new(split.outputs[1], bsdf["Roughness"])
    tree.links.new(split.outputs[2], bsdf["Metallic"])
    strength = (
        bump.inputs["Strength"].default_value
        * bump.inputs["Distance"].default_value
    )
    dx, dy = [
        (np.roll(height, 1, i) - np.roll(height, -1, i))
        * size
        * strength
        / (2 * tile)
        for i in (1, 0)
    ]
    normals = np.stack((dx, dy, np.ones_like(height)), axis=-1)
    normals /= np.linalg.norm(normals, axis=-1, keepdims=True)
    normal = tree.nodes.new("ShaderNodeNormalMap")
    tree.links.new(
        texture(tree, mat.name + " grain", normals * 0.5 + 0.5),
        normal.inputs["Color"],
    )
    tree.links.new(normal.outputs[0], bsdf["Normal"])
    return True


def project(mesh: bpy.types.Mesh) -> None:
    # Box projection per face avoids stretching on the unwrapped CAD parts.
    vertices = np.empty((len(mesh.vertices), 3), np.float32)
    normals = np.empty((len(mesh.polygons), 3), np.float32)
    indices = np.empty(len(mesh.loops), np.int32)
    counts = np.empty(len(mesh.polygons), np.int32)
    mesh.vertices.foreach_get("co", vertices.ravel())
    mesh.polygons.foreach_get("normal", normals.ravel())
    mesh.polygons.foreach_get("loop_total", counts)
    mesh.loops.foreach_get("vertex_index", indices)
    dominant = np.argmax(abs(normals), axis=1)
    axis = np.repeat(dominant, counts)
    uv = (
        np.column_stack([vertices[indices, (axis + i) % 3] for i in (1, 2)])
        / tile
    )
    # Nyx derives its basis from UVs and ignores tangent handedness.
    # Reverse U on the negative sides to keep every box face right-handed.
    side = normals[np.arange(len(normals)), dominant]
    uv[np.repeat(side < 0, counts), 0] *= -1
    while mesh.uv_layers:
        mesh.uv_layers.remove(mesh.uv_layers[0])
    mesh.uv_layers.new(name="Grain").uv.foreach_set("vector", uv.ravel())


def repair_tangents(path: Path) -> None:
    # MikkTSpace can emit zero tangents on degenerate CAD triangles.
    with path.open("r+b") as f:
        f.seek(12)
        length, kind = struct.unpack("<I4s", f.read(8))
        require(kind == b"JSON", "Missing GLB JSON chunk")
        doc = json.loads(f.read(length))
        start = f.tell() + 8

        def vectors(index: int, width: int) -> np.memmap:
            acc = doc["accessors"][index]
            view = doc["bufferViews"][acc["bufferView"]]
            require(
                acc["componentType"] == 5126
                and "byteStride" not in view
                and acc["type"] == f"VEC{width}",
                "Expected packed float vectors",
            )
            offset = (
                start + view.get("byteOffset", 0) + acc.get("byteOffset", 0)
            )
            return np.memmap(
                f,
                mode="r+",
                dtype="<f4",
                offset=offset,
                shape=(acc["count"], width),
            )

        for mesh in doc["meshes"]:
            for primitive in mesh["primitives"]:
                attrs = primitive["attributes"]
                if "material" in primitive:
                    material = doc["materials"][primitive["material"]]
                    if "normalTexture" in material:
                        require(
                            {"TANGENT", "TEXCOORD_0"} <= attrs.keys(),
                            f"{mesh.get('name')}: missing normal map basis",
                        )
                if "TANGENT" not in attrs:
                    continue
                tangents = vectors(attrs["TANGENT"], 4)
                bad = np.linalg.norm(tangents[:, :3], axis=1) < 0.5
                if bad.any():
                    normals = vectors(attrs["NORMAL"], 3)[bad]
                    basis = np.eye(3)[np.argmin(abs(normals), axis=1)]
                    perpendicular = np.cross(normals, basis)
                    tangents[bad, :3] = perpendicular / np.linalg.norm(
                        perpendicular, axis=1, keepdims=True
                    )


def snapshot(
    root: bpy.types.Object, textured: set[bpy.types.Material] | None = None
) -> tuple[int, int]:
    scene = bpy.context.scene
    graph = bpy.context.evaluated_depsgraph_get()
    originals = [root] + [
        o for o in root.children_recursive if not o.hide_render
    ]
    bpy.ops.object.select_all(action="DESELECT")
    copies = {}
    for obj in originals:
        evaluated = obj.evaluated_get(graph)
        mesh = None
        if obj.type != "EMPTY":
            mesh = bpy.data.meshes.new_from_object(evaluated, depsgraph=graph)
            require(
                bool(mesh and len(mesh.polygons)), f"Empty mesh: {obj.name}"
            )
        copies[obj] = bpy.data.objects.new("Snapshot", mesh)
    if textured is None:
        height = grain_map()
        textured = {
            m
            for m in {
                mat
                for o in copies.values()
                if o.data
                for mat in o.data.materials
            }
            if m and portable_material(m, height)
        }
    for obj, copy in copies.items():
        label = obj.name
        obj.name = "Source " + label
        copy.name = label
        scene.collection.objects.link(copy)
        if obj.parent:
            copy.parent = copies[obj.parent]
            copy.matrix_basis = (
                obj.parent.matrix_world.inverted() @ obj.matrix_world
            )
        else:
            copy.matrix_basis = obj.matrix_world
        if copy.data and any(mat in textured for mat in copy.data.materials):
            project(copy.data)
            tri = copy.modifiers.new("Tangent triangulation", "TRIANGULATE")
            tri.keep_custom_normals = True
        copy.select_set(state=True)
    bpy.context.view_layer.update()
    for obj, copy in copies.items():
        require(
            max(
                abs(v)
                for row in obj.matrix_world - copy.matrix_world
                for v in row
            )
            < 1e-5,
            f"Transform changed: {copy.name}",
        )
    return len(copies), len(textured)


def export(name: str, root: bpy.types.Object) -> None:
    count, textured = snapshot(root)
    dest = OUTPUT / f"{name}.glb"
    dest.parent.mkdir(exist_ok=True)
    result = bpy.ops.export_scene.gltf(
        filepath=str(dest),
        export_format="GLB",
        use_selection=True,
        export_apply=True,
        export_animations=False,
        export_tangents=True,
        export_yup=True,
    )
    require(result == {"FINISHED"}, f"Export failed: {dest}")
    repair_tangents(dest)
    print(
        name,
        count,
        "nodes,",
        textured,
        "textured materials,",
        dest.stat().st_size,
        "bytes",
    )
