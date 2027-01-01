"""Centre a supplied football and give it unit radius for field scaling."""

import argparse
import json
import re
from io import BytesIO
from pathlib import Path, PureWindowsPath
from tempfile import TemporaryDirectory
from typing import cast
from zipfile import BadZipFile, ZipFile

import numpy as np
import trimesh
from trimesh.exchange.gltf import export_glb
from trimesh.resolvers import ZipResolver
from trimesh.visual import ColorVisuals

from ..inputs import PROJECT
from ..staging import read_glb
from ..storage import checksum, digest


def normalize(scene: trimesh.Scene) -> trimesh.Scene:
    parts = list(scene.dump())
    if not parts or not all(isinstance(m, trimesh.Trimesh) for m in parts):
        message = "Expected a football mesh"
        raise ValueError(message)
    parts = cast(list[trimesh.Trimesh], parts)
    vertices = np.vstack([m.vertices for m in parts])
    center = (vertices.max(axis=0) + vertices.min(axis=0)) / 2
    radii = np.linalg.norm(vertices - center, axis=1)
    radius = radii.max()
    # Allow recessed seams, but reject boxes even with equal axis lengths.
    if not (
        np.isfinite(radius)
        and radius > 0
        and np.ptp(vertices, axis=0).min() >= 0.9 * 2 * radius
        and radii.min() >= 0.85 * radius
    ):
        message = "Expected a round ball"
        raise ValueError(message)
    for part in parts:
        # Trimesh gives split materials random node suffixes on import.
        if part.metadata.get("from_gltf_primitive"):
            part.metadata.pop("node", None)
        if isinstance(part.visual, ColorVisuals):
            part.visual = part.visual.to_texture()
        part.vertices = (part.vertices - center) / radius
    return trimesh.Scene(parts)


def _download(path: Path) -> tuple[dict, trimesh.Scene]:
    # Resolve URIs only against archive contents, never the local filesystem.
    if path.suffix.lower() == ".zip":
        with ZipFile(path) as archive:
            if sum(f.file_size for f in archive.infolist()) > 256 * 1024**2:
                message = "Unpacked football exceeds 256 MiB"
                raise ValueError(message)
            files = {}
            for entry in archive.infolist():
                name = PureWindowsPath(entry.filename)
                if name.anchor or ".." in name.parts:
                    message = "Unsafe ZIP path"
                    raise ValueError(message)
                files[entry.filename] = archive.read(entry)
        (model,) = [name for name in files if name.endswith(".gltf")]
        data = files[model]
        resolver = ZipResolver(files, str(Path(model).parent))
        scene = trimesh.load_scene(BytesIO(data), "gltf", resolver=resolver)
        return json.loads(data), scene
    tree = read_glb(path)[0]
    with path.open("rb") as stream:
        return tree, trimesh.load_scene(stream, "glb")


def _credit(tree: dict) -> tuple[str, str]:
    fields = tree.get("asset", {}).get("extras", {})
    keys = ("title", "author", "source", "license")
    if not isinstance(fields, dict) or not all(
        isinstance(fields.get(k), str) and fields[k].strip() for k in keys
    ):
        message = "Missing Sketchfab title, author, source or license"
        raise ValueError(message)
    lines = [" ".join(fields[k].split()) for k in keys]
    title, _, source, licence = lines
    if not re.fullmatch(
        r"CC-BY-4\.0( \(https?://creativecommons\.org/licenses/by/4\.0/\))?"
        r"|CC0-1\.0( \(https?://creativecommons\.org/publicdomain/zero/1\.0/\))?",
        licence,
    ):
        message = "Expected a CC-BY-4.0 or CC0-1.0 license"
        raise ValueError(message)
    name = re.sub("[^a-z0-9]+", "_", title.lower()).strip("_")[:80]
    if not name:
        name = "ball_" + checksum(source.encode())[:16]
    # Indented Markdown code keeps creator text literal, including links.
    return name, f"\n    {name}\n    " + "\n    ".join(lines) + "\n"


def prepare(output: Path, downloads: list[Path]) -> None:
    shipped = (PROJECT / "assets/manifest.tsv").read_text().splitlines()
    names = {row.split("\t")[0] for row in shipped[1:]}
    rows = [shipped[0]]
    notices = [
        "We baked transforms, centred each mesh, scaled it to unit radius "
        "and repacked it as GLB.\n"
    ]
    output.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=output.parent) as work:
        for path in downloads:
            tree, scene = _download(path)
            name, credit = _credit(tree)
            if name in names:
                message = f"Duplicate asset ID: {name}"
                raise ValueError(message)
            names.add(name)
            notices.append(credit)
            target = Path(work) / f"{name}.glb"
            unit = normalize(scene)
            target.write_bytes(export_glb(unit, include_normals=True))
            facts = json.dumps({"triangles": len(unit.triangles)})
            rows.append(
                f"{name}\tball\t{target.name}\t{digest(target)}\t{name}\t{facts}"
            )
        (Path(work) / "manifest.tsv").write_text("\n".join(rows) + "\n")
        (Path(work) / "CREDITS.md").write_text("".join(notices))
        output.mkdir()
        for file in Path(work).iterdir():
            file.rename(output / file.name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("downloads", type=Path, nargs="+")
    args = parser.parse_args()
    try:
        prepare(args.output, args.downloads)
    except (ValueError, OSError, BadZipFile) as error:
        parser.error(str(error))
