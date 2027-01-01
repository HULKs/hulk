"""Resolve a command's asset roots and portable input identity."""

from argparse import ArgumentParser
from dataclasses import dataclass, replace
from functools import cached_property, lru_cache
from pathlib import Path

from . import PROJECT as PROJECT
from . import blender
from .assets import Asset, Lookup, load_assets
from .captures.venue import Venue, load_venue
from .recipe import Allocation, Captured, load_recipe
from .records import ROBOTS
from .storage import content_key, digest

PAIRED = PROJECT / "recipes/paired.yaml"
type Captures = dict[str, tuple[Captured, Venue]]


@lru_cache(maxsize=3)
def cached_venue(lookup: Lookup, field_id: str) -> Venue:
    """Share surveys only for verified, immutable input catalogs."""
    try:
        return load_venue(lookup, field_id)
    except KeyError as error:
        message = f"Missing capture asset: {error}"
        raise ValueError(message) from error


def add_inputs(parser: ArgumentParser, *, smoke: bool = False) -> None:
    parser.add_argument(
        "--recipe", type=Path, default=None if smoke else PAIRED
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

    @cached_property
    def captures(self) -> Captures:
        """One survey per physical field, shared across its appearances."""
        fields = {}
        result = {}
        for allocation in self.allocations:
            spec = allocation.venue
            if not isinstance(spec, Captured):
                continue
            if spec.field_id not in fields:
                fields[spec.field_id] = cached_venue(
                    self.assets.__getitem__, spec.field_id
                )
            venue = fields[spec.field_id]
            if spec.appearance not in venue.manifest.appearances:
                message = f"Unknown appearance for {allocation.name}"
                raise ValueError(message)
            result[allocation.name] = spec, venue
        return result


def resolve_inputs(
    recipe: Path | None,
    asset_dirs: list[Path],
    *,
    shipped: Path = PROJECT / "assets",
) -> Inputs:
    """Fail before scheduling if any ball in a requested palette is absent."""
    allocations = load_recipe(recipe or PAIRED)
    assets, identity = load_assets(shipped, *asset_dirs)
    if recipe is None:
        # Without a smoke recipe, exercise every supplied appearance. Keep
        # frame names independent of private field IDs and directory order.
        fields = sorted(a.id for a in assets.values() if a.kind == "capture")
        captures = (
            Captured(key, look, "small")
            for key in fields
            for look in cached_venue(
                assets.__getitem__, key
            ).manifest.appearances
        )
        allocations += tuple(
            Allocation(f"capture-{i}", spec, i, 1, allocations[0].balls)
            for i, spec in enumerate(captures)
        )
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
    inputs = Inputs(
        allocations, assets, content_key(digest(recipe or PAIRED), identity)
    )
    for _, venue in inputs.captures.values():
        from .scene.robots import pool

        for speed in ("", "close", "foot", "ball"):
            pool("train", "kicking", venue.manifest.field.ball_radius, speed)
    return inputs
