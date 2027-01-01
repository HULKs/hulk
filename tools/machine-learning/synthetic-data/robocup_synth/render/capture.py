"""Render both crops before advancing the physical scene."""

from collections.abc import Callable, Generator
from dataclasses import dataclass
from functools import cached_property
from typing import TYPE_CHECKING

import numpy as np

from ..camera import Camera
from ..prepared import PreparedScene
from ..records import VIEWS, CameraPose, Part, Scene
from . import device as devices
from . import raster

if TYPE_CHECKING:
    from ..labels.view import View


@dataclass(frozen=True)
class Projection:
    """Native padded RGB and sharp, rectified optical depth and owners."""

    camera: Camera
    scale: int
    rgb: np.ndarray
    depth: np.ndarray
    ids: np.ndarray
    parts: dict[int, Part]
    surfaces: np.ndarray | None = None

    @cached_property
    def ground(self) -> np.ndarray:
        return np.isin(
            self.ids,
            [
                i
                for i, p in self.parts.items()
                if p.kind in {"turf", "line_paint"}
            ],
        )

    @cached_property
    def uprights(self) -> np.ndarray:
        # Bars and rear supports share the post class, but have no base.
        return np.isin(
            self.ids,
            [i for i, p in self.parts.items() if p.owner_link == "post"],
        )

    def view(self, image: np.ndarray) -> "View":
        from ..labels.view import View

        return View(self.camera, image, self.depth, self.ids, self.parts)


type Develop = Callable[[Scene, Projection], tuple["View", dict]]


def _develop(scene: Scene, projection: Projection) -> tuple["View", dict]:
    from .image import develop

    image, exposure = develop(
        scene,
        projection.camera,
        projection.scale,
        projection.rgb,
        projection.depth,
        projection.ids,
        projection.parts,
    )
    return projection.view(image), exposure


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
    prepared: PreparedScene, device: int, *, develop: Develop = _develop
) -> Generator[tuple[int, "View", dict]]:
    """One load per batch. Call close on this thread if stopping mid-pair."""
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
                depth, ids, surfaces = sharp.draw(i, camera)
                projection = Projection(
                    camera, scale, rgb, depth, ids, parts, surfaces
                )
                yield i, *develop(scene, projection)
