"""Shared command line and scene loading for the Blender scripts."""

from pathlib import Path

import bpy

BASE = Path(__file__).resolve().parents[2]
OUTPUT = BASE / "output"
CONTROLS = {"k1": 22, "t1": 23, "t2": 31, "g1": 29}


def require(condition: bool, message: str) -> None:  # noqa: FBT001
    if not condition:
        raise ValueError(message)


def load(name: str, *, optimized: bool = False) -> bpy.types.Object:
    folder = OUTPUT if optimized else BASE / "robots" / name
    path = folder / f"{name}.blend"
    bpy.ops.wm.open_mainfile(filepath=str(path))
    return bpy.data.objects[name.upper()]
