"""Lighting and paired development for a registered Gaussian background."""

from functools import lru_cache
from pathlib import Path
from typing import TYPE_CHECKING

import numpy as np

from ..color import linear, srgb
from ..plan import RejectedView
from ..prepared import PreparedScene
from ..records import Scene
from ..render import image
from ..render.capture import Develop, Projection
from . import detail, materials, probes, sensor, shadows
from .venue import Appearance, Selection, Venue
from .visibility import Visibility

if TYPE_CHECKING:
    from ..labels.view import View
    from .depth import Cloud


def lights(venue: Venue, selection: Selection) -> dict:
    flux = venue.manifest.appearances[selection.appearance].flux
    return {
        "glow": {},
        "lights": [
            {
                "type": "point",
                "pos": row[:3].tolist(),
                "color": row[3:6].tolist(),
                "intensity": float(row[6] * flux),
                "shadow": bool(row[7]),
            }
            for row in venue.survey.lamps
        ],
    }


# The render worker is single-threaded. Evict before allocating the next cloud.
_resident: tuple[tuple, "Cloud"] | None = None


def release() -> None:
    global _resident
    _resident = None


def _cloud(selection: Selection, device: str) -> "Cloud":
    global _resident
    key = (selection.splat.sha256, selection.source_to_field, device)
    if _resident is None or _resident[0] != key:
        release()
        from .depth import Cloud

        _resident = (key, Cloud(selection, device))
    return _resident[1]


def developer(
    prepared: PreparedScene, venue: Venue, device: str, cache: Path
) -> Develop:
    selection = prepared.layout.capture
    if selection is None or any(
        venue.select(selection.appearance, scene.camera.position) != selection
        for scene in prepared.layout.scenes
    ):
        message = "Prepared capture disagrees with the verified survey"
        raise ValueError(message)
    room = probes.measured(venue, selection, cache)
    appearance = venue.manifest.appearances[selection.appearance]
    from .depth import resolve

    _cloud(selection, device)
    indices = {
        scene.frame.name: i for i, scene in enumerate(prepared.layout.scenes)
    }
    if len(indices) != len(prepared.layout.scenes):
        message = "Duplicate scene in measured batch"
        raise ValueError(message)
    floor = shadows.Floor(prepared, venue.survey)
    atlas = lru_cache(maxsize=1)(floor.render)

    def develop(scene: Scene, projection: Projection) -> tuple["View", dict]:
        image.check_buffers(
            projection.camera,
            projection.scale,
            projection.rgb,
            projection.depth,
            projection.ids,
        )
        visibility = _cloud(selection, device).visibility(projection)
        corrected = resolve(projection, visibility)
        # Rays missing every mesh have no owner in the saved depth image.
        wall = visibility.reliable & (visibility.expected_z <= 0.5)
        wall &= visibility.hidden | (projection.ids == 0)
        if wall.mean() > 0.85:
            raise RejectedView(
                scene.frame.name,
                projection.camera.width,
                "camera blocked by captured surface",
            )
        index = indices[scene.frame.name]
        rgb = composite(
            projection,
            visibility,
            atlas(index),
            venue,
            prepared,
            index,
            room,
            appearance,
        )
        final, exposure = sensor.develop(
            scene,
            corrected,
            rgb,
            room.gain,
            venue.manifest.response,
            appearance,
        )
        return corrected.view(final), exposure

    return develop


def composite(
    projection: Projection,
    visibility: Visibility,
    atlas: shadows.Atlas,
    venue: Venue,
    prepared: PreparedScene,
    index: int,
    room: probes.Room,
    appearance: Appearance,
) -> np.ndarray:
    camera = projection.camera
    rgb = image.crop(camera, projection.scale, projection.rgb)
    valid = (projection.depth > 0) & np.isfinite(projection.depth)
    actors = [
        i for i, p in projection.parts.items() if p.kind in shadows.ACTORS
    ]
    foreground = visibility.foreground
    valid &= np.isfinite(foreground) & ~visibility.hidden
    floor = projection.ground & visibility.reliable
    actor = np.isin(projection.ids, actors)
    y, x = np.nonzero(valid & (floor | actor))
    if not len(y):
        return rgb
    # Match the depth raster's nearest padded texel, including at the
    # asymmetric edge of the wide crop. Its optical Z is unchanged.
    native = image.render_camera(camera, projection.scale)
    u, v = image.sample_map(camera, projection.scale)
    rays = native.rays(np.rint(np.column_stack((u[y, x], v[y, x]))) + 0.5)
    world = camera.pos + projection.depth[y, x, None] * (
        rays @ camera.world_to_camera[:3, :3]
    )
    surface = floor[y, x]
    body = ~surface
    raw = linear(rgb[y, x].astype(np.float32) / 255)
    lit = raw.copy()
    response = venue.manifest.response
    if response.detail != "baked" or response.patches:
        turf = [i for i, p in projection.parts.items() if p.kind == "turf"]
        rows, cols = y[surface], x[surface]
        lit[surface] = detail.apply(
            venue,
            room,
            camera,
            world[surface],
            projection.depth[rows, cols],
            np.isin(projection.ids[rows, cols], turf),
            rgb[rows, cols],
            lit[surface],
        )
    lit[surface] *= 1 - atlas.sample(world[surface, :2])[:, None]
    if body.any():
        lit[body] = materials.shade(
            prepared,
            index,
            venue,
            room,
            appearance,
            projection,
            y[body],
            x[body],
            world[body],
            raw[body],
        )
        clearance = world[body, 2] - venue.survey.height_at(world[body, :2])
        contact = (1 - abs(clearance) / 0.045).clip(0, 1) ** 2
        lit[body] *= 1 - shadows.STRENGTH * 0.70 * contact[:, None]
    transmission = (1 - foreground[y, x, None]).clip(0, 1)
    result = raw + transmission * (lit - raw)
    rgb[y, x] = np.rint(255 * srgb(result.clip(0, 1))).astype(np.uint8)
    return rgb
