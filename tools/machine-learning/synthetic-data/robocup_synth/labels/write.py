"""Join one sharp raster to the physical scene before quantizing depth."""

import json
from copy import copy
from dataclasses import asdict
from functools import lru_cache
from pathlib import Path
from typing import cast

import cv2
import numpy as np
import trimesh
from scipy.spatial.transform import Rotation

from ..assets import Lookup
from ..camera import Camera
from ..captures import marks
from ..captures.survey import Survey
from ..fields import PAINT_HEIGHT
from ..inputs import cached_venue
from ..plan import RejectedView
from ..prepared import PreparedScene
from ..records import VIEWS
from ..scene import field, rig
from . import coverage, goals, training
from .geometry import Pitch
from .robots import RobotModel, ground_point
from .view import View


def _scalar(value: object) -> object:
    if isinstance(value, np.generic):
        return value.item()
    if isinstance(value, np.ndarray):
        return value.tolist()
    raise TypeError(type(value))


def encode(data: object) -> str:
    return (
        json.dumps(
            data, default=_scalar, allow_nan=False, separators=(",", ":")
        )
        + "\n"
    )


def png(path: Path, image: np.ndarray) -> None:
    if not cv2.imwrite(str(path), image):
        raise OSError(path)
    # A release can link this inode without changing the source permissions.
    path.chmod(0o444)


def _dark_actor(view: View) -> str | None:
    """Compare each dark material to local turf, independent of the sky."""
    for name, ids in view.instances.items():
        kind = view.parts[ids[0]].kind
        if kind not in {"robot", "ball"}:
            continue
        ball = kind == "ball"
        # Dark feet or joints alone cannot establish a material failure.
        evidence = (
            ids
            if ball
            else [
                i
                for i in ids
                if view.parts[i].owner_link in {"Trunk", "trunk", "jersey"}
            ]
        )
        if view.counts[evidence].sum() < (30 if ball else 300):
            continue
        mask = np.isin(view.ids, ids)
        values = view.rgb[mask].max(axis=1)
        if (values <= 10).mean() < (0.65 if ball else 0.88):
            continue
        x, y, w, h = cv2.boundingRect(mask.view(np.uint8))
        roi = np.s_[max(0, y - h) : y + 2 * h, max(0, x - w) : x + 2 * w]
        turf = view.rgb[roi][view.mask("ground")[roi]]
        light = np.median(turf.max(axis=1)) if turf.size else 0
        median = np.median(values)
        clipped = light >= 35 and median <= (3 if ball else 1)
        flat = (
            median <= min(10, light / 10 if turf.size else 5)
            and values.std() < 0.75
        )
        if clipped or flat:
            return name
    return None


def _open_sky(view: View) -> bool:
    """The stadium has no ceiling. All four corner rays must point up."""
    camera = view.camera
    w, h = camera.width, camera.height
    rays = camera.rays(np.array([[0, 0], [w, 0], [0, h], [w, h]]))
    return bool(
        (rays @ camera.world_to_camera[:3, 2] > 0).all()
        and np.allclose(view.depth, camera.far, rtol=0.001)
    )


def check_image(
    view: View, name: str, *, stadium_background: bool = False
) -> None:
    rgb, ids, depth = view.rgb, view.ids, view.depth
    w, h = view.camera.width, view.camera.height
    if (
        (w, h) not in [(x, y) for x, y, _ in VIEWS]
        or rgb.dtype != np.uint8
        or rgb.shape != (h, w, 3)
        or ids.dtype.kind not in "iu"
        or ids.shape != (h, w)
        or depth.dtype.kind != "f"
        or depth.shape != (h, w)
    ):
        raise ValueError((name, w, "invalid image format"))
    if ids.min() < 0 or ids.max() > 65535:
        raise ValueError((name, w, "invalid segments"))
    if not ids.any() and not (stadium_background and _open_sky(view)):
        raise RejectedView(name, w, "empty or invalid segments")
    if not view.parts or not set(
        np.flatnonzero(view.counts)
    ) <= view.parts.keys() | {0}:
        raise ValueError((name, w, "unknown segments"))
    z = depth[ids != 0]
    if z.size and (
        not np.isfinite(z).all()
        or z.min() < view.camera.near - 0.001
        or z.max() > view.camera.far
    ):
        raise RejectedView(name, w, "invalid optical depth")
    # Allow close passes unless one object leaves less than 15% of the view.
    limit = 0.85 * ids.size
    near = depth <= 0.5
    if np.count_nonzero(near) > limit:
        counts = np.bincount(ids[near], minlength=len(view.counts))
        for owner, parts in view.instances.items():
            kind = view.parts[parts[0]].kind
            if kind in {"own_body", "turf", "line_paint", "floor"}:
                continue
            if counts[parts].sum() > limit:
                raise RejectedView(name, w, f"camera blocked by {owner}")
    _check_rgb(view, name)


