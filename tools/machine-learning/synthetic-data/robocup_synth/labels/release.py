"""Publish paired projections in plan order with portable training targets."""

import json
import os
import shutil
from collections import Counter
from collections.abc import Sequence
from contextlib import ExitStack, closing
from dataclasses import asdict
from pathlib import Path
from tempfile import TemporaryDirectory

import cv2
import numpy as np
import trimesh
import yaml

from ..captures.survey import Survey
from ..inputs import PROJECT, Inputs
from ..records import SPLITS, VIEWS, Part, Scene
from ..scene.observer import camera
from ..storage import digest, ordered
from . import lines, targets, training
from .validate import LINE_TREES, MODES, POSE_TREES, TREES, checksums, validate
from .view import View
from .write import camera_data, encode, png

SHIPPED = PROJECT / "assets"


def _notices(root: Path, inputs: Inputs, scenes: Sequence[Scene]) -> None:
    """Credit the shipped library and selected extensions."""
    used = set()
    allocations = {scene.frame.allocation for scene in scenes}
    for allocation in inputs.allocations:
        if allocation.name in allocations and not isinstance(
            allocation.venue, str
        ):
            used.add(allocation.venue.field_id)
    for scene in scenes:
        used.add(scene.frame.condition.sky)
        used.update(a.asset_id for a in (*scene.props, *scene.people))
        if scene.ball:
            used.add(scene.ball.asset_id)
    private = {
        a.path.parent for a in inputs.assets.values() if a.kind == "capture"
    }
    notice_text = (PROJECT / "CREDITS.md").read_text().split("## Reviewing")[0]
    notice_text = "\n".join(
        line
        for line in notice_text.splitlines()
        if "docs/BALLS.md" not in line and "pose-export/README.md" not in line
    )
    notice_text = notice_text.replace("../../../COPYING", "COPYING").replace(
        "../../models/licenses/booster.txt", "booster.txt"
    )
    extra = set()
    ledger = {}
    for key, asset in sorted(inputs.assets.items()):
        if asset.path.parent in private or (
            asset.source_sha256 is None
            and not asset.path.is_relative_to(SHIPPED)
        ):
            if key not in used:
                continue
            folder = next(
                (
                    p
                    for p in asset.path.parents
                    if (p / "manifest.tsv").is_file()
                ),
                asset.path.parent,
            )
            notice = folder / "CREDITS.md"
            if not notice.is_file() or not (text := notice.read_text().strip()):
                message = (
                    f"Missing CREDITS.md for extra asset {key} in {folder}"
                )
                raise ValueError(message)
            extra.add(text)
            if asset.kind == "capture":
                continue
        ledger[key] = {
            "kind": asset.kind,
            "credit": asset.credit,
            "sha256": asset.source_sha256 or asset.sha256,
        }
    (root / "CREDITS.md").write_text(
        "\n\n".join([notice_text, *sorted(extra)]) + "\n"
    )
    (root / "assets.json").write_text(encode(ledger))
    shutil.copyfile(PROJECT.parents[2] / "COPYING", root / "COPYING")
    shutil.copyfile(
        PROJECT.parents[1] / "models/licenses/booster.txt", root / "booster.txt"
    )
    shutil.copyfile(PROJECT / "docs/DATASET.md", root / "README.md")


def _layout(root: Path, scenes: Sequence[Scene]) -> None:
    for tree in TREES:
        folder = root / tree
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "images").symlink_to(os.path.relpath(root / "images", folder))
        line_task = tree in LINE_TREES
        points = 5 if line_task else 1
        config = {
            **{split: split + ".txt" for split in SPLITS},
            "ignore": "ignore",
            "names": {0: "FieldLine"}
            if line_task
            else dict(enumerate(training.CLASSES)),
            "kpt_shape": [points, 3],
            "flip_idx": list(range(points)),
        }
        if tree in POSE_TREES:
            kind, keys, flip = POSE_TREES[tree]
            config.update(
                names={0: kind},
                kpt_shape=[len(keys), 3],
                kpt_names={0: list(keys)},
                flip_idx=flip,
            )
        if line_task:
            config["polylines"] = "polylines"
        (folder / "data.yaml").write_text(
            yaml.safe_dump(config, sort_keys=False)
        )
        for split in SPLITS:
            names = sorted(
                s.frame.name for s in scenes if s.frame.split == split
            )
            (folder / f"{split}.txt").write_text(
                "".join(f"./images/{split}/{n}.png\n" for n in names)
            )
    (root / "yolo/field_lines_padded/polylines").symlink_to(
        "../field_lines/polylines"
    )
    (root / "targets").mkdir()
    (root / "targets/data.json").write_text(encode(targets.SCHEMA))


