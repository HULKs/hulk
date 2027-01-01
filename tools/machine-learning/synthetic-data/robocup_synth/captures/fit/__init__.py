"""Fit, inspect and publish a private captured field."""

import sys
from fcntl import ioctl
from functools import cache
from itertools import pairwise
from pathlib import Path
from shutil import copyfile
from tempfile import TemporaryDirectory

import numpy as np
import trimesh
import yaml
from scipy.spatial import KDTree

from ... import PROJECT
from ...assets import load_assets
from ...labels.lines import SAMPLE_STEP
from ...recipe import load_yaml
from ...storage import digest
from ..marks import check_crossings
from ..ply import read_splat
from ..probes import Meter
from ..review import consecutive, nearby_trace, sample
from ..survey import Survey
from ..venue import Manifest, load_venue, write_manifest
from .editor import page
from .paint import GRID, layers, survey_paint
from .registration import CHECKS, POSTS, Draft, cloud, register, transform
from .solids import coverage, geometry, lights


def unsupported(
    tree: KDTree, key: str, axis: np.ndarray, radius: float, confirmed: set[str]
) -> list[str]:
    path = sample(axis)
    hits = np.flatnonzero(tree.query(path)[0] <= radius + 0.025)
    bounds = np.r_[-1, hits, len(path)]
    issues = []
    for a, b in pairwise(bounds):
        if (b - a - 1) * SAMPLE_STEP <= 0.25:
            continue
        start, end = path[[a + 1, b - 1]].round(3).tolist()
        span = f"{key} {start} to {end} m"
        if span not in confirmed:
            issues.append(f"{span} unsupported. Inspect and confirm this span.")
    return issues


def evidence(
    d: Draft,
    name: str,
    data: np.ndarray,
    white: np.ndarray,
    local: np.ndarray,
    arrays: dict,
    report: list[str],
) -> list[str]:
    needed = []
    confirmed = d.confirm.get(name, set())
    contrast = KDTree(local)
    for k, v in arrays.items():
        if k.startswith("line."):
            needed.extend(unsupported(contrast, k[5:], v.mean(1), 0, confirmed))
    solid = (
        d.blockers.keys()
        | d.rails.keys()
        | d.meshes.keys()
        | (d.hand.keys() & set(POSTS))
    )
    tape = (d.ribbons.keys() | d.hand.keys()) - solid
    for keys, points in ((solid, data[:, :3]), (tape, white)):
        if not keys:
            continue
        tree = KDTree(points)
        for k in sorted(keys):
            for i, (r, p) in enumerate(d.rails.get(k, [])):
                needed.extend(
                    unsupported(tree, f"{k}[{i}]", np.array(p), r, confirmed)
                )
            if k in solid:
                mesh = trimesh.Trimesh(
                    arrays["vertices." + k], arrays["faces." + k], process=False
                )
                samples = trimesh.sample.sample_surface(mesh, 256, seed=0)[0]
                radius = min(0.12, mesh.extents.min() / 2 + 0.02)
            else:
                samples = sample(arrays["line." + k].mean(1))
                radius = 0.025
            good = np.count_nonzero(tree.query(samples)[0] <= radius)
            status = f"{k} surface {good}/{len(samples)}"
            if good < len(samples) * 0.4 and k not in confirmed:
                needed.append(f"{status}. Inspect and confirm for {name}.")
            report.append(status)
    return needed


def verify(d: Draft, m: Manifest, predicted: dict, report: list[str]) -> None:
    unknown = d.picks.keys() - predicted.keys() - d.omit - {"above"}
    if unknown:
        message = f"Unknown picks {sorted(unknown)}"
        raise ValueError(message)
    for name in d.picks.keys() & predicted.keys():
        seed = transform(m.source_to_field.matrix(), np.array(d.picks[name]))
        error = np.linalg.norm(seed - predicted[name]) * 1000
        report.append(f"{name} axis error {error:.1f} mm")
        if error >= 25:
            message = f"Re-pick {name}: {error:.1f} mm from measured axis"
            raise ValueError(message)
    missing = {
        k for k in CHECKS if k.removesuffix("_top") not in d.omit
    } - d.checks.keys()
    invalid = d.checks.keys() - predicted.keys() | (
        d.checks.keys() & d.picks.keys()
    )
    if missing or invalid:
        message = f"Missing checks {sorted(missing)}, invalid {sorted(invalid)}"
        raise ValueError(message)
    errors = {}
    for name, p in d.checks.items():
        delta = (
            transform(m.source_to_field.matrix(), np.array(p)) - predicted[name]
        )
        errors[name] = np.linalg.norm(delta) * 1000
        report.append(
            f"{name} withheld {errors[name]:.1f} mm, dz {delta[2] * 1000:+.1f}"
        )
    paint = [v for k, v in errors.items() if not k.endswith("_top")]
    if not paint:
        message = "Supply independent paint checks"
        raise ValueError(message)
    median, high = np.percentile(paint, [50, 95])
    worst = max(errors, key=errors.__getitem__)
    report.append(f"Paint median {median:.1f}, p95 {high:.1f} mm")
    if median > 10 or high > 20 or errors[worst] >= 25:
        message = f"Withheld checks failed at {worst} ({errors[worst]:.1f} mm)"
        raise ValueError(message)