def _check_rgb(view: View, name: str) -> None:
    w, rgb = view.camera.width, view.rgb
    mean, deviation = cv2.meanStdDev(rgb)
    if deviation.max() < 1.5 or (mean.max() < 5 and deviation.max() < 5):
        raise RejectedView(name, w, "black or flat RGB")
    # A few isolated dark pixels can inflate variance on a clipped image.
    if mean.min() >= 254.5:
        raise RejectedView(name, w, "clipped RGB")
    for band in np.array_split(rgb, 4):
        for tile in np.array_split(band, 4, axis=1):
            if tile.max() <= 8 and cv2.meanStdDev(tile)[1].max() < 0.25:
                raise RejectedView(name, w, "missing RGB tile")
    if actor := _dark_actor(view):
        raise RejectedView(name, w, f"missing material on {actor}")


def camera_data(camera: Camera) -> dict:
    k = camera.intrinsics.astype(float)
    k[:2, 2] -= 0.5
    return {
        "width": camera.width,
        "height": camera.height,
        "K": k.tolist(),
        "near": camera.near,
        "far": camera.far,
        "field_from_camera": np.linalg.inv(camera.world_to_camera).tolist(),
        "position": camera.pos.tolist(),
        "distortion_model": "none",
        "distortion": [],
    }


def _pitch(prepared: PreparedScene, index: int) -> Pitch:
    dimensions = prepared.layout.field
    landmarks, lines = field.markings(dimensions)
    meshes = {"center": field.spot(dimensions)}
    # Transform actual post and tape rasters, including split primitives.
    for i, instance in enumerate(prepared.layout.instances):
        name = instance.part.name
        if name != "markings" and not name.startswith("post_"):
            continue
        if (
            instance.part.link == "blades"
            or instance.raster is None
            or not prepared.active[index, i]
        ):
            continue
        matrix = prepared.transforms[index, i]
        local = prepared.triangles[instance.raster]
        triangles = local @ matrix[:3, :3].T + matrix[:3, 3]
        meshes[name] = (
            np.concatenate((meshes[name], triangles))
            if name in meshes
            else triangles
        )
    condition = prepared.layout.scenes[index].frame.condition
    if condition.paint == "tape":
        from ..render.turf import lay_tape

        tape = lay_tape(dimensions, condition.seed + 7120, lines)
        # The isolated centre is laid last, over the halfway stripe.
        count = 2 if dimensions.mark_shape == "cross" else 1
        size = sum(len(f) for f in tape.faces[-count:])
        meshes["center"] = meshes["markings"][-size:]
    return Pitch(landmarks, dimensions, lines, meshes)


@lru_cache(maxsize=3)
def _dressed(model: rig.Rig, bib: Path) -> RobotModel:
    """Fit the same cloth to the trunk without mutating the shared rig."""
    dressed = copy(model)
    cloth = trimesh.load_mesh(bib, process=False, skip_materials=True)
    root = model.root_link
    dressed.meshes = {
        **model.meshes,
        root: cast(
            trimesh.Trimesh,
            trimesh.util.concatenate([model.meshes[root], cloth]),
        ),
    }
    return RobotModel(dressed)


@lru_cache(maxsize=16)
def _ball(path: Path) -> trimesh.Trimesh:
    return trimesh.load_mesh(path, skip_materials=True)


def _link_poses(links: dict) -> dict:
    matrices = np.stack(list(links.values()))
    q = Rotation.from_matrix(matrices[:, :3, :3]).as_quat(scalar_first=True)
    poses = np.column_stack((matrices[:, :3, 3], q))
    return dict(zip(links, poses.tolist(), strict=True))


