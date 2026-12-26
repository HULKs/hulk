"""Model the simulator's spectators: a few low-poly poses in one GLB file.

The simulator recolors every fan, so the materials only name the garments.
"""

import math
from itertools import pairwise

import bmesh
import bpy
from mathutils import Matrix, Vector

from .models import OUTPUT, require

MATERIALS = {
    "Jersey": (0.03, 0.12, 0.6),
    "Skin": (0.55, 0.32, 0.2),
    "Hair": (0.05, 0.03, 0.02),
    "Trousers": (0.03, 0.04, 0.07),
    "Scarf": (0.9, 0.9, 0.9),
}

# Elbow, wrist and hand of each pose, relative to the hip.
ARMS = {
    "Sit": ((0.24, -0.06, 0.16), (0.13, -0.26, 0.09), (0.09, -0.33, 0.09)),
    "Stand": ((0.26, -0.05, 0.18), (0.09, -0.25, 0.26), (0.03, -0.3, 0.31)),
    "Cheer": ((0.33, -0.04, 0.6), (0.31, -0.08, 0.85), (0.3, -0.1, 0.95)),
    "Scarf": ((0.31, -0.08, 0.56), (0.3, -0.14, 0.8), (0.3, -0.15, 0.88)),
}

# Center, then half width and half depth of each ring. Fans face -Y.
Ring = tuple[Vector, float, float]


def loft(
    bm: bmesh.types.BMesh, material: str, sides: int, rings: list[Ring]
) -> None:
    """Skin a closed tube over elliptical rings, square to its path."""
    centers = [Vector(center) for center, _, _ in rings]
    loops = []
    for i, (_, width, depth) in enumerate(rings):
        path = centers[min(i + 1, len(rings) - 1)] - centers[max(i - 1, 0)]
        turn = Vector((0, 0, 1)).rotation_difference(path.normalized())
        loops.append(
            [
                bm.verts.new(
                    centers[i]
                    + turn
                    @ Vector((math.cos(a) * width, math.sin(a) * depth, 0))
                )
                for a in (math.tau * (k + 0.5) / sides for k in range(sides))
            ]
        )
    # Only the far end can be seen.
    faces = [bm.faces.new(loops[-1])]
    for low, high in pairwise(loops):
        for k in range(sides):
            j = (k + 1) % sides
            faces.append(bm.faces.new((low[k], low[j], high[j], high[k])))
    for face in faces:
        face.material_index = list(MATERIALS).index(material)
        face.smooth = True


def limb(
    bm: bmesh.types.BMesh,
    material: str,
    sides: int,
    radii: tuple[float, ...],
    points: list[Vector] | tuple[Vector, ...],
) -> None:
    rings = [
        (point, radius, radius)
        for point, radius in zip(points, radii, strict=True)
    ]
    loft(bm, material, sides, rings)


def head(bm: bmesh.types.BMesh, neck: Vector) -> None:
    def ring(y: float, z: float, width: float, depth: float) -> Ring:
        return (neck + Vector((0, y, z)), width, depth)

    loft(
        bm,
        "Skin",
        6,
        [
            ring(0.0, -0.04, 0.05, 0.05),
            ring(0.0, 0.05, 0.05, 0.055),
            ring(-0.02, 0.11, 0.078, 0.092),
            ring(-0.01, 0.23, 0.074, 0.086),
        ],
    )
    # The hairline is high at the forehead and low at the neck.
    start = len(bm.verts)
    loft(
        bm,
        "Hair",
        6,
        [
            ring(0.022, 0.15, 0.086, 0.088),
            ring(0.008, 0.22, 0.089, 0.1),
            ring(0.004, 0.27, 0.066, 0.076),
            ring(0.004, 0.29, 0.026, 0.03),
        ],
    )
    bm.verts.ensure_lookup_table()
    tilt = Matrix.Rotation(math.radians(-24), 3, "X")
    pivot = neck + Vector((0, 0, 0.2))
    for vert in bm.verts[start:]:
        vert.co = pivot + tilt @ (vert.co - pivot)


