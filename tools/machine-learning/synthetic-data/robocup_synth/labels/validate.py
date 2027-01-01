"""Audit a relocated release using only its public training files."""

import json
import os
import re
from collections import Counter, defaultdict
from collections.abc import Iterator
from contextlib import ExitStack
from pathlib import Path

import cv2
import numpy as np
import yaml

from ..poses import motion_key
from ..records import (
    GOAL_FLIP,
    GOAL_KEYPOINTS,
    ROBOT_FLIP,
    ROBOT_KEYPOINTS,
    SPLITS,
    VIEWS,
    CameraPose,
)
from ..scene.observer import camera
from ..storage import content_key, digest, ordered
from .field import INCOMPLETE
from .robots import ground_point
from .targets import SCHEMA, SEMANTIC, STUFF
from .training import CLASSES
from .write import camera_data

MODES = tuple(f"{w}x{h}" for w, h, _ in VIEWS)
LINE_TREES = ("yolo/field_lines", "yolo/field_lines_padded")
POSE_TREES = {
    "yolo/robot_pose": ("Robot", ROBOT_KEYPOINTS, ROBOT_FLIP),
    "yolo/goal_pose": ("Goal", GOAL_KEYPOINTS, GOAL_FLIP),
}
TREES = ("yolo", *LINE_TREES, *POSE_TREES)


def _require(ok: object, reason: str, where: object) -> None:
    if not ok:
        message = f"{reason}: {where}"
        raise ValueError(message)


def checksums(root: Path) -> Iterator[str]:
    """Hash regular files once. Check relative aliases separately."""
    links = {
        f"{tree}/images": os.path.relpath("images", tree) for tree in TREES
    }
    links["yolo/field_lines_padded/polylines"] = "../field_lines/polylines"
    for folder, dirs, files in os.walk(root):
        dirs.sort()
        for name in (*dirs, *sorted(files)):
            path = Path(folder) / name
            relative = str(path.relative_to(root))
            if path.is_symlink():
                _require(
                    links.pop(relative, None) == os.readlink(path)
                    and path.is_dir(),
                    "Unexpected link",
                    path,
                )
            elif name not in dirs and relative != "SHA256SUMS":
                _require(path.is_file(), "Unexpected entry", path)
                yield f"{digest(path)}  {relative}\n"
    _require(not links, "Missing links", links)


def _read(path: Path) -> dict:
    return json.loads(path.read_bytes())


def _inventory(root: Path, images: dict) -> dict:
    sums = root / "SHA256SUMS"
    _require(not sums.is_symlink(), "Linked checksums", root)
    with sums.open() as stream:
        for expected in checksums(root):
            checksum, relative = expected.rstrip("\n").split("  ", 1)
            _require(
                stream.readline() == expected, "Checksum mismatch", relative
            )
            if relative.startswith("images/"):
                images[root / relative] = checksum
        _require(not stream.readline(), "Missing files", root)
    notices = (
        "README.md",
        "CREDITS.md",
        "COPYING",
        "booster.txt",
        "assets.json",
    )
    for name in notices:
        _require((root / name).stat().st_size, "Empty notice", name)
    meta = _read(root / "release.json")
    _require(
        meta["schema_version"] == 2
        and meta["training_targets"] == SCHEMA["version"]
        and meta["frames"] > 0
        and tuple(meta["classes"]) == CLASSES,
        "Invalid release",
        root,
    )
    _require(
        _read(root / "targets/data.json") == json.loads(json.dumps(SCHEMA)),
        "Class schema",
        root,
    )
    return meta