def _field_model(pitch: Pitch) -> dict:
    field = pitch.dimensions
    model = {
        "lines": pitch.lines,
        "line_width": field.line_width,
        "dimensions": asdict(field),
        "paint_height": PAINT_HEIGHT,
        "mark_shape": field.mark_shape,
        "mark_diameter": field.mark_diameter,
        "marks": [
            {"id": p["id"], "center": p["position"][:2]}
            for p in pitch.landmarks
            if p["class_name"] in {"CenterSpot", "PenaltySpot"}
        ],
        "warp": None,
    }
    if pitch.halfway is not None:
        model["nominal_fields"] = [
            "dimensions",
            "line_width",
            "paint_height",
            "mark_diameter",
        ]
        model["mark_shape"] = "cross"
        for mark in model["marks"]:
            mark["shape"] = "strip" if mark["id"] == "center" else "cross"
    return model


def _record(
    prepared: PreparedScene,
    index: int,
    view: View,
    exposure: dict,
    lookup: Lookup,
    pitch: Pitch,
) -> dict:
    from . import annotate

    scene = prepared.layout.scenes[index]
    poses, models, balls = {}, {}, {}
    for robot in scene.robots:
        model = rig.model(robot.model, lookup)
        poses[robot.id] = model.transforms(robot)
        models[robot.model] = _dressed(model, lookup(robot.model + "-bib").path)
    if ball := scene.ball:
        balls[ball.asset_id] = _ball(lookup(ball.asset_id).path)
    observer = scene.observer
    decisions = annotate(
        view, pitch, scene, poses, models, balls, exposure=exposure
    )
    actors = training.actor_ignores(view, scene, poses, decisions["rejected"])
    measured = coverage.measure(
        view,
        scene,
        poses,
        decisions["annotations"],
        focal_544=exposure["focal_544"],
        ball_blur=exposure["ball_blur"],
        foot_blur=exposure["foot_blur"],
    )
    return {
        "scene": asdict(scene),
        "camera": camera_data(view.camera),
        "exposure": exposure,
        "parts": {i: asdict(p) for i, p in view.parts.items()},
        "field_model": _field_model(pitch),
        "link_poses": {
            name: _link_poses(links) for name, links in poses.items()
        },
        "observer_links": rig.model(observer.model, lookup).transforms(observer)
        if observer
        else None,
        "ideal_field_landmarks": pitch.landmarks,
        "ball_coverage": measured,
        "actor_ignores": actors,
        **decisions,
    }


@lru_cache(maxsize=3)
def _measured(lookup: Lookup, field_id: str) -> Pitch:
    return marks.pitch(cached_venue(lookup, field_id))


def ground_height(survey: Survey, kind: str, links: dict) -> float:
    """Sample relief at the same XY used by the training labels."""
    xy = ground_point(kind, links)[:2]
    return float(survey.height_at(np.asarray(xy)))


def write_view(
    root: Path,
    prepared: PreparedScene,
    index: int,
    view: View,
    exposure: dict,
    lookup: Lookup,
) -> None:
    """Write all artifacts under the frame root in private batch scratch."""
    scene = prepared.layout.scenes[index]
    frame = scene.frame
    check_image(
        view,
        frame.name,
        stadium_background=(
            frame.mode == "background" and frame.condition.venue == "stadium"
        ),
    )
    selection = prepared.layout.capture
    venue = None
    if selection:
        venue = cached_venue(lookup, selection.field_id)
        pitch = _measured(lookup, selection.field_id)
    else:
        pitch = _pitch(prepared, index)
    record = _record(prepared, index, view, exposure, lookup, pitch)
    if venue:
        record["ground_z"] = {
            r.id: ground_height(
                venue.survey, r.model, record["link_poses"][r.id]
            )
            for r in scene.robots
        }
        for item in marks.ignores(venue, view):
            record["actor_ignores"].append(item)
            record["rejected"].append(
                {
                    "id": item["id"],
                    "class_name": item["class"],
                    "reason": "captured_background_" + item["class"].lower(),
                    "bbox": item["bbox"],
                    "keypoints": [],
                }
            )
    camera = view.camera
    folder = root / f"{camera.width}x{camera.height}"
    record["goals"] = goals.label(view, prepared, index, record)
    folder.mkdir(parents=True)
    png(folder / "rgb.png", cv2.cvtColor(view.rgb, cv2.COLOR_RGB2BGR))
    png(folder / "segments.png", view.ids.astype(np.uint16))
    mm = np.rint(view.depth.astype(float) * 1000)
    valid = (view.ids != 0) & (view.depth < camera.far * 0.999) & (mm < 65536)
    png(folder / "depth.png", np.where(valid, mm, 0).astype(np.uint16))
    (folder / "record.json").write_text(encode(record))
