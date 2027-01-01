"""Cross-check Nyx primitives, mesh silhouettes, picks and camera rays."""

from collections.abc import Sequence

import cv2
import numpy as np
import trimesh
from scipy.spatial.transform import Rotation

from ..camera import Camera
from ..fields import FIELDS
from ..prepared import Instance, Layout, PreparedScene
from ..records import VIEWS, CameraPose, Part
from . import nyx, raster

RADIUS = 0.045
LIGHT = {
    "type": "directional",
    "dir": (0, 1, -1),
    "color": (1, 1, 1),
    "intensity": 3.0,
    "shadow": True,
}


def cameras() -> tuple[Camera, ...]:
    from ..scene.observer import camera

    # Face upfield, tilted down so polarities and translation are observable.
    rotation = Rotation.from_euler("x", -np.pi / 2 - np.arctan2(0.8, 3))
    pose = CameraPose(
        (0, -3, 1.2), tuple(rotation.as_quat(scalar_first=True).tolist()), 0, -1
    )
    return tuple(camera(pose, w, h) for w, h, _ in VIEWS)


def _targets(camera: Camera) -> PreparedScene:
    optical = np.array(
        [
            (x, y, 3.0 + 0.5 * (i % 2))
            for i, (x, y) in enumerate(
                (x, y) for y in (-0.5, 0, 0.5) for x in (-0.8, 0, 0.8)
            )
        ]
    )
    centers = camera.pos + optical @ camera.world_to_camera[:3, :3]
    transforms = np.tile(np.eye(4), (1, len(centers), 1, 1))
    transforms[0, :, :3, 3] = centers
    sphere = trimesh.creation.icosphere(subdivisions=4, radius=RADIUS)
    parts = tuple(
        Instance(Part(str(i), "", "target", None, None), None, 0)
        for i in range(len(centers))
    )
    layout = Layout((), FIELDS["small"], parts, {"glow": {}, "lights": [LIGHT]})
    return PreparedScene(
        layout, transforms, np.ones((1, len(parts)), bool), (sphere.triangles,)
    )


def _centroid(mask: np.ndarray) -> np.ndarray:
    y, x = np.nonzero(mask)
    if not len(x):
        message = "Missing calibration silhouette"
        raise RuntimeError(message)
    return np.array([x.mean(), y.mean()]) + 0.5


def _check(
    camera: Camera,
    native: Camera,
    centers: np.ndarray,
    rgb: np.ndarray,
    depth: np.ndarray,
    ids: np.ndarray,
    hits: Sequence[tuple[int, np.ndarray] | None],
) -> None:
    for i, (point, hit) in enumerate(zip(centers, hits, strict=True), 1):
        if hit is None or hit[0] != i:
            message = f"Wrong Nyx pick for calibration target {i}"
            raise RuntimeError(message)
        pixel, _ = camera.project(point)
        x, y = np.floor(pixel).astype(int)
        # Restrict colour evidence to the isolated target neighbourhood.
        crop = rgb[y - 12 : y + 13, x - 12 : x + 13].astype(float)
        green = (crop[:, :, 1] > 1.5 * crop[:, :, 0]) & (
            crop[:, :, 1] > 1.5 * crop[:, :, 2]
        )
        color = _centroid(green) + np.array([x - 12, y - 12])
        silhouette = _centroid(ids == i)
        pick, z = native.project(hit[1])
        texel = np.floor(native.project(point)[0]) + 0.5
        errors = np.array(
            [
                np.linalg.norm(color - pixel),
                np.linalg.norm(silhouette - pixel),
                np.linalg.norm(pick - texel),
                abs(z - depth[y, x]),
            ]
        )
        if (
            ids[y, x] != i
            or not np.isfinite(errors).all()
            or errors[:3].max() >= 1
            or errors[3] >= 0.01
        ):
            message = (
                f"Camera {camera.width}, target {i}: "
                f"RGB, ID, pick (px) and depth (m) errors {errors}"
            )
            raise RuntimeError(message)


def verify(
    runtime: nyx.Runtime, views: Sequence[Camera], native: Sequence[Camera]
) -> None:
    from .image import sample_map

    prepared = _targets(views[0])
    centers = prepared.transforms[0, :, :3, 3]
    with runtime.load(prepared, native, target_radius=RADIUS) as scene:
        scene.upload(0, native)
        for i, (camera, source, (_, _, scale)) in enumerate(
            zip(views, native, VIEWS, strict=True)
        ):
            rgb = scene.render(i)
            pixels = source.project(centers)[0]
            hits = [scene.pick(i, int(x), int(y)) for x, y in pixels]
            u, v = sample_map(camera, scale, high=True)
            crop = cv2.remap(rgb, u, v, cv2.INTER_LINEAR)
            color = cv2.resize(
                crop,
                (camera.width, camera.height),
                interpolation=cv2.INTER_AREA,
            )
            depth, ids = raster.draw(prepared, 0, camera)
            _check(camera, source, centers, color, depth, ids, hits)