def _splits(root: Path, splits: dict) -> None:
    for tree in TREES:
        folder = root / tree
        config = yaml.safe_load((folder / "data.yaml").read_text())
        names = CLASSES
        points = 1
        if tree in LINE_TREES:
            names, points = ("FieldLine",), 5
            _require(config["polylines"] == "polylines", "Line path", folder)
        elif tree in POSE_TREES:
            kind, keys, flip = POSE_TREES[tree]
            names, points = (kind,), len(keys)
            _require(
                config["kpt_names"] == {0: list(keys)}
                and config["flip_idx"] == flip,
                f"{kind} point order",
                folder,
            )
        _require(
            config["names"] == dict(enumerate(names))
            and config["kpt_shape"] == [points, 3]
            and config["ignore"] == "ignore",
            "YOLO schema",
            folder,
        )
        for split in SPLITS:
            path = folder / f"{split}.txt"
            expected = [
                f"./images/{split}/{name}.png" for name in sorted(splits[split])
            ]
            _require(
                config[split] == path.name
                and path.read_text().splitlines() == expected,
                "Wrong split",
                path,
            )


def _rows(path: Path, *, points: int = 1) -> Iterator:
    for line in path.read_text().splitlines():
        label, *values = line.split()
        row = np.array(values, float)
        _require(
            (points == 1 or int(label) == 0) and len(row) == 4 + 3 * points,
            "Class or row width",
            path,
        )
        xy = row[4:].reshape(-1, 3)[:, :2]
        _require(
            ((xy >= 0) & (xy <= 1)).all()
            and (row[2:4] > 0).all()
            and (np.abs(row[:2] - 0.5) + row[2:4] / 2 <= 0.500000001).all(),
            "Normalized box or point",
            path,
        )
        yield int(label), row


