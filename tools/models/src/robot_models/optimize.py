"""Bake rigid surfaces into a separate Blender file, keeping the rig live."""

from pathlib import Path

import bpy

from .models import OUTPUT, require

STATIC = {"BEVEL", "BOOLEAN", "DATA_TRANSFER", "SUBSURF"}


def optimize(name: str, root: bpy.types.Object) -> None:
    dest = OUTPUT / f"{name}.blend"
    require(Path(bpy.data.filepath) != dest, "Optimize the source master")
    graph = bpy.context.evaluated_depsgraph_get()
    meshes = {}
    helpers = set()
    # Snapshot all surfaces before changing any shared meshes or cutter inputs.
    for obj in root.children_recursive:
        if obj.type != "MESH" or obj.hide_render or not obj.modifiers:
            continue
        if any(mod.type not in STATIC for mod in obj.modifiers):
            continue
        require(
            not obj.data.shape_keys and not obj.animation_data,
            f"Animated geometry: {obj.name}",
        )
        for mod in obj.modifiers:
            require(mod.show_viewport and mod.show_render, mod.name)
            if mod.type in {"BOOLEAN", "DATA_TRANSFER"} and mod.object:
                helpers.add(mod.object)
        meshes[obj] = bpy.data.meshes.new_from_object(
            obj.evaluated_get(graph),
            preserve_all_data_layers=True,
            depsgraph=graph,
        )
    for obj, mesh in meshes.items():
        obj.modifiers.clear()
        obj.data = mesh
    for helper in helpers:
        if helper.hide_render and helper.users == 1 and not helper.children:
            bpy.data.objects.remove(helper, do_unlink=True)

    bpy.context.view_layer.update()
    OUTPUT.mkdir(exist_ok=True)
    bpy.context.preferences.filepaths.save_version = 0
    result = bpy.ops.wm.save_as_mainfile(
        filepath=str(dest), compress=True, copy=True
    )
    require(result == {"FINISHED"}, f"Failed to save {dest}")
    print(name, len(meshes), "static meshes baked")
