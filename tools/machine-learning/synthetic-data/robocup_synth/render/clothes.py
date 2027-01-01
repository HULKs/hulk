"""Publish dressed poses, team bibs and match balls for reuse across batches."""

import json
from functools import lru_cache
from pathlib import Path

from PIL import Image

from .. import gltf
from ..assets import Asset, Lookup
from ..clothing.cast import CAST, POSES
from ..clothing.equipment import jersey, match_ball
from ..clothing.outfits import dress, read_landmarks
from ..clothing.wardrobe import wardrobe
from ..records import Condition
from ..storage import builder_key, content_key, digest, publish

BUILDER = builder_key("render/clothes.py", "clothing/*.py", "gltf.py")


def _figure(
    path: Path, scene: list[gltf.Primitive], atlas: Path, image: Image.Image
) -> None:
    """Reference one atlas per outfit and detail across all poses and gazes."""
    if not atlas.exists():
        with publish(atlas) as output:
            image.save(output, "PNG", compress_level=1)
    for part in scene:
        part.dye(atlas)
    gltf.write(path, scene)


def _outfit(
    folder: Path,
    person: Asset,
    shoes: Asset,
    body: dict,
    poses: dict,
    look: dict,
    outfit: int,
) -> None:
    rows = []
    for row, scene, image in dress(person, shoes, body, poses, look, outfit):
        path = folder / f"{row['id']}.glb"
        if not path.exists():
            _figure(path, scene, folder / f"{row['detail']}.png", image)
        rows.append(dict(row, sha256=digest(path)))
    # Only advertise the outfit once every pose and its textures exist.
    with publish(folder / "poses.json") as output:
        output.write(json.dumps(rows, allow_nan=False).encode())


@lru_cache(maxsize=256)
def _catalog(folder: Path) -> list[Asset]:
    return [
        Asset(
            row["id"],
            "human",
            folder / f"{row['id']}.glb",
            row["sha256"],
            row["credit"],
            row,
        )
        for row in json.loads((folder / "poses.json").read_bytes())
    ]


def clothes(lookup: Lookup, cache: Path) -> dict[str, Asset]:
    """Index the dressed library by the same IDs on cold and warm starts."""
    landmarks = lookup("landmarks")
    poses = read_landmarks(landmarks, POSES)
    looks = wardrobe({name: body["bottom"] for name, body in CAST.items()})
    library = {}
    for (name, outfit), look in looks.items():
        person = lookup(name)
        shoes = lookup("shoe_" + look["shoe_style"])
        body = CAST[name]
        key = content_key(
            BUILDER,
            name,
            outfit,
            body,
            person.sha256,
            person.credit,
            shoes.sha256,
            landmarks.sha256,
            poses[name],
            look,
        )
        folder = cache / "outfits" / key
        if not (folder / "poses.json").exists():
            _outfit(folder, person, shoes, body, poses[name], look, outfit)
        for asset in _catalog(folder):
            library[asset.id] = asset
    return library


def bib(cut: Asset, color: str, design: str, number: int, cache: Path) -> Path:
    key = content_key(BUILDER, cut.sha256, color, design, number)
    path = cache / "bibs" / f"{key}.glb"
    if not path.exists():
        gltf.write(path, [jersey(cut.path, color, design, number)])
    return path


def ball(asset: Asset, condition: Condition, scratch: Path) -> Path:
    wear, seed = condition.ball_wear, condition.seed
    captured = condition.venue == "capture"
    key = content_key(BUILDER, asset.id, asset.sha256, wear, seed, captured)
    path = scratch / "balls" / f"{key}.glb"
    if not path.exists():
        panels = match_ball(asset.path, wear, seed)
        if captured:
            for panel in panels:
                panel.pbr["roughnessFactor"] = 1.0
        gltf.write(path, panels)
    return path