def doubtful_stretches(d: Draft, arrays: dict) -> dict:
    result = {}
    for name, points in d.doubts.items():
        try:
            path = sample(np.array(points))
        except ValueError:
            if not points:
                raise
            path = np.array(points[:1])
        trace = np.asarray(points)
        distances = {}
        for key, v in arrays.items():
            if not key.startswith("line."):
                continue
            axis = v.mean(1)
            stations = sample(v).mean(1)
            if (
                len(path) >= 3
                and nearby_trace(path, axis[:-1], axis[1:]).all()
                and consecutive(nearby_trace(stations, trace[:-1], trace[1:]))
            ):
                result["doubt." + name] = trace
                break
            distances[key] = KDTree(stations).query(path)[0].max()
        else:
            nearest = min(distances, key=distances.__getitem__)
            message = (
                f"Trace {name} along at least 3 stations. Nearest: {nearest}"
            )
            raise ValueError(message)
    return result


def measure(
    d: Draft,
    m: Manifest,
    data: np.ndarray,
    arrays: dict,
    report: list[str],
    issues: list[str],
    name: str,
) -> dict:
    grid, white, local, fine = layers(
        data, m.field, tuple(d.floor_boxes.get(name, ()))
    )
    if m.response.detail == "baked" and fine < 0.10:
        hint = (
            f"{name} has low fine carpet contrast ({fine:.1%}). "
            "Baked detail may blur turf. Try response.detail: noise or a tile."
        )
        report.append(hint)
        sys.stderr.write(hint + "\n")
    floor = Survey(
        grid,
        GRID,
        {},
        {},
        {},
        coverage(d),
        np.array(d.lamps),
        np.array(d.panels).reshape(-1, 8),
        np.array(d.fixtures).reshape(-1, 2),
        {},
    )
    ribbons, anchors = survey_paint(d, m.field, floor, white, report, issues)
    try:
        check_crossings(anchors, ribbons, d.ignore_crossings)
    except ValueError as exc:
        issues.append(str(exc))
    arrays.update({"line." + k: v for k, v in ribbons.items()})
    solids, tops = geometry(
        d, m.source_to_field, m.field, floor, white, anchors, report, issues
    )
    arrays.update(solids)
    issues.extend(evidence(d, name, data, white, local, arrays, report))
    arrays.update(
        heights=grid,
        coverage=floor.coverage,
        anchor_ids=np.array(list(anchors)),
        anchor_xyz=np.array([p for _, p in anchors.values()]),
        anchor_classes=np.array([c for c, _ in anchors.values()]),
        lamps=floor.lamps,
        panels=floor.panels,
        fixtures=floor.fixtures,
    )
    return {k: p for k, (_, p) in anchors.items()} | tops


def agreement(
    d: Draft,
    name: str,
    arrays: dict,
    other: dict,
    reference: dict,
    measured: dict,
    report: list[str],
) -> None:
    for key, p in reference.items():
        if np.linalg.norm(measured[key] - p) >= 0.025:
            message = f"{name} disagrees at {key}. Check registration."
            raise ValueError(message)
    errors = {
        "floor": np.percentile(abs(other["heights"] - arrays["heights"]), 95)
    }
    manual = d.ribbons.keys() | d.hand.keys()
    for key, v in arrays.items():
        if key.startswith("line.") and key[5:] not in manual:
            distance = np.linalg.norm((other[key] - v).mean(1), axis=1)
            if distance.max() >= 0.025:
                message = (
                    f"{name} disagrees at {key} station {distance.argmax()}"
                )
                raise ValueError(message)
            errors[key] = np.percentile(distance, 95)
    worst = max(errors, key=errors.__getitem__)
    report.append(f"{name} worst p95 {worst} {errors[worst] * 1000:.1f} mm")
    if errors[worst] > 0.02:
        message = f"{name} disagrees at {worst}. Check registration."
        raise ValueError(message)


