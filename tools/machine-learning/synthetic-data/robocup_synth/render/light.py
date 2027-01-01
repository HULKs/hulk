"""Physical lights and visible emitters for one fixed venue appearance."""

from math import cos, radians, sin, tan
from pathlib import Path

import cv2
import numpy as np

from ..assets import Asset, Lookup
from ..records import Condition
from ..scene.hall.structure import Structure
from ..storage import builder_key, content_key, publish

# Longitude from the panorama's left edge and elevation in degrees. For the
# second panorama use the glow above the stand that hides the solar disc.
SUN = {"orlando_stadium": (216.1, 51.8), "stadium_01": (250.0, 23.0)}
SUN_CHANCE = {"glass": (0.5, 1.0), "open": (0.03, 0.2)}
SKY_BUILDER = builder_key("render/light.py")


def _white(kelvin: float) -> np.ndarray:
    """Linear RGB relative to 5000 K at constant luminance."""
    warm = (5000 - kelvin) / 1000
    tint = np.array([1 + 0.11 * warm, 1, 1 - 0.17 * warm]).clip(0.3, 2)
    return tint / (tint @ (0.2126, 0.7152, 0.0722))


def _lamps(room: Structure, level: float, color: list) -> list[dict]:
    grid = room.light_grid()
    area = (room.x1 - room.x0) * (room.y1 - room.y0)
    # Scale the on-axis intensity with area per fixture. Four unshadowed
    # beams approximate the diffuse return onto walls and undersides.
    return [
        {
            "type": "spot",
            "pos": position,
            "inner_angle": 45,
            "outer_angle": 88,
            "color": color,
            "intensity": level * area / len(grid) / 0.8,
            "shadow": True,
        }
        for position in grid
    ] + [
        {
            "type": "directional",
            "dir": (x, y, 0.6),
            "color": color,
            "intensity": 0.22 * level,
            "shadow": False,
        }
        for x, y in ((0.8, 0), (-0.8, 0), (0, 0.8), (0, -0.8))
    ]


def _hall(condition: Condition, hall: dict) -> dict:
    room = Structure(hall)
    kind, day = hall["type"], hall["day_kind"]
    rng = np.random.default_rng([condition.seed, 1191])
    lamp = _white(5000 + 0.35 * rng.normal(-300, 700))
    # Pale walls return more light. Reduce lamp power to leave the meter
    # near unit gain, where the renderer retains the most tonal resolution.
    reflectance = {"trade": 1.0, "columns": 0.45, "tent": 0.6}[kind]
    level = 1.35 * reflectance * rng.uniform(0.8, 1.25)
    if room.tent:
        level *= rng.uniform(0.5, 1)
    outside = {"trade": 5.0, "columns": 3.0, "tent": 5.5}[kind]
    sky = (day != "none") * outside * rng.uniform(0.6, 1.5)
    chance = SUN_CHANCE.get(day, (0.0, 0.1))[condition.severity != "ordinary"]
    beam = []
    if sky and rng.random() < chance:
        level *= 0.75
        beam.append(
            {
                "type": "directional",
                "shadow": True,
                "dir": room.sunbeam(rng).tolist(),
                "color": _white(4600).tolist(),
                "intensity": reflectance * rng.uniform(9, 17),
            }
        )
    return {
        "lights": _lamps(room, level, lamp.tolist()) + beam,
        "glow": {
            "hall/lamps": (lamp * rng.uniform(6, 11)).tolist(),
            "hall/screens": [rng.uniform(1.2, 2.6)] * 3,
        },
        "intensity": max(0.05, sky),
    }


def _stadium(condition: Condition, rotation: float, intensity: float) -> dict:
    if condition.severity == "ordinary":
        return {"lights": [], "glow": {}, "intensity": intensity}
    longitude, elevation = SUN[condition.sky]
    # The panorama samples u = (180 - world azimuth - rotation) / 360.
    azimuth = radians(-longitude - rotation)
    rng = np.random.default_rng([condition.seed, 7107])
    # Attenuate grazing light on vertical faces. Keep fill in shadow.
    lux = (
        rng.uniform(12, 20) / 2
        if condition.severity == "harsh"
        else rng.uniform(2, 6)
    )
    sun = {
        "type": "directional",
        "shadow": True,
        "dir": (cos(azimuth), sin(azimuth), -tan(radians(elevation))),
        "color": (1, rng.uniform(0.88, 1), rng.uniform(0.75, 1.1)),
        "intensity": lux,
    }
    return {"lights": [sun], "glow": {}, "intensity": 0.55}


def _sky(asset: Asset, cache: Path) -> Path:
    """Keep the direct beam under the lighting schedule's control."""
    if asset.id != "orlando_stadium":
        return asset.path
    key = content_key(SKY_BUILDER, asset.sha256)
    path = cache / "sky" / f"{key}.hdr"
    if not path.exists():
        sky = cv2.imread(str(asset.path), cv2.IMREAD_UNCHANGED)
        if sky is None:
            raise OSError(asset.path)
        # The disc and its filtered edge span one degree in this panorama.
        # Replace just that patch with the surrounding sky's radiance.
        longitude, elevation = SUN[asset.id]
        height, width = sky.shape[:2]
        x = (np.arange(width) + 0.5) * 360 / width - longitude
        y = 90 - (np.arange(height) + 0.5) * 180 / height - elevation
        distance = np.hypot(x * cos(radians(elevation)), y[:, None])
        rim = (distance > 0.5) & (distance <= 1)
        sky[distance <= 0.5] = np.median(sky[rim], axis=0)
        ok, data = cv2.imencode(".hdr", sky)
        if not ok:
            raise OSError(path)
        with publish(path) as output:
            output.write(data.tobytes())
    return path


def lights(
    condition: Condition, hall: dict | None, lookup: Lookup, cache: Path
) -> dict:
    """Resolve the HDR panorama and Z-up light descriptions before staging."""
    rng = np.random.default_rng([condition.seed, 7101])
    intensity = rng.uniform(0.7, 1.4)
    rotation = rng.uniform(0, 360)
    if hall is None:
        sky = condition.sky
        setup = _stadium(condition, rotation, intensity)
    else:
        sky = hall["sky"] or condition.sky
        setup = _hall(condition, hall)
    return {
        **setup,
        "rotation": rotation,
        "path": str(_sky(lookup(sky), cache).resolve()),
    }
