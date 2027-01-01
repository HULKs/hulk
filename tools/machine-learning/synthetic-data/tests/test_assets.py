"""Small boundary checks for the asset publication format."""

from pathlib import Path

import numpy as np
import pytest
from robocup_synth import MODELS, PROJECT, gltf
from robocup_synth.blender import export, provision
from robocup_synth.clothing.cast import CAST, POSES


def test_failed_export_reports_status_without_setup_advice(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    uv = tmp_path / "uv"
    uv.write_text("#!/bin/sh\nexit 139\n")
    uv.chmod(0o700)
    monkeypatch.setenv("PATH", str(tmp_path))
    with pytest.raises(RuntimeError, match=r"K1.blend .*exit 139") as failure:
        export(Path("K1.blend"), tmp_path)
    assert "uv sync" not in str(failure.value)


def test_missing_uv_explains_blender_setup(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("PATH", str(tmp_path))
    with pytest.raises(
        RuntimeError, match=r"uv sync .*--project \.\./\.\./models"
    ):
        export(Path("K1.blend"), tmp_path)


@pytest.mark.parametrize("pose", ["clasped", "hips"])
def test_wrists_clear_the_waistband(pose: str) -> None:
    """Check the shipped hands against both levels of the fitted trousers."""
    assets = PROJECT / "assets"
    with np.load(assets / "landmarks.npz") as data:
        names, hands = data["names"].tolist(), data["hands"]
    assert len(CAST) == 26 and len(names) == 199
    assert {name.split(".")[1] for name in names} <= POSES.keys()
    sources = list((MODELS / "robocup/people").glob("*.blend"))
    assert len(sources) == len(CAST)
    for source, path in provision(sources).items():
        name = source.stem
        if f"{name}.{pose}" not in names:
            continue
        left, right = hands[names.index(f"{name}.{pose}")]
        parts = gltf.parts(path)
        for level in (
            ("near", "far") if f"{pose}.near.bottom" in parts else ("far",)
        ):
            mesh = parts[f"{pose}.{level}.bottom"].mesh
            points = mesh.vertices
            waist = points[points[:, 2] > points[:, 2].max() - 0.065]
            if pose == "hips":
                assert left[0] < waist[:, 0].min(), name
                assert right[0] > waist[:, 0].max(), name
            else:
                # The fingers meet in front. Leave room for both palms
                # between the wrists and a wrist radius beyond the waist.
                assert left[0] < -0.05 and right[0] > 0.05, name
                assert min(left[1], right[1]) > waist[:, 1].max() + 0.03, name


def test_concurrent_conversion_is_atomic_and_verified(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from concurrent.futures import ThreadPoolExecutor

    from robocup_synth import blender

    monkeypatch.setenv("XDG_CACHE_HOME", str(tmp_path))
    source = tmp_path / "chair.blend"
    source.write_bytes(b"wood")
    calls = []

    def convert(model: Path, dest: Path) -> None:
        calls.append(model)
        dest.write_bytes(model.read_bytes())
        if len(calls) == 1:
            raise InterruptedError

    monkeypatch.setattr(blender, "export", convert)
    with pytest.raises(InterruptedError):
        provision([source])
    assert not list(tmp_path.rglob("*.glb"))
    with ThreadPoolExecutor(max_workers=2) as pool:
        a, b = pool.map(provision, ([source], [source]))
    assert a == b and calls == [source, source]
    a[source].write_bytes(b"bad")
    with pytest.raises(ValueError, match="Damaged conversion"):
        provision([source])
    source.write_bytes(b"steel")
    assert provision([source])[source].read_bytes() == b"steel"
