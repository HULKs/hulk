"""Render a front three-quarter preview without modifying the saved scene."""

import bpy
from mathutils import Vector

from .models import OUTPUT


def render(name: str, root: bpy.types.Object) -> None:
    scene = bpy.context.scene
    height = max(
        (obj.matrix_world @ Vector(corner)).z
        for obj in root.children_recursive
        if obj.type == "MESH" and not obj.hide_render
        for corner in obj.bound_box
    )
    target = Vector((0, 0, 0.5)) * height
    bpy.ops.mesh.primitive_plane_add(size=50)
    floor = bpy.data.materials.new("Floor")
    floor.diffuse_color = (0.18, 0.18, 0.18, 1)
    bpy.context.object.data.materials.append(floor)
    for location, power in [
        ((0.45, -1, 1.85), 85),
        ((-0.9, 0.4, 1.4), 72),
        ((0.12, 1.2, 1.2), 34),
    ]:
        bpy.ops.object.light_add(
            type="AREA", location=Vector(location) * height
        )
        light = bpy.context.object
        light.data.energy = power * height**2
        light.data.size = 0.75 * height
        light.rotation_euler = (
            (target - light.location).to_track_quat("-Z", "Y").to_euler()
        )
    bpy.ops.object.camera_add(location=Vector((2.25, -1.05, 1.03)) * height)
    camera = scene.camera = bpy.context.object
    camera.data.lens = 76
    camera.rotation_euler = (
        (target - camera.location).to_track_quat("-Z", "Y").to_euler()
    )
    scene.render.engine = "CYCLES"
    scene.cycles.samples = 16
    scene.cycles.use_denoising = True
    scene.render.resolution_x, scene.render.resolution_y = 768, 1024
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.filepath = str(OUTPUT / f"{name}.png")
    bpy.ops.render.render(write_still=True)