def publish(
    source: Path,
    output: Path,
    m: Manifest,
    arrays: dict,
    credit: str,
    inputs: dict,
    report: list[str],
) -> None:
    with TemporaryDirectory(dir=output.parent) as temp:
        root = Path(temp)
        for name in inputs:
            src, dst = source.with_name(name), root / name
            with src.open("rb") as f, dst.open("xb") as g:
                try:
                    ioctl(g, 0x40049409, f.fileno())  # Linux FICLONE
                except OSError:
                    copyfile(src, dst)
        np.savez(root / "survey.npz", allow_pickle=False, **arrays)
        (root / "venue.yaml").write_text(
            yaml.safe_dump(m.model_dump(mode="json"))
        )
        (root / "CREDITS.md").write_text(
            f"# Rights and attribution\n\n{credit}\n"
        )
        (root / "fit.txt").write_text("\n".join(report) + "\n")
        write_manifest(root, credit)
        assets, _ = load_assets(root)
        for name, checksum in inputs.items():
            if assets[f"{m.field_id}/{name}"].sha256 != checksum:
                message = f"Input changed during fit: {name}"
                raise ValueError(message)
        venue = load_venue(assets.__getitem__, m.field_id)
        s = venue.survey
        s.ground(m.field.length, m.field.width, m.field.border)
        triangles = s.paint()
        a, b, c = triangles.vertices[triangles.faces].transpose(1, 0, 2)
        if venue.manifest != m or np.any(np.cross(b - a, c - a)[:, 2] <= 0):
            message = "Invalid round trip or crossed ribbon edges"
            raise ValueError(message)
        root.rename(output)


def volumes(
    d: Draft,
    m: Manifest,
    source: Path,
    inputs: dict,
    data: np.ndarray,
    arrays: dict,
    report: list[str],
) -> dict:
    reference = {}
    pending = []
    names = [k for k, v in m.files().items() if v == "splat"]
    for name in sorted(names, key=lambda k: k != source.name):
        report.append(f"Check volume {name}")
        first = name == source.name
        points = (
            data
            if first
            else cloud(source.with_name(name), 4_000_000, inputs[name])
        )
        points[:, :3] = transform(m.source_to_field.matrix(), points[:, :3])
        other = arrays if first else {}
        issues = []
        measured = measure(d, m, points, other, report, issues, name)
        try:
            Meter(m, read_splat(source.with_name(name), inputs[name]))
        except ValueError as exc:
            pending.append(f"{name} {exc}")
        pending.extend(f"{name} {x}" for x in issues)
        if first:
            reference = measured
        elif not issues and reference.keys() == measured.keys():
            try:
                agreement(d, name, arrays, other, reference, measured, report)
            except ValueError as exc:
                pending.append(str(exc))
    if pending:
        raise ValueError("\n".join(pending))
    return reference


@cache
def _visitor_height() -> float:
    # Fit precedes recipe selection, so allow every standing visitor.
    assets, _ = load_assets(PROJECT / "assets")
    return max(a.bounds[1][2] for a in assets.values() if a.kind == "human")


def fit(source: Path, observations: Path, output: Path, *, credit: str) -> None:
    """Input is a reference PLY. All other volume files live beside it."""

    if output.exists() or output.is_symlink():
        raise FileExistsError(output)
    d = Draft.model_validate(load_yaml(observations))
    manual = d.hand.keys() | d.ribbons.keys() | d.meshes.keys()
    report = [
        f"Absent {sorted(d.omit)}, by hand {sorted(manual)}",
        f"Confirmed {d.confirm}",
    ]
    pose, field = register(d, report)
    m = Manifest(
        field_id=d.field_id,
        field=field,
        source_to_field=pose,
        halfway="center_line",
        grid_spacing=GRID,
        ignore=tuple(d.ignore),
        ignore_crossings=d.ignore_crossings,
        response=d.response,
        appearances=d.appearances,
    )
    if m.files().get(source.name) != "splat" or not credit.strip():
        message = "Name the reference PLY in appearances and give credit"
        raise ValueError(message)
    inputs = {
        name: digest(source.with_name(name))
        for name in m.files()
        if name != "survey.npz"
    }
    arrays = {}
    data = cloud(source, 4_000_000, inputs[source.name])
    try:
        reference = volumes(d, m, source, inputs, data, arrays, report)
        verify(d, m, reference, report)
        arrays.update(doubtful_stretches(d, arrays))
        if not d.lamps:
            arrays["lamps"] = lights(data, m.field)
        top = arrays["heights"].max() + _visitor_height()
        for i, lamp in enumerate(arrays["lamps"], 1):
            if len(lamp) == 8 and lamp[7] and lamp[2] <= top:
                hint = (
                    f"Shadow lamp {i} at {lamp[2]:.3f} m may intersect "
                    f"a visitor reaching {top:.3f} m. Check its shadow flag."
                )
                report.append(hint)
                sys.stderr.write(hint + "\n")
    except ValueError as exc:
        report.append(str(exc))
        raise
    else:
        report.append("Fit checks passed")
    finally:
        page(
            observations,
            d.model_copy(update={"field": field}).model_dump(mode="json"),
            data,
            pose.matrix(),
            arrays,
            report,
            source.name,
        )
    publish(source, output, m, arrays, credit, inputs, report)
