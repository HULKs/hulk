"""Render both crops before advancing the physical scene."""

from collections.abc import Generator
from typing import TYPE_CHECKING

from ..camera import Camera
from ..prepared import PreparedScene
from ..records import VIEWS, CameraPose
from . import device as devices
from . import raster

if TYPE_CHECKING:
    from ..labels.view import View


def _profiles(
    pose: CameraPose,
) -> tuple[tuple[Camera, ...], tuple[Camera, ...]]:
    from ..scene.observer import camera
    from .image import render_camera

    views = tuple(camera(pose, w, h) for w, h, _ in VIEWS)
    native = tuple(
        render_camera(view, scale)
        for view, (_, _, scale) in zip(views, VIEWS, strict=True)
    )
    return views, native


def capture(
    prepared: PreparedScene, device: int
) -> Generator[tuple[int, "View", dict]]:
    """One load per batch. Call close on this thread if stopping mid-pair."""
    from ..labels.view import View
    from .image import develop

    runtime = devices.runtime(device)
    scenes = prepared.layout.scenes
    parts = {
        i: item.part for i, item in enumerate(prepared.layout.instances, 1)
    }
    _, profiles = _profiles(scenes[0].camera)
    with (
        runtime.load(prepared, profiles) as color,
        raster.batch(prepared) as sharp,
    ):
        for i, scene in enumerate(scenes):
            views, native = _profiles(scene.camera)
            color.upload(i, native)
            for j, (camera, (_, _, scale)) in enumerate(
                zip(views, VIEWS, strict=True)
            ):
                rgb = color.render(j)
                depth, ids = sharp.draw(i, camera)
                image, exposure = develop(
                    scene, camera, scale, rgb, depth, ids, parts
                )
                yield i, View(camera, image, depth, ids, parts), exposure