def _goal_posts(record: dict) -> list[dict]:
    field = record["field_model"]["dimensions"]
    return [
        {
            "id": p["id"],
            "base": p["position"],
            "diameter": field["post_diameter"],
            "height": field["goal_height"] + field["post_diameter"] / 2,
        }
        for p in record["ideal_field_landmarks"]
        if p["class_name"] == "GoalPost"
    ]


def _measured_posts(survey: Survey) -> list[dict]:
    posts = []
    for name, (kind, base) in survey.anchors.items():
        if kind != "GoalPost":
            continue
        surface = survey.solids[name]
        mesh = trimesh.Trimesh(surface.vertices, surface.faces, process=False)
        # A leaning post's full XY bounds include its horizontal displacement.
        section = trimesh.intersections.mesh_plane(
            mesh, [0, 0, 1], mesh.bounds.mean(axis=0)
        )
        diameter = np.ptp(section[:, :, :2], axis=(0, 1)).mean()
        posts.append(
            {
                "id": name,
                "base": base.tolist(),
                "diameter": float(diameter),
                "height": float(mesh.extents[2]),
            }
        )
    return posts


def _objects(record: dict, posts: list[dict] | None) -> dict:
    scene = record["scene"]
    robots = []
    for r in scene["robots"]:
        jersey = None
        if r["jersey"]:
            color, design, number = r["jersey"].split("/")[:3]
            jersey = {"color": color, "design": design, "number": int(number)}
        robots.append(
            {
                **{
                    k: r[k]
                    for k in (
                        "id",
                        "team",
                        "role",
                        "episode",
                        "pose_id",
                        "joints",
                    )
                },
                "type": r["model"],
                "pose_family": r["family"],
                "jersey": jersey,
                "base": {
                    "xy": r["position"][:2],
                    "position": r["position"],
                    **(
                        {"ground_z": record["ground_z"][r["id"]]}
                        if "ground_z" in record
                        else {}
                    ),
                    "quaternion_wxyz": r["rotation"],
                },
                "link_poses": record["link_poses"][r["id"]],
            }
        )
    ball = scene["ball"]
    if ball:
        ball = {**ball, "blur_px": record["exposure"]["ball_blur"]}
        ball["quaternion_wxyz"] = ball.pop("rotation")
    observer = scene["observer"]
    if observer:
        observer = {**observer, "link_transforms": record["observer_links"]}
    return {
        "robots": robots,
        "observer": observer,
        "people": scene["people"],
        "border_objects": scene["props"],
        "ball": ball,
        "goal_posts": _goal_posts(record) if posts is None else posts,
    }


def _manifest(
    record: dict, scene: Scene, scale: int, posts: list[dict] | None = None
) -> dict:
    f = scene.frame
    table = {"0": ["background", None, None]}
    for i, part in record["parts"].items():
        table[i] = [part["kind"], part["owner"], part["owner_link"]]
    decisions = [
        a
        for a in record["annotations"] + record["rejected"]
        if "supervision" in a
    ]
    return {
        "schema_version": 2,
        "id": f.name,
        "split": f.split,
        "split_unit": "condition",
        "scene_seed": f.seed,
        "family": f.mode,
        "condition_id": f.condition.seed,
        "venue": f.condition.venue,
        "venue_layout": f.condition.layout,
        "field": f.division,
        "conditions": asdict(f.condition),
        "camera_pose": asdict(scene.camera),
        "supersample": scale,
        "objects": _objects(record, posts),
        "image": f"images/{f.split}/{f.name}.png",
        "depth": f"ground_truth/{f.split}/{f.name}.depth.png",
        "segments": f"ground_truth/{f.split}/{f.name}.segments.png",
        "depth_encoding": "uint16 PNG, optical Z in mm, 0 for no surface",
        "segment_classes": targets.SEMANTIC,
        "segment_table": table,
        "field_features": {
            "ideal": record["ideal_field_landmarks"],
            "labelled": [
                a["id"] for a in decisions if a["supervision"] == "positive"
            ],
            "unlabelled": [
                {k: a[k] for k in ("id", "class_name", "reason", "status")}
                for a in decisions
                if "reason" in a
            ],
            "decisions": decisions,
        },
        "boxes": record["annotations"],
        "goals": record["goals"],
        **{
            k: record[k]
            for k in ("camera", "field_model", "exposure", "ball_coverage")
        },
    }


