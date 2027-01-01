"""Frame one pose and render linear RGBA with Blender's CPU path tracer."""

import json
import sys
from pathlib import Path

import numpy as np

W = 384


def cycles(source: Path, folder: Path) -> None:
    import bpy
    from mathutils import Vector

    bpy.ops.wm.open_mainfile(filepath=str(source))
    scene = bpy.context.scene
    for collection in bpy.data.collections:
        collection.hide_render = False
    meshes = {
        o.get("export_name", o.name): o
        for o in scene.objects
        if o.type == "MESH"
    }
    pose = min((n.split(".")[0] for n in meshes if ".near." in n), default="")
    visible = []
    for name, obj in meshes.items():
        if source.parent.name == "people":
            obj.hide_render = not name.startswith(f"{pose}.near.")
        elif source.parent.name == "shoes":
            obj.hide_render = name != "near"
        elif source.parent.name == "goals":
            obj.hide_render = name.startswith("drape")
        if not obj.hide_render:
            visible.append(name)
    corners = np.array(
        [
            obj.matrix_world @ Vector(v)
            for n in visible
            for obj in [meshes[n]]
            for v in obj.bound_box
        ]
    )
    centre = Vector((corners.max(0) + corners.min(0)) / 2)
    distance = np.linalg.norm(np.ptp(corners, axis=0)) * 1.55
    direction = {
        "goals": (-1, 0.5, 0.3),
        "shoes": (1, 0.5, 0.4),
        "hall": (0.3, -1, 0.3),
    }.get(source.parent.name, (0.4, 1, 0.2))
    if source.parent.parent.name == "robots":
        direction = (1, -0.46, 0.21)
    offset = Vector(direction).normalized() * distance
    bpy.ops.object.camera_add(location=centre + offset)
    camera = scene.camera = bpy.context.object
    camera.rotation_mode = "QUATERNION"
    camera.rotation_quaternion = (-offset).to_track_quat("-Z", "Y")
    camera.data.clip_start = 0.005
    camera.data.lens = 1.4 * camera.data.sensor_width
    world = scene.world = bpy.data.worlds.new("sky")
    tree = world.node_tree
    sky = tree.nodes.new("ShaderNodeTexEnvironment")
    sky.image = bpy.data.images.load(str(folder / "sky.hdr"))
    tree.links.new(
        sky.outputs["Color"], tree.nodes["Background"].inputs["Color"]
    )
    scene.render.engine = "CYCLES"
    scene.render.threads_mode = "FIXED"
    scene.render.threads = 1
    scene.cycles.device = "CPU"
    scene.cycles.samples = 24
    scene.cycles.use_denoising = False
    scene.render.resolution_x = scene.render.resolution_y = W
    scene.render.resolution_percentage = 100
    scene.render.film_transparent = True
    scene.render.image_settings.file_format = "OPEN_EXR"
    scene.render.image_settings.color_mode = "RGBA"
    scene.render.filepath = str(folder / "cycles.exr")
    bpy.ops.render.render(write_still=True)
    pixels = np.empty((W, W, 4), np.float32)
    bpy.data.images.load(scene.render.filepath).pixels.foreach_get(
        pixels.ravel()
    )
    np.save(folder / "cycles.npy", pixels[::-1])
    (folder / "view.json").write_text(
        json.dumps((visible, [list(row) for row in camera.matrix_world]))
    )


if __name__ == "__main__":
    cycles(Path(sys.argv[1]), Path(sys.argv[2]))
