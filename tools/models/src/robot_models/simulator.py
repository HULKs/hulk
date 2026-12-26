"""Export a light copy for the simulator with one mesh per moving part."""

import math

import bmesh
import bpy
from mathutils import Vector

from .models import OUTPUT, require

# Triangles per piece: a floor for small ones and a density for large ones.
FLOOR = 40
PER_METER = 6000
# Meters. Smaller pieces vanish at the simulator's camera distances.
SMALLEST = 0.006


def moves(obj: bpy.types.Object) -> bool:
    return (
        obj.parent is None
        or obj.name.endswith("_link")
        or obj.name.startswith(("Crank_", "Rod bearing"))
    )


def plain(mat: bpy.types.Material) -> None:
    """Drop the grain textures, which are finer than a pixel from the pitch."""
    if mat.node_tree and (node := mat.node_tree.nodes.get("Principled BSDF")):
        for link in list(mat.node_tree.links):
            if link.to_node == node:
                mat.node_tree.links.remove(link)


def area(mesh: bpy.types.Mesh) -> float:
    return sum(face.area for face in mesh.polygons)


def simplified(
    obj: bpy.types.Object, graph: bpy.types.Depsgraph
) -> list[bpy.types.Object]:
    scene = bpy.context.scene.collection.objects
    mesh = bpy.data.meshes.new_from_object(
        obj.evaluated_get(graph), depsgraph=graph
    )
    if "custom_normal" in mesh.attributes:
        mesh.attributes.remove(mesh.attributes["custom_normal"])
    edit = bmesh.new()
    edit.from_mesh(mesh)
    # CAD faces do not share vertices. Weld them, or they would tear apart,
    # and merge flat regions first, because simplifying alone gets stuck there.
    bmesh.ops.remove_doubles(edit, verts=edit.verts, dist=2e-5)
    bmesh.ops.dissolve_limit(
        edit,
        angle_limit=math.radians(1.5),
        verts=edit.verts,
        edges=edit.edges,
        delimit={"MATERIAL"},
    )
    bmesh.ops.triangulate(edit, faces=edit.faces)
    edit.to_mesh(mesh)
    edit.free()

    # Simplify connected pieces separately. Otherwise fine details inside a
    # housing use up the triangles of the housing itself.
    whole = bpy.data.objects.new("Part", mesh)
    scene.link(whole)
    whole.matrix_world = obj.matrix_world
    before = set(scene)
    with bpy.context.temp_override(
        active_object=whole, selected_editable_objects=[whole]
    ):
        bpy.ops.mesh.separate(type="LOOSE")
    pieces = []
    for piece in [whole, *(set(scene) - before)]:
        axes = zip(*(v.co for v in piece.data.vertices), strict=True)
        size = Vector(max(axis) - min(axis) for axis in axes).length
        if size < SMALLEST:
            bpy.data.objects.remove(piece)
            continue
        modifier = piece.modifiers.new("Simplify", "DECIMATE")
        modifier.ratio = min(
            1, (FLOOR + PER_METER * size) / len(piece.data.polygons)
        )
        while True:
            bpy.context.view_layer.update()
            result = bpy.data.meshes.new_from_object(
                piece.evaluated_get(bpy.context.evaluated_depsgraph_get())
            )
            if modifier.ratio == 1 or area(result) > 0.95 * area(piece.data):
                break
            modifier.ratio = min(1, modifier.ratio * 1.5)
        piece.modifiers.clear()
        piece.data = result
        result.shade_smooth()
        result.set_sharp_from_angle(angle=math.radians(40))
        pieces.append(piece)
    return pieces


def add(
    source: bpy.types.Object, pieces: list[bpy.types.Object]
) -> bpy.types.Object:
    """Stand in for a source object with its pieces joined into one mesh."""
    mesh = bpy.data.meshes.new(source.name) if pieces else None
    node = bpy.data.objects.new("Moving part", mesh)
    bpy.context.scene.collection.objects.link(node)
    node.matrix_world = source.matrix_world
    if pieces:
        with bpy.context.temp_override(
            active_object=node, selected_editable_objects=[node, *pieces]
        ):
            bpy.ops.object.join()
    return node


def connect(nodes: dict[bpy.types.Object, bpy.types.Object]) -> None:
    """Rebuild the hierarchy of the sources and take over their names."""
    bpy.context.view_layer.update()
    for source, node in nodes.items():
        parent = source.parent
        while parent and parent not in nodes:
            parent = parent.parent
        if parent:
            world = node.matrix_world.copy()
            node.parent = nodes[parent]
            node.matrix_basis = nodes[parent].matrix_world.inverted() @ world
    bpy.ops.object.select_all(action="DESELECT")
    for source, node in nodes.items():
        label = source.name
        source.name = "Source " + label
        node.name = label
        node.select_set(state=True)


def export(name: str, root: bpy.types.Object) -> None:
    graph = bpy.context.evaluated_depsgraph_get()
    sources = [
        root,
        *(o for o in root.children_recursive if not o.hide_render),
    ]
    parts: dict[bpy.types.Object, list] = {o: [] for o in sources if moves(o)}
    for obj in sources:
        if obj.type != "EMPTY":
            owner = obj
            while owner not in parts:
                owner = owner.parent
            parts[owner].extend(simplified(obj, graph))
    # The rods end here. The simulator needs the points to move the linkage.
    parts |= {o: [] for o in sources if o.name.startswith("Clevis")}
    for mat in bpy.data.materials:
        plain(mat)
    nodes = {source: add(source, pieces) for source, pieces in parts.items()}
    connect(nodes)

    dest = OUTPUT / f"{name}_simulator.glb"
    dest.parent.mkdir(exist_ok=True)
    result = bpy.ops.export_scene.gltf(
        filepath=str(dest),
        export_format="GLB",
        use_selection=True,
        export_animations=False,
        export_texcoords=False,
        export_yup=True,
    )
    require(result == {"FINISHED"}, f"Export failed: {dest}")
    triangles = sum(
        len(node.data.polygons) for node in nodes.values() if node.data
    )
    print(name, triangles, "triangles,", dest.stat().st_size, "bytes")