def _path(root: Path, relative: str) -> Path:
    path = root / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    return path


def _evidence(
    folder: Path, root: Path, frame: dict, hashes: dict, *, hardlink: bool
) -> dict:
    result = {}
    for key, file in (
        ("image", "rgb.png"),
        ("segments", "segments.png"),
        ("depth", "depth.png"),
    ):
        path = _path(root, frame[key])
        source = folder / file
        if hardlink:
            if source.stat().st_mode & 0o222:
                message = f"Can only link read-only captures: {source}"
                raise ValueError(message)
            path.hardlink_to(source)
        else:
            shutil.copyfile(source, path)
        if digest(path) != hashes[f"{folder.name}/{file}"]:
            message = f"Changed capture: {source}"
            raise ValueError(message)
        mode = cv2.IMREAD_COLOR_RGB if key == "image" else cv2.IMREAD_UNCHANGED
        pixels = cv2.imread(str(path), mode)
        if pixels is None:
            raise OSError(path)
        result[key] = pixels
    return result


def _targets(
    root: Path, scene: Scene, view: View, frame: dict, record: dict
) -> None:
    stem = f"{frame['split']}/{frame['id']}"
    semantic, instance, info, torso = targets.masks(
        view.ids, frame["segment_table"]
    )
    paths = {k: f"targets/{k}/{stem}.png" for k in ("semantic", "instance")}
    png(_path(root, paths["semantic"]), semantic)
    png(_path(root, paths["instance"]), instance)
    data = {
        **{k: frame[k] for k in ("id", "split", "image")},
        **paths,
        "team_kits": targets.kits(scene),
        "instances": info,
        "objects": targets.objects(view, scene, record, info, torso),
    }
    paths["objects"] = f"targets/objects/{stem}.json"
    _path(root, paths["objects"]).write_text(encode(data))
    frame["targets"] = paths
    labels, ignore = training.rows(view, scene, record, record["actor_ignores"])
    # Use PNG luma, including the decoder's integer rounding.
    luma = cv2.imread(str(root / frame["image"]), cv2.IMREAD_GRAYSCALE)
    if luma is None:
        raise OSError(frame["image"])
    strokes = lines.target(frame, view, semantic, luma)
    _path(root, f"yolo/field_lines/polylines/{stem}.json").write_text(
        encode(strokes)
    )
    native, padded, regions = lines.rows(strokes)
    for tree, (positive, negative) in zip(
        ("yolo", *LINE_TREES),
        ((labels, ignore), (native, regions), (padded, regions)),
        strict=True,
    ):
        for folder, rows in (("labels", positive), ("ignore", negative)):
            _path(root, f"{tree}/{folder}/{stem}.txt").write_text(
                "".join(row + "\n" for row in rows)
            )


def _export(
    folder: Path,
    root: Path,
    scene: Scene,
    size: tuple[int, int, int],
    hashes: dict,
    posts: list[dict] | None,
    *,
    hardlink: bool,
) -> dict:
    record = json.loads((folder / "record.json").read_bytes())
    w, h, scale = size
    projection = camera(scene.camera, w, h)
    if record["scene"] != json.loads(encode(asdict(scene))) or record[
        "camera"
    ] != camera_data(projection):
        message = f"Frame or projection differs from plan: {folder}"
        raise ValueError(message)
    frame = _manifest(record, scene, scale, posts)
    frame["image_sha256"] = hashes[f"{folder.name}/rgb.png"]
    images = _evidence(folder, root, frame, hashes, hardlink=hardlink)
    view = View(
        projection,
        images["image"],
        images["depth"] * 0.001,
        images["segments"],
        {int(i): Part(**p) for i, p in record["parts"].items()},
    )
    tasks = training.task_rows(view, record, record["actor_ignores"])
    stem = f"{frame['split']}/{frame['id']}"
    for tree in POSE_TREES:
        for group, rows in tasks[Path(tree).name].items():
            path = _path(root, f"{tree}/{group}/{stem}.txt")
            path.write_text("".join(row + "\n" for row in rows))
    _targets(root, scene, view, frame, record)
    model = frame["field_model"]
    model["lines"] = [lines.public_geometry(line) for line in model["lines"]]
    return frame