def fan(pose: str) -> bpy.types.Object:
    bm = bmesh.new()
    seated = pose == "Sit"
    hip = Vector((0, 0.02, 0.5 if seated else 0.88))

    def up(y: float, z: float) -> Vector:
        return hip + Vector((0, y, z))

    loft(
        bm,
        "Jersey",
        8,
        [
            (up(0, -0.07), 0.15, 0.105),
            (up(0, 0.1), 0.145, 0.1),
            (up(-0.01, 0.34), 0.185, 0.115),
            (up(0, 0.45), 0.165, 0.09),
            (up(0, 0.51), 0.07, 0.06),
        ],
    )
    head(bm, up(-0.01, 0.52))

    for side in (-1, 1):

        def at(x: float, y: float, z: float, side: int = side) -> Vector:
            return hip + Vector((side * x, y, z))

        if seated:
            leg = [(0.08, 0, 0), (0.11, -0.4, 0), (0.1, -0.42, -0.47)]
        else:
            leg = [(0.1, 0.01, -0.86), (0.09, -0.02, -0.42), (0.075, 0, -0.03)]
        limb(bm, "Trousers", 4, (0.055, 0.066, 0.075), [at(*p) for p in leg])
        shoulder = at(0.17, 0, 0.42)
        elbow, wrist, hand = (at(*point) for point in ARMS[pose])
        sleeve = shoulder.lerp(elbow, 0.85)
        limb(bm, "Jersey", 5, (0.066, 0.058), (shoulder, sleeve))
        limb(
            bm,
            "Skin",
            4,
            (0.044, 0.042, 0.034),
            (shoulder.lerp(elbow, 0.75), elbow, wrist.lerp(hand, 0.8)),
        )

    if pose == "Scarf":
        # It sags between the hands and hangs down on both sides.
        points = []
        for i in range(9):
            x = -0.44 + 0.11 * i
            sag = 0.86 - 0.09 * (1 - (x / 0.3) ** 2)
            points.append(up(-0.17, min(sag, 0.86)) + Vector((x, 0, 0)))
        scarf = [bm.verts.new(p + Vector((0, 0, 0.075))) for p in points]
        lower = [bm.verts.new(p - Vector((0, 0, 0.075))) for p in points]
        for i in range(8):
            corners = (lower[i], lower[i + 1], scarf[i + 1], scarf[i])
            face = bm.faces.new(corners)
            face.material_index = list(MATERIALS).index("Scarf")
            face.smooth = True

    mesh = bpy.data.meshes.new(pose)
    bmesh.ops.triangulate(bm, faces=bm.faces)
    bm.to_mesh(mesh)
    bm.free()
    for name in MATERIALS:
        mesh.materials.append(bpy.data.materials[name])
    mesh.set_sharp_from_angle(angle=math.radians(75))
    node = bpy.data.objects.new(pose, mesh)
    bpy.context.scene.collection.objects.link(node)
    return node


def build() -> None:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    for name, color in MATERIALS.items():
        material = bpy.data.materials.new(name)
        material.diffuse_color = (*color, 1)
        material.use_nodes = True
        shader = material.node_tree.nodes["Principled BSDF"]
        shader.inputs["Base Color"].default_value = (*color, 1)
    fans = [fan(pose) for pose in ARMS]
    dest = OUTPUT / "fans.glb"
    dest.parent.mkdir(exist_ok=True)
    result = bpy.ops.export_scene.gltf(
        filepath=str(dest),
        export_format="GLB",
        export_animations=False,
        export_texcoords=False,
        export_yup=True,
    )
    require(result == {"FINISHED"}, f"Export failed: {dest}")
    for node in fans:
        print(node.name, len(node.data.polygons), "triangles")
    print(dest, dest.stat().st_size, "bytes")
