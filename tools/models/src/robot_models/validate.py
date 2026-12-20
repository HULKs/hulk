"""Check self-contained masters and exercise every joint without saving."""

import bpy

from .models import CONTROLS, require


def driven_joints(
    root: bpy.types.Object,
) -> dict[str, tuple[bpy.types.Object, int]]:
    joints = {}
    for obj in root.children_recursive:
        if not obj.animation_data:
            continue
        for curve in obj.animation_data.drivers:
            if curve.data_path != "rotation_euler":
                continue
            for var in curve.driver.variables:
                target = var.targets[0]
                if target.id == root and var.type == "SINGLE_PROP":
                    joints[target.data_path] = (obj, curve.array_index)
    return joints


def validate(name: str, root: bpy.types.Object) -> None:
    scene = bpy.context.scene
    require(not bpy.data.libraries, "External Blender libraries")
    for image in bpy.data.images:
        if image.source == "FILE":
            require(
                image.packed_file is not None, f"Unpacked image: {image.name}"
            )
    keys = list(root.keys())
    require(len(keys) == CONTROLS[name], f"Wrong control count: {name}")
    require(
        len(root.children_recursive) + 1 == len(scene.objects),
        "Detached objects",
    )
    joints = driven_joints(root)
    for key in keys:
        limits = root.id_properties_ui(key).as_dict()
        low, high = limits["min"], limits["max"]
        require(low <= root[key] <= high, f"Out of range: {key}")
        # Move away from the saved pose to detect a dead driver.
        root[key] = low + (high - low) * (
            0.25 if root[key] > (low + high) / 2 else 0.75
        )
    root.update_tag()
    bpy.context.view_layer.update()
    for key in keys:
        joint, axis = joints[f'["{key}"]']
        require(abs(joint.rotation_euler[axis] - root[key]) < 1e-5, key)
    for obj in scene.objects:
        if obj.animation_data:
            require(
                all(c.driver.is_valid for c in obj.animation_data.drivers),
                f"Invalid driver: {obj.name}",
            )
    print(name, len(keys), "controls verified")
