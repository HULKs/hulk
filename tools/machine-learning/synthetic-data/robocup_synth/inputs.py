"""Resolve a command's asset roots and portable input identity."""

from argparse import ArgumentParser
from dataclasses import dataclass, replace
from pathlib import Path

from . import PROJECT as PROJECT
from . import blender
from .assets import Asset, load_assets
from .recipe import Allocation, load_recipe
from .records import ROBOTS
from .storage import content_key, digest


def add_inputs(parser: ArgumentParser) -> None:
    parser.add_argument(
        "--recipe", type=Path, default=PROJECT / "recipes/paired.yaml"
    )
    parser.add_argument(
        "--asset-dir",
        type=Path,
        action="append",
        default=[],
        help="Additional folder with manifest.tsv (repeatable)",
    )


@dataclass(frozen=True)
class Inputs:
    allocations: tuple[Allocation, ...]
    assets: dict[str, Asset]
    digest: str


def resolve_inputs(
    recipe: Path, asset_dirs: list[Path], *, shipped: Path = PROJECT / "assets"
) -> Inputs:
    """Fail before scheduling if any ball in a requested palette is absent."""
    allocations = load_recipe(recipe)
    assets, identity = load_assets(shipped, *asset_dirs)
    balls = {name for name, asset in assets.items() if asset.kind == "ball"}
    for allocation in allocations:
        if missing := set(allocation.balls) - balls:
            message = (
                f"Missing ball assets for {allocation.name}: {sorted(missing)}"
            )
            raise ValueError(message)
    sources = [
        asset.path for asset in assets.values() if asset.path.suffix == ".blend"
    ]
    if sources:
        converted = blender.provision(
            [*(blender._robot(name) for name in ROBOTS), *sources]
        )
        for name, asset in assets.items():
            if path := converted.get(asset.path):
                assets[name] = replace(
                    asset,
                    path=path,
                    sha256=digest(path),
                    source_sha256=asset.sha256,
                )
    return Inputs(allocations, assets, content_key(digest(recipe), identity))
