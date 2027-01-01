"""Convert packed masters once, outside the render and planner processes."""

import fcntl
import json
import os
import shutil
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from tempfile import TemporaryDirectory

from .. import MODELS, PROJECT
from ..storage import content_key, digest


def export(source: Path, dest: Path) -> None:
    run("robot_models.nyx", source, dest)


def run(module: str, source: Path, dest: Path) -> None:
    uv = shutil.which("uv")
    if uv is None:
        message = (
            "Cannot find uv on PATH. Install uv and run "
            "'uv sync --managed-python --locked --project ../../models' "
            "from synthetic-data with network access."
        )
        raise RuntimeError(message)
    process = subprocess.run(  # noqa: S603 - fixed repository exporter
        [
            uv,
            "run",
            "--managed-python",
            "--locked",
            "--project",
            str(MODELS),
            "python",
            "-m",
            module,
            str(source.resolve()),
            str(dest.resolve()),
        ],
        cwd=PROJECT,
        check=False,
        stdout=subprocess.DEVNULL,
        env={**os.environ, "CUDA_VISIBLE_DEVICES": "", "PYTHONPATH": ""},
    )
    if process.returncode:
        message = (
            f"Blender export failed for {source.name} "
            f"(exit {process.returncode})"
        )
        raise RuntimeError(message)


def _folder(source: Path) -> Path:
    # The models lock pins bpy, including Blender's glTF exporter.
    files = [
        source,
        MODELS / "uv.lock",
        *sorted((MODELS / "src/robot_models").glob("*.py")),
    ]
    if source.parent.parent == MODELS / "robots":
        from . import links

        files.extend(
            [
                links.CATALOG,
                links.K1_MODEL,
                Path(links.__file__),
                PROJECT / "uv.lock",
                PROJECT / "robocup_synth/gltf.py",
            ]
        )
    key = content_key(source.name, [digest(f) for f in files])
    root = Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache"))
    return root / "robocup-synth" / key


def _convert(source: Path, folder: Path) -> Path:
    root = folder.parent
    root.mkdir(exist_ok=True, parents=True)
    with folder.with_suffix(".lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if not folder.exists():
            with TemporaryDirectory(dir=root) as tmp:
                stage = Path(tmp) / "models"
                stage.mkdir()
                robot = source.parent.parent == MODELS / "robots"
                path = (Path(tmp) if robot else stage) / source.with_suffix(
                    ".glb"
                ).name
                export(source, path)
                if robot:
                    from . import links

                    links.split(source.stem.upper(), path, stage)
                hashes = {p.name: digest(p) for p in stage.iterdir()}
                (stage / "checksums.json").write_text(json.dumps(hashes))
                stage.rename(folder)
        else:
            hashes = json.loads((folder / "checksums.json").read_bytes())
            for name, value in hashes.items():
                if digest(folder / name) != value:
                    message = (
                        f"Damaged conversion for {source.name}. "
                        f"Remove {folder} and retry."
                    )
                    raise ValueError(message)
    return folder / (
        "rig.json"
        if source.parent.parent == MODELS / "robots"
        else source.with_suffix(".glb").name
    )


def _robot(name: str) -> Path:
    stem = name.lower()
    return MODELS / "robots" / stem / f"{stem}.blend"


def rig(name: str) -> Path:
    source = _robot(name)
    return _convert(source, _folder(source)).parent


def provision(sources: list[Path]) -> dict[Path, Path]:
    """Two invocations can share a cold cache, including in-progress work."""
    jobs = [(p, _folder(p)) for p in sources]
    output = {}
    count = sum(not folder.exists() for _, folder in jobs)
    start = time.monotonic()
    if count:
        print(
            f"Converting {count} Blender models on up to four CPU cores "
            f"(roughly {max(1, round(count / 45))} min on first use).",
            file=sys.stderr,
            flush=True,
        )
    with ThreadPoolExecutor(max_workers=4) as pool:
        tasks = {pool.submit(_convert, p, folder): p for p, folder in jobs}
        for i, future in enumerate(as_completed(tasks), 1):
            output[tasks[future]] = future.result()
            if count and (i % 20 == 0 or i == len(jobs)):
                print(
                    f"Models ready {i}/{len(jobs)} "
                    f"in {time.monotonic() - start:.0f}s",
                    file=sys.stderr,
                    flush=True,
                )
    return output
