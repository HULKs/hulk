"""Verify the asset library once before planning. Scenes carry asset IDs."""

import csv
import json
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from . import MODELS
from .storage import content_key, digest


@dataclass(frozen=True)
class Asset:
    id: str
    kind: str
    path: Path
    sha256: str
    credit: str
    measurements: dict
    source_sha256: str | None = None

    @property
    def bounds(self) -> list:
        return self.measurements["bounds"]

    @property
    def triangles(self) -> int:
        return self.measurements["triangles"]


type Lookup = Callable[[str], Asset]
COLUMNS = [
    "id",
    "kind",
    "file",
    "sha256",
    "credit",
    "measurements",
]


def load_assets(shipped: Path, *extra: Path) -> tuple[dict[str, Asset], str]:
    """Unique IDs across all folders. Hash verified manifests without paths."""
    assets = {}
    identities = []
    for folder in (shipped, *extra):
        manifest = folder / "manifest.tsv"
        items = _read_manifest(manifest)
        if duplicates := assets.keys() & items.keys():
            message = f"Duplicate asset IDs: {sorted(duplicates)}"
            raise ValueError(message)
        assets.update(items)
        identities.append(digest(manifest))
    return assets, content_key(sorted(identities))


def _read_manifest(manifest: Path) -> dict[str, Asset]:
    """Bind the measurements and attribution in each TSV row to local bytes."""
    root = manifest.parent.resolve()
    assets = {}
    with manifest.open(newline="") as stream:
        rows = csv.DictReader(stream, delimiter="\t", quoting=csv.QUOTE_NONE)
        if rows.fieldnames != COLUMNS:
            message = f"Unexpected asset columns: {rows.fieldnames}"
            raise ValueError(message)
        for row in rows:
            if None in row or not all(row.values()):
                message = f"Incomplete asset row {rows.line_num}"
                raise ValueError(message)
            name = row["id"]
            base = (
                MODELS / "robocup" if row["file"].endswith(".blend") else root
            )
            path = base / row["file"]
            if (
                name in assets
                or Path(row["file"]).is_absolute()
                or not path.resolve().is_relative_to(base)
            ):
                message = f"Duplicate ID or invalid asset path: {name}"
                raise ValueError(message)
            if digest(path) != row["sha256"]:
                message = f"Checksum mismatch for {name}. Check Git LFS files."
                raise ValueError(message)
            measurements = json.loads(row["measurements"])
            if not isinstance(measurements, dict):
                raise TypeError(name)
            assets[name] = Asset(
                name,
                row["kind"],
                path,
                row["sha256"],
                row["credit"],
                measurements,
            )
    if not assets:
        raise ValueError(manifest)
    return assets