def _export_pair(
    job: tuple[Path, Path, Scene, bool, list[dict] | None],
) -> tuple[str, list]:
    source, stage, scene, hardlink, posts = job
    folder = source / "frames" / scene.frame.name
    checkpoint = json.loads((folder / "checksums.json").read_bytes())
    pair = []
    for mode, size in zip(MODES, VIEWS, strict=True):
        row = _export(
            folder / mode,
            stage / mode,
            scene,
            size,
            checkpoint["files"],
            posts,
            hardlink=hardlink,
        )
        pair.append((mode, encode(row), row["ball_coverage"]))
    return checkpoint["inputs"], pair


def _build(
    source: Path,
    stage: Path,
    inputs: Inputs,
    scenes: Sequence[Scene],
    *,
    hardlink: bool,
    workers: int,
) -> None:
    totals = Counter(
        f"{s.frame.condition.venue}/{s.frame.split}" for s in scenes
    )
    achieved = {mode: Counter() for mode in MODES}
    fingerprint = None
    with ExitStack() as stack:
        manifests = {}
        for mode in MODES:
            root = stage / mode
            root.mkdir()
            _notices(root, inputs, scenes)
            _layout(root, scenes)
            manifests[mode] = stack.enter_context(
                (root / "manifest.jsonl").open("w")
            )
        posts = {
            name: _measured_posts(venue.survey)
            for name, (_, venue) in inputs.captures.items()
        }
        jobs = (
            (source, stage, scene, hardlink, posts.get(scene.frame.allocation))
            for scene in scenes
        )
        rows = stack.enter_context(
            closing(ordered(_export_pair, jobs, workers))
        )
        for stamp, pair in rows:
            fingerprint = stamp
            for mode, text, measured in pair:
                achieved[mode].update(measured["cases"])
                if measured["labelled"]:
                    achieved[mode]["labelled"] += 1
                if "miss" in measured:
                    achieved[mode]["missed"] += 1
                manifests[mode].write(text)
    for mode in MODES:
        root = stage / mode
        meta = {
            "schema_version": 2,
            "frames": len(scenes),
            "frames_by_venue_and_split": totals,
            "classes": training.CLASSES,
            "training_targets": targets.SCHEMA["version"],
            "inputs_sha256": inputs.digest,
            "fingerprint": fingerprint,
            "ball_coverage": achieved,
        }
        (root / "release.json").write_text(encode(meta))
        with (root / "SHA256SUMS").open("w") as stream:
            stream.writelines(checksums(root))


def release(
    source: Path,
    destination: Path,
    inputs: Inputs,
    *,
    hardlink: bool = False,
    workers: int = 1,
) -> None:
    """Publish both sizes together. The coordinator holds the run lock."""
    from ..population import verify

    if destination.exists() or destination.is_symlink():
        raise FileExistsError(destination)
    scenes = verify(source, inputs, workers=workers)
    destination.parent.mkdir(parents=True, exist_ok=True)
    with (
        TemporaryDirectory(dir=destination.parent, prefix=".release-") as tmp,
        ExitStack() as rollback,
    ):
        stage = Path(tmp)
        _build(
            source, stage, inputs, scenes, hardlink=hardlink, workers=workers
        )
        validate(stage, workers=workers)
        for folder, _, files in os.walk(stage, topdown=False):
            for name in files:
                path = Path(folder) / name
                if path.stat().st_mode & 0o222:
                    path.chmod(0o444)
            # Otherwise TemporaryDirectory may chmod shared PNGs on cleanup.
            rollback.callback(Path(folder).chmod, 0o700)
            Path(folder).chmod(0o555)
        if destination.exists() or destination.is_symlink():
            raise FileExistsError(destination)
        stage.rename(destination)
        rollback.pop_all()