def _project(frame: dict, xyz: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Independent forward projection in image-edge pixels."""
    c = frame["camera"]
    pose = np.asarray(c["field_from_camera"])
    optical = (xyz - pose[:3, 3]) @ pose[:3, :3]
    projected = optical @ np.asarray(c["K"]).T
    with np.errstate(divide="ignore", invalid="ignore"):
        return projected[..., :2] / projected[..., 2:] + 0.5, optical[..., 2]


def _alternatives(decisions: list, actual: dict, by_id: dict) -> None:
    pending = {k for k, a in actual.items() if a.get("reason") == INCOMPLETE}
    for other in decisions:
        if "alternative_of" not in other:
            continue
        name = other["alternative_of"]
        obj = by_id[other["id"]]
        _require(
            name in pending
            and other["reason"] == obj["reason"] == INCOMPLETE
            and other["class_name"]
            == obj["class"]
            != actual[name]["class_name"]
            and other["supervision"] == obj["supervision"] == "ignore"
            and by_id[name]["supervision"] == "ignore"
            and obj["bbox"] == by_id[name]["bbox"],
            "Invalid alternative marking",
            name,
        )
        pending.remove(name)
    _require(not pending, "Missing alternative marking", sorted(pending))


def _decisions(frame: dict, objects: list) -> None:
    features = frame["field_features"]
    ideal = {p["id"]: p for p in features["ideal"]}
    decisions = [
        a
        for a in features["decisions"]
        if a.get("status") != "neighbour" and "alternative_of" not in a
    ]
    actual = {a["id"]: a for a in decisions}
    _require(
        ideal.keys() == actual.keys()
        and ideal
        and len(ideal) == len(features["ideal"]) == len(decisions),
        "Missing field decision",
        frame["id"],
    )
    by_id = {obj["id"]: obj for obj in objects}
    _require(len(by_id) == len(objects), "Duplicate object", frame["id"])
    _alternatives(features["decisions"], actual, by_id)
    actors = frame["objects"]
    anchors = {name: p["position"] for name, p in ideal.items()}
    for robot in actors["robots"]:
        name = robot["id"]
        _require(by_id[name]["anchor"] == "robot_ground", "Robot anchor", name)
        height = robot["base"].get("ground_z", 0.0)
        anchors[name] = ground_point(robot["type"], robot["link_poses"], height)
    if actors["ball"]:
        anchors["ball"] = actors["ball"]["position"]
    pose = np.array(frame["camera"]["field_from_camera"])
    for name, xyz in anchors.items():
        obj = by_id[name]
        delta = xyz - pose[:3, 3]
        metrics = [
            *(delta @ pose[:3, :3]),
            np.linalg.norm(delta),
            np.linalg.norm(delta[:2]),
        ]
        reported = [*obj["camera_xyz_m"], obj["range_m"], obj["ground_range_m"]]
        _require(
            obj["field_xyz_m"] == xyz
            and np.max(np.abs(np.subtract(metrics, reported))) < 1e-8,
            "Metric anchor",
            name,
        )
    for name, p in ideal.items():
        a = actual[name]
        obj = by_id[name]
        _require(
            a["class_name"] == p["class_name"] == obj["class"]
            and a["supervision"] == obj["supervision"]
            and (a["supervision"] != "positive" or a["bbox"] == obj["bbox"]),
            "Landmark decision",
            name,
        )
        if a.get("keypoints") and a["keypoints"][0][2]:
            uv, z = _project(frame, np.asarray(p["position"]))
            _require(
                z > 0 and np.linalg.norm(uv - a["keypoints"][0][:2]) < 1e-5,
                "Landmark projection",
                name,
            )


def _poses(
    root: Path, frame: dict, objects: list, stem: str, size: np.ndarray
) -> None:
    kind, keys, _ = POSE_TREES["yolo/" + root.name]
    count = len(keys)
    if kind == "Goal":
        entries = frame["goals"]
        poses = (a for a in entries if a["supervision"] == "positive")
    else:
        entries = [o for o in objects if o["class"] == kind]
        poses = (a for a in frame["boxes"] if a["class_name"] == kind)
    path = root / f"ignore/{stem}.txt"
    ignored = (o for o in entries if o["supervision"] == "ignore")
    for (_, row), obj in zip(_rows(path, points=0), ignored, strict=True):
        _box(row, size, np.reshape(obj["bbox"], (2, 2)), path)

    path = root / f"labels/{stem}.txt"
    camera = frame["camera"]
    for (_, row), pose in zip(_rows(path, points=count), poses, strict=True):
        box = np.reshape(pose["bbox"], (2, 2))
        _box(row, size, box, path)
        points = np.asarray(pose["keypoints"])
        world = np.asarray(pose["world_keypoints"])
        _require(
            points.shape == world.shape == (count, 3)
            and (
                kind == "Goal"
                or np.shape(pose["surface_proxies"]) == world.shape
            ),
            f"{kind} point count",
            path,
        )
        uv, z = _project(frame, world)
        inside = (z >= camera["near"]) & (z <= camera["far"])
        inside &= ((uv >= 0) & (uv < size)).all(axis=1)
        if kind == "Goal":
            end = int(pose["id"].removeprefix("goal_"))
            bases = {p["id"]: p["base"] for p in frame["objects"]["goal_posts"]}
            _require(
                inside.sum() >= 2
                and end in (-1, 1)
                and all(
                    np.array_equal(world[i], bases[f"post_{end}_{side}"])
                    and world[j, 1] * side > 0
                    and world[j, 2] > world[i, 2]
                    for i, j, side in ((0, 1, end), (3, 2, -end))
                ),
                "Goal point order",
                path,
            )
        xy = points[inside, :2]
        _require(
            np.isin(points[inside, 2], [1, 2]).all()
            and not points[~inside].any()
            and np.allclose(xy, uv[inside], atol=1e-5, rtol=0)
            and ((xy >= box[0]) & (xy <= box[1])).all()
            and np.allclose(
                row[4:].reshape(-1, 3) * [*size, 1], points, atol=1e-5, rtol=0
            ),
            f"{kind} projection or visibility",
            path,
        )


def _detections(root: Path, frame: dict, stem: str, size: np.ndarray) -> list:
    paths = frame["targets"]
    _require(
        paths
        == {
            "objects": f"targets/objects/{stem}.json",
            "instance": f"targets/instance/{stem}.png",
            "semantic": f"targets/semantic/{stem}.png",
        },
        "Target paths",
        stem,
    )
    data = _read(root / paths["objects"])
    _require(
        all(frame[k] == data[k] for k in ("id", "split", "image"))
        and all(paths[k] == data[k] for k in ("semantic", "instance")),
        "Target identity",
        stem,
    )
    objects = data["objects"]
    _decisions(frame, objects)
    for tree in POSE_TREES:
        _poses(root / tree, frame, objects, stem, size)
    ids = {e["id"]: e["instance_id"] for e in data["instances"]}
    for obj in objects:
        _require(
            obj["instance_id"] == ids.get(obj["id"], 0)
            and CLASSES.index(obj["class"]) == obj["class_id"]
            and obj["supervision"] in ("positive", "ignore", "none"),
            "Object identity or class",
            stem,
        )
    for folder, category in (("labels", "positive"), ("ignore", "ignore")):
        path = root / f"yolo/{folder}/{stem}.txt"
        expected = [obj for obj in objects if obj["supervision"] == category]
        if category == "ignore":
            # The sidecar puts field features before actor residuals.
            expected.sort(key=lambda obj: "ignore_source" in obj)
        else:
            for box, obj in zip(frame["boxes"], expected, strict=True):
                key = "visible_bbox" if obj["class"] == "Robot" else "bbox"
                _require(
                    box["id"] == obj["id"]
                    and box["class_name"] == obj["class"]
                    and box[key] == obj["bbox"]
                    and (
                        obj["class"] != "Ball"
                        or box["visible_bbox"] == obj["bbox"]
                    ),
                    "Manifest box",
                    stem,
                )
        rows = _rows(path)
        for (index, row), obj in zip(rows, expected, strict=True):
            _require(index == obj["class_id"], "Class mismatch", path)
            _box(row, size, np.reshape(obj["bbox"], (2, 2)), path)
            _point(frame, obj, row, size, path)
    return data["instances"]


def _box(
    row: np.ndarray, size: np.ndarray, bounds: np.ndarray, path: Path
) -> None:
    center, half = row[:2] * size, row[2:4] * size / 2
    edges = np.array([center - half, center + half])
    _require(np.max(np.abs(edges - bounds)) < 1e-5, "Box mismatch", path)


def _point(
    frame: dict, obj: dict, row: np.ndarray, size: np.ndarray, path: Path
) -> None:
    """Check masking too. A missing visible point is also a projection error."""
    if obj["supervision"] == "ignore":
        if "ignore_source" in obj:
            expected = [*row[:2], 1]
        else:
            decisions = frame["field_features"]["decisions"]
            decision = next(a for a in decisions if a["id"] == obj["id"])
            x, y, v = decision["keypoints"][0]
            _require(v == 1 or (x, y, v) == (0, 0, 0), "Visibility", path)
            expected = [x / size[0], y / size[1], v]
    else:
        uv, z = _project(frame, np.asarray(obj["field_xyz_m"]))
        if obj["class"] in {"Robot", "Ball"}:
            visible = (
                z > frame["camera"]["near"] and ((uv >= 0) & (uv <= size)).all()
            )
        else:
            visible = obj["visibility"] == "visible"
        expected = [*(uv / size), 2] if visible else [0, 0, 0]
    _require(
        row[6] == expected[2] and np.max(np.abs(row[4:] - expected)) < 1e-8,
        "Target projection",
        path,
    )


def _image(path: Path, shape: tuple, dtype: type) -> np.ndarray:
    image = cv2.imread(str(path), cv2.IMREAD_UNCHANGED)
    if image is None or image.shape != shape or image.dtype != dtype:
        raise ValueError(path)
    return image


def _masks(root: Path, frame: dict, entries: list, shape: tuple) -> np.ndarray:
    segments = _image(root / frame["segments"], shape, np.uint16)
    sem = _image(root / frame["targets"]["semantic"], shape, np.uint8)
    instances = _image(root / frame["targets"]["instance"], shape, np.uint16)
    owners = {(e["class"], e["id"]): e["instance_id"] for e in entries}
    counts = np.bincount(segments.ravel())
    lookup = np.zeros((2, len(counts)), np.uint16)
    pixels = Counter()
    for i in np.flatnonzero(counts):
        kind, owner, _ = frame["segment_table"][str(i)]
        instance = 0 if kind in STUFF else owners.get((kind, owner))
        _require(instance is not None, "Missing owner", owner)
        lookup[:, i] = SEMANTIC.index(kind), instance
        if instance:
            pixels[instance] += counts[i]
    _require(
        list(owners.values()) == list(range(1, len(entries) + 1))
        and pixels == {e["instance_id"]: e["pixels"] for e in entries}
        and np.array_equal(sem, lookup[0, segments])
        and np.array_equal(instances, lookup[1, segments]),
        "Segment ownership",
        frame["id"],
    )
    return sem


def _depth(root: Path, frame: dict, polylines: list, sem: np.ndarray) -> None:
    """Check resolvable paint and visible ball surfaces against measured Z."""
    depth = _image(root / frame["depth"], sem.shape, np.uint16) * 0.001
    points = [
        p for line in polylines for p in line["points"] if p["resolvable"]
    ]
    if points:
        uv, z = _project(frame, np.array([p["field_xyz_m"] for p in points]))
        delta = (uv - 0.5) - np.array([p["uv"] for p in points])
        _require(
            np.max(np.abs(delta)) < 0.001, "Stroke projection", frame["id"]
        )
        x, y = np.rint(uv - 0.5).astype(int).T
        close = np.abs(depth[y, x] - z) < np.maximum(0.03, z * 0.02)
        # Allow silhouette quantization and grazing intersections.
        good = close & (sem[y, x] == SEMANTIC.index("line_paint"))
        _require(
            good.sum() >= 0.8 * len(points) - 4,
            "Stroke depth or paint",
            frame["id"],
        )
    ball = frame["objects"]["ball"]
    y, x = np.nonzero(sem == SEMANTIC.index("ball"))
    _require(ball or not len(x), "Unexpected ball pixels", frame["id"])
    if ball and len(x):
        c = frame["camera"]
        rays = (
            np.column_stack((x, y, np.ones(len(x)))) @ np.linalg.inv(c["K"]).T
        )
        pose = np.array(c["field_from_camera"])
        center = (ball["position"] - pose[:3, 3]) @ pose[:3, :3]
        radii = np.linalg.norm(rays * depth[y, x, None] - center, axis=1)
        _require(
            np.median(np.abs(radii - ball["radius"])) < 0.01,
            "Ball depth",
            frame["id"],
        )


def _stroke(
    row: np.ndarray, line: dict, size: np.ndarray, path: Path, *, padded: bool
) -> None:
    uv = np.array([p["uv"] for p in line["points"]])
    distances = np.linalg.norm(np.diff(uv, axis=0), axis=1)
    arc = np.r_[0, distances.cumsum()]
    quarters = arc[-1] * np.arange(5) / 4
    expected = np.column_stack(
        [np.interp(quarters, arc, axis) for axis in uv.T]
    )
    points = row[4:].reshape(5, 3)
    _require(
        (points[:, 2] == 2).all()
        and np.max(np.abs(points[:, :2] * size - 0.5 - expected)) < 1e-5,
        "Stroke points",
        path,
    )
    radius = np.maximum(1, [p["width_px"] for p in line["points"]])[:, None] / 2
    low = np.maximum(0, (uv - radius).min(axis=0) + 0.5)
    high = np.minimum(size, (uv + radius).max(axis=0) + 0.5)
    scale = size[0] / 544
    if padded and line["supported_length_px"] >= max(
        12 * scale, line["length_px"] / 2
    ):
        half = np.maximum((high - low) / 2, 2 * scale)
        center = np.clip((low + high) / 2, half, size - half)
        low, high = center - half, center + half
    _box(row, size, np.array([low, high]), path)


def _view(
    root: Path, frame: dict, size: tuple[int, int, int], *, sample: bool
) -> None:
    w, h, scale = size
    stem = f"{frame['split']}/{frame['id']}"
    projection = camera(CameraPose(**frame["camera_pose"]), w, h)
    _require(
        frame["schema_version"] == 2
        and frame["camera"] == camera_data(projection)
        and frame["supersample"] == scale,
        "Calibration",
        stem,
    )
    _require(
        tuple(frame["segment_classes"]) == SEMANTIC, "Segment classes", stem
    )
    for k, path in (
        ("image", f"images/{stem}.png"),
        ("depth", f"ground_truth/{stem}.depth.png"),
        ("segments", f"ground_truth/{stem}.segments.png"),
    ):
        _require(
            frame[k] == path and (root / path).is_file(), "Image path", stem
        )
    extent = np.array([w, h])
    entries = _detections(root, frame, stem, extent)
    sem = _masks(root, frame, entries, (h, w))
    target = _read(root / f"yolo/field_lines/polylines/{stem}.json")
    _require(
        target["schema_version"] == "field_lines.v1"
        and all(target[k] == frame[k] for k in ("id", "split", "image"))
        and target["camera"] == frame["camera"]
        and target["image_size"] == [w, h],
        "Line target",
        stem,
    )
    for tree in LINE_TREES:
        path = root / tree / f"labels/{stem}.txt"
        rows = _rows(path, points=5)
        for (_, row), line in zip(rows, target["polylines"], strict=True):
            _stroke(row, line, extent, path, padded=tree == LINE_TREES[1])
        path = root / tree / f"ignore/{stem}.txt"
        rows = _rows(path, points=5)
        for (_, row), region in zip(
            rows, target["ignore_regions"], strict=True
        ):
            polygon = np.clip(region["polygon"], 0, extent)
            _require(not row[4:].any(), "Unmasked ignore", path)
            bounds = np.array([polygon.min(axis=0), polygon.max(axis=0)])
            _box(row, extent, bounds, path)
    if sample:
        _image(root / frame["image"], (h, w, 3), np.uint8)
        _depth(root, frame, target["polylines"], sem)


def _shared(frame: dict) -> tuple:
    """Compare paired views before stripping identifiers for split checks."""
    identity = ("id", "split", "family", "scene_seed", "condition_id", "venue")
    physical = ("camera_pose", "field_model", "field", "conditions")
    objects = frame["objects"].copy()
    if ball := objects["ball"]:
        objects["ball"] = {k: v for k, v in ball.items() if k != "blur_px"}
    coverage = frame["ball_coverage"]
    shoe = coverage.get("shoe_pair", {})
    return (
        [frame[k] for k in identity + physical],
        frame["field_features"]["ideal"]
        if frame["venue"] == "capture"
        else None,
        objects,
        coverage["planned"],
        coverage.get("foot_view"),
        {
            k: v
            for k, v in shoe.items()
            if k not in {"shoe_pixels", "distance_px"}
        },
    )


def _geometry(frame: dict) -> str:
    """A renamed draw retains its viewpoint and physical arrangement."""
    objects = frame["objects"]
    ball = objects["ball"]
    return content_key(
        frame["camera"]["field_from_camera"],
        frame["field_model"]["dimensions"],
        ball and ball["position"],
        sorted(content_key(r["link_poses"]) for r in objects["robots"]),
        sorted(p["position"] for p in objects["people"]),
        sorted(p["position"] for p in objects["border_objects"]),
    )


def _isolation(frame: dict, episodes: dict, pairs: dict) -> None:
    split = frame["split"]
    objects = frame["objects"]
    seed = frame["conditions"]["seed"]
    _require(seed == frame["condition_id"], "Condition identity", seed)
    keys = [
        ("condition", seed),
        ("scene", frame["scene_seed"]),
        ("geometry", _geometry(frame)),
    ]
    for robot in objects["robots"]:
        if robot["episode"] is not None:
            keys.append(("episode", robot["episode"]))
            keys.append(("motion", motion_key(np.asarray(robot["joints"]))))
        else:
            keys.append((robot["type"], robot["pose_family"], robot["pose_id"]))
    if observer := objects["observer"]:
        keys.append(("observer_block", observer["episode"]))
        joints = np.asarray(observer["joints"])
        keys.append(("observer_body", motion_key(joints[2:])))
        keys.append(("motion", motion_key(joints)))
        keys.append(("observer", observer["pose_id"].removesuffix("-mirror")))
    for key in keys:
        _require(episodes.setdefault(key, split) == split, "Split leakage", key)
    if shoe := frame["ball_coverage"].get("shoe_pair"):
        source = shoe["source_id"]
        present = objects["ball"] is not None
        _require(
            present == shoe["ball_present"]
            and (not present or frame["scene_seed"] == shoe["source_seed"])
            and any(p["id"] == shoe["person_id"] for p in objects["people"]),
            "Shoe evidence",
            source,
        )
        identity = content_key(
            split,
            frame["conditions"],
            frame["camera_pose"],
            {k: v for k, v in objects.items() if k != "ball"},
            shoe["source_seed"],
            shoe["person_id"],
            shoe["footwear"],
            shoe["foot_m"],
        )
        pairs[source].append((frame["id"], present, identity))


def _siblings(pairs: dict) -> None:
    for source, members in pairs.items():
        _require(
            len(members) == 2
            and any(n == source and ball for n, ball, _ in members)
            and sum(ball for _, ball, _ in members) == 1
            and members[0][2] == members[1][2],
            "Shoe siblings",
            source,
        )


def _coverage(frame: dict, counts: Counter) -> None:
    data = frame["ball_coverage"]
    labelled = any(a["class_name"] == "Ball" for a in frame["boxes"])
    matched = data["planned"] in data["cases"]
    missed = bool(data["planned"]) and not matched
    _require(
        labelled == data["labelled"]
        and (labelled or not data["cases"])
        and missed == ("miss" in data),
        "Ball coverage",
        frame["id"],
    )
    counts.update(data["cases"])
    counts["labelled"] += int(labelled)
    counts["missed"] += int(missed)


def _check_pair(job: tuple[list[Path], tuple, bool]) -> tuple[dict, dict]:
    roots, lines, sample = job
    first, second = map(json.loads, lines)
    name = first["id"]
    _require(
        re.fullmatch(r"[a-zA-Z0-9_-]+", name) and first["split"] in SPLITS,
        "Invalid frame",
        name,
    )
    _require(_shared(first) == _shared(second), "Different scenes", name)
    for root, frame, size in zip(roots, (first, second), VIEWS, strict=True):
        _view(root, frame, size, sample=sample)
    return first, second


def validate(destination: Path, *, workers: int = 1) -> None:
    """Stream paired frames, retaining identities, digests and counts."""
    _require(
        {p.name for p in destination.iterdir()} == set(MODES),
        "Expected both views",
        destination,
    )
    roots = [destination / m for m in MODES]
    _require(
        not any(p.is_symlink() for p in roots), "Linked release", destination
    )
    images = {}
    meta, other = (_inventory(root, images) for root in roots)
    _require(meta == other, "Different release metadata", destination)
    sample = set(
        np.linspace(0, meta["frames"] - 1, min(meta["frames"], 60), dtype=int)
    )
    names, episodes, pairs = set(), {}, defaultdict(list)
    counts = {mode: Counter() for mode in MODES}
    totals, splits = Counter(), defaultdict(list)
    with ExitStack() as stack:
        streams = [
            stack.enter_context((root / "manifest.jsonl").open())
            for root in roots
        ]
        jobs = (
            (roots, pair, i in sample)
            for i, pair in enumerate(zip(*streams, strict=True))
        )
        for first, second in ordered(_check_pair, jobs, workers):
            name, split = first["id"], first["split"]
            _require(name not in names, "Duplicate frame", name)
            if first["venue"] == "capture":
                _require(split == "train", "Held-out captured field", name)
            names.add(name)
            totals[f"{first['venue']}/{split}"] += 1
            splits[split].append(name)
            _isolation(first, episodes, pairs)
            for root, frame in zip(roots, (first, second), strict=True):
                _require(
                    images[root / frame["image"]] == frame["image_sha256"],
                    "Capture digest",
                    name,
                )
                _coverage(frame, counts[root.name])
    _require(
        len(names) == meta["frames"]
        and totals == meta["frames_by_venue_and_split"],
        "Frame counts",
        destination,
    )
    _siblings(pairs)
    for root in roots:
        _require(
            counts[root.name] == Counter(meta["ball_coverage"][root.name]),
            "Coverage counts",
            root,
        )
        _splits(root, splits)
