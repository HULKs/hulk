"""Follow authored data through edits, GLB publication and Nyx staging."""

from dataclasses import replace
from io import BytesIO
from pathlib import Path

import numpy as np
import pytest
from PIL import Image
from robocup_synth import PROJECT, blender, gltf, staging
from robocup_synth.assets import Asset, load_assets
from robocup_synth.clothing.equipment import jersey, match_ball
from robocup_synth.clothing.outfits import atlas
from robocup_synth.scene import goals, observer, stadium


@pytest.fixture(scope="module")
def models() -> dict[str, Asset]:
    assets, _ = load_assets(PROJECT / "assets")
    names = (
        "classic",
        "dleom_football",
        "K1-bib",
        "goal_tube_small",
        "board_0",
        "event_prints",
        "bleacher",
        "table_2",
        "hall_wall_panel",
        "person_00",
        "shoe_runner",
    )
    paths = blender.provision([assets[name].path for name in names])
    return {n: replace(assets[n], path=paths[assets[n].path]) for n in names}


def _check(
    tmp: Path, source: gltf.Primitive, result: gltf.Primitive, *edits: str
) -> None:
    path = tmp / "edited.glb"
    gltf.write(path, [result])
    target = staging.Staging(tmp / "maps").mesh(path, tmp)
    [actual] = gltf.parts(target).values()
    expected = source.material
    # Compare every JSON field, including samplers and shader extensions.
    # A print may change its pixels without losing its sampler or UV transform.
    for edit in edits:
        a, b = expected, actual.material
        *parents, key = edit.split(".")
        for parent in parents:
            a, b = a[parent], b[parent]
        assert key in b
        a[key] = b[key]
    pbr = expected.get("pbrMetallicRoughness", {})
    for color in (pbr.get("baseColorTexture"), expected.get("emissiveTexture")):
        if color:
            data = color["index"]["source"]
            if not data.startswith(b"DDS "):
                pixels = Image.open(BytesIO(data)).convert("RGBA")
                dest = tmp / "expected.dds"
                staging.write_dds(dest, np.array(pixels))
                color["index"]["source"] = dest.read_bytes()
    assert actual.material == expected
    np.testing.assert_array_equal(
        actual.tangent,
        None if result.tangent is None else result.tangent.astype("f"),
    )


PBR = "pbrMetallicRoughness."
INK = PBR + "baseColorTexture.index.source"
ROUGH = PBR + "roughnessFactor"


@pytest.mark.parametrize(
    "name",
    [
        "classic",
        "dleom_football",
        "K1-bib",
        "goal_tube_small",
        "board_0",
        "bleacher",
        "table_2",
        "hall_wall_panel",
        "person_00",
        "shoe_runner",
    ],
)
def test_variation(tmp_path: Path, models: dict[str, Asset], name: str) -> None:
    event = stadium.Event(models.__getitem__)
    path = models[name].path
    parts = gltf.parts(path)
    original = next(iter(parts.values()))
    match name:
        case "classic" | "dleom_football":
            for i, (before, after) in enumerate(
                zip(parts.values(), match_ball(path, 0.2, 4), strict=True)
            ):
                changes = (
                    (ROUGH, INK)
                    if "baseColorTexture" in before.pbr
                    else (ROUGH,)
                )
                _check(tmp_path / str(i), before, after, *changes)
        case "K1-bib":
            printed = observer.drape(jersey(path, "red", "band", 3), 1)
            _check(tmp_path, original, printed, PBR + "baseColorTexture")
        case "goal_tube_small":
            post = goals.frame_parts(gltf.parts(path), goals.choose(1))[
                "post_neg"
            ][0]
            _check(tmp_path, parts["post_neg"], post, PBR + "baseColorFactor")
        case "board_0":
            sign = event.sign(name, 5, 0.65, "led")
            _check(
                tmp_path,
                original,
                sign,
                PBR + "baseColorTexture",
                ROUGH,
                PBR + "baseColorFactor",
                PBR + "metallicFactor",
                "emissiveFactor",
                "emissiveTexture",
            )
        case "bleacher" | "table_2":
            stain = event.stained(name, 1)
            _check(tmp_path, original, replace(original, material=stain), INK)
        case "person_00" | "shoe_runner":
            key = "shoe" if name == "shoe_runner" else "skin"
            if key == "skin":
                original = next(
                    p for n, p in parts.items() if n.endswith(".skin")
                )
            patch = atlas({key: np.ones((32, 32, 3))})[key]
            dressed = patch.dress(original, original.mesh)
            dressed.dye(patch.image)
            _check(
                tmp_path,
                original,
                dressed,
                PBR + "baseColorTexture",
                PBR + "baseColorFactor",
                ROUGH,
            )
        case _:
            wall = event.merge([(name, np.eye(4))])[name]
            _check(tmp_path, original, wall)


def test_robot(tmp_path: Path) -> None:
    folder = blender.rig("K1")
    path = folder / "Trunk.glb"
    source = list(gltf.parts(path).values())
    target = staging.Staging(tmp_path / "maps").mesh(
        path, tmp_path, robot_seed=3
    )
    gain = np.random.default_rng([3, 428]).uniform(0.8, 1.2)
    for before, after in zip(source, gltf.parts(target).values(), strict=True):
        before.pbr["roughnessFactor"] = min(
            1.0, before.pbr.get("roughnessFactor", 1) * gain
        )
        assert before.material == after.material
