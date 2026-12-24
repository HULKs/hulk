"""Command line for building and inspecting the robot models."""

import argparse

import bpy

from .export_glb import export
from .fans import build as build_fans
from .models import CONTROLS, load, require
from .optimize import optimize
from .render import render
from .simulator import export as simulator
from .validate import validate


def build(name: str, root: bpy.types.Object) -> None:
    optimize(name, root)
    validate(name, load(name, optimized=True))
    # Validation changes the pose in memory. Export the saved pose.
    export(name, load(name, optimized=True))


def main() -> None:
    commands = {
        "build": build,
        "optimize": optimize,
        "validate": validate,
        "render": render,
        "export": export,
        "simulator": simulator,
    }
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=commands)
    parser.add_argument(
        "robots", nargs="*", help="k1, t1, t2, g1 (default: all)"
    )
    parser.add_argument(
        "--optimized",
        action="store_true",
        help="Read built copies from output/",
    )
    args = parser.parse_intermixed_args()
    if args.optimized and args.command in {"build", "optimize"}:
        parser.error("build and optimize require source masters")
    for name in args.robots:
        if name not in CONTROLS:
            parser.error(
                f"unknown robot {name!r}; choose from {', '.join(CONTROLS)}"
            )
    require(
        bpy.app.background and not bpy.data.filepath, "Run in a fresh session"
    )
    for name in args.robots or CONTROLS:
        commands[args.command](name, load(name, optimized=args.optimized))


def fans() -> None:
    require(
        bpy.app.background and not bpy.data.filepath, "Run in a fresh session"
    )
    build_fans()
