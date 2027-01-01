"""Estimate local diffuse return from the native colour and posed surfaces."""

import cv2
import numpy as np
from scipy.special import ndtr

from ..clothing.equipment import COLORS
from ..prepared import PreparedScene
from ..records import Part
from ..render import raster
from ..render.capture import Projection
from ..staging import roughness_gain
from .probes import Room
from .venue import Appearance, Venue

SHELL, HEAD, ALLOY, TITANIUM, MATTE, BIB, BALL, FABRIC, SKIN = range(9)
LUMA = np.array([0.2126, 0.7152, 0.0722])


def _unit(v: np.ndarray) -> np.ndarray:
    return v / np.maximum(np.linalg.norm(v, axis=1, keepdims=True), 1e-8)


def _normals(
    p: Projection, y: np.ndarray, x: np.ndarray, world: np.ndarray
) -> np.ndarray:
    """Differentiate within a link only, rejecting depth discontinuities."""
    index = np.full(p.ids.shape, -1, np.int32)
    index[y, x] = np.arange(len(y))
    z = p.depth[y, x]
    limit = 4 * z / p.camera.intrinsics[0, 0]

    def offset(dy: int, dx: int) -> np.ndarray:
        i = (y + dy).clip(0, p.camera.height - 1)
        j = (x + dx).clip(0, p.camera.width - 1)
        other = index[i, j]
        good = (
            (other >= 0)
            & (p.ids[i, j] == p.ids[y, x])
            & (abs(z - p.depth[i, j]) < limit)
        )
        return np.where(good[:, None], world[other] - world, 0)

    n = _unit(
        np.cross(offset(1, 0) - offset(-1, 0), offset(0, 1) - offset(0, -1))
    )
    # Smooth tessellation glints away from creases and silhouettes.
    radius = 3 if p.camera.width > 800 else 1
    k = 2 * radius + 1
    image = np.zeros((*p.ids.shape, 3), np.float32)
    image[y, x] = n
    kernel = np.ones((k, k), np.uint8)
    labels = p.ids.astype(np.float32)
    interior = (cv2.dilate(labels, kernel) == cv2.erode(labels, kernel))[y, x]
    smooth = cv2.bilateralFilter(image, k, 0.27, radius * 0.7)
    n[interior] = _unit(smooth[y[interior], x[interior]])
    return n


def _finish(part: Part, model: str) -> int:
    if part.kind == "ball":
        return BALL
    link = part.link.lower()
    if link == "jersey":
        return BIB
    if link == "trunk" or any(
        key in link for key in ("foot", "ankle_roll", "end_ball", "logo")
    ):
        return MATTE
    if "head" in link and link != "head_1" and "yaw" not in link:
        return HEAD
    if model == "T2" and any(
        key in link
        for key in (
            "shoulder",
            "elbow",
            "hip",
            "knee",
            "wrist_pitch",
            "waist_yaw",
        )
    ):
        return TITANIUM
    if model == "T1" and any(
        key in link
        for key in ("shoulder_roll", "hip_roll", "knee_pitch", "ankle_pitch")
    ):
        return ALLOY
    return SHELL


def _finishes(
    prepared: PreparedScene,
    index: int,
    ids: np.ndarray,
    surfaces: np.ndarray | None,
) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    scene = prepared.layout.scenes[index]
    robots = {r.id: r for r in scene.robots}
    if scene.observer:
        robots["observer"] = scene.observer
    unique, inverse = np.unique(ids, return_inverse=True)
    finish = np.zeros(len(unique), int)
    fibre = np.zeros(len(unique))
    shadow = np.zeros(len(unique))
    for j, key in enumerate(unique):
        item = prepared.layout.instances[key - 1]
        if item.part.kind == "person":
            finish[j] = FABRIC
            continue
        part = item.part
        robot = robots.get(part.owner or "")
        finish[j] = _finish(part, robot.model if robot else "")
        if robot and robot.model == "K1":
            shadow[j] = 0.37 if part.link.lower() in {"trunk", "jersey"} else 1
        if robot and robot.jersey and finish[j] == BIB:
            peak = max(COLORS[robot.jersey.split("/")[0]]) / 255
            fibre[j] = max(0, 1 - 2 * peak**2.2)
    result = finish[inverse]
    if surfaces is not None:
        result[surfaces == raster.SKIN] = SKIN
        result[surfaces == raster.SHOE] = MATTE
    return result, fibre[inverse, None], shadow[inverse, None]


def _irradiance(
    turf: np.ndarray,
    reference: float,
    world: np.ndarray,
    n: np.ndarray,
    ball: np.ndarray,
    lamps: np.ndarray,
) -> np.ndarray:
    green = np.maximum(turf[:, 1:2], 1e-5)
    z = np.maximum(world[:, 2:3], 0)
    gain = (green / reference).clip(0.68, 1.42) ** (
        1.15 - 0.4 * np.minimum(z, 1)
    )
    up = n[:, 2:3]
    direction = np.broadcast_to(0.83 + 0.41 * up, turf.shape).copy()
    incident = up[ball]
    hue = 1.0
    fill = lamps[lamps[:, 7] == 0]
    if len(fill):
        incoming = np.zeros_like(world)
        for lamp in fill:
            ray = lamp[:3] - world
            d2 = np.maximum((ray**2).sum(axis=1, keepdims=True), 1e-4)
            incoming += ray * lamp[6] / d2**1.5
        side = (_unit(incoming) * n).sum(axis=1, keepdims=True)
        tint = fill[:, 6] @ fill[:, 3:6]
        tint = tint / max(tint.mean(), 1e-6)
        direction += 0.27 * side * tint
        hue = 1 + 0.65 * side[ball] * (tint - 1)
        incident = 0.60 * incident + 0.83 * side[ball]
    sky = (0.5 + 0.5 * incident).clip(0, 1)
    direction[ball] = (
        hue
        * np.clip(reference / 0.385, 0.45, 1.32) ** 1.5
        * (0.36 + 0.93 * sky**2)
    )
    bounce = (turf / green).clip(0, 1) ** 2
    weight = 0.22 * np.exp(-z / 0.68) * (1 - up)
    return gain * direction * (1 - weight * (1 - bounce))


def _response(
    rgb: np.ndarray,
    finish: np.ndarray,
    fibre: np.ndarray,
    coverage: np.ndarray,
    reference: float,
    dye_return: float | None,
    skin_return: float,
    up: np.ndarray,
) -> np.ndarray:
    peak = rgb.max(axis=1, keepdims=True)
    luma = rgb @ LUMA[:, None]
    level = 0.72 * luma + 0.28 * peak
    pedestal = 0.106 * (0.42 / reference) ** 1.85
    gain = 0.022 + 0.91 * level / (level + pedestal)
    hard = (finish == SHELL) | (finish == HEAD)
    gain[hard] *= np.minimum(0.55 + 0.78 * level[hard], 1)
    for metal, fraction in ((TITANIUM, 0.55), (ALLOY, 0.22)):
        gain[finish == metal] += fraction * (1 - gain[finish == metal])
    # Reduce native ambient light on vertical matte surfaces in dim rooms.
    matte = (finish == BIB) | (finish == MATTE)
    gain[matte] *= 1 - max(0, 1 - reference / 0.41) * (1 - up[matte].clip(0, 1))
    # Restore weak-channel absorption on resolved dyes and printed ink.
    chroma = (peak - rgb.min(axis=1, keepdims=True)) / (peak + 0.035)
    gain *= 1 + 0.4 * chroma
    ratio = (rgb + 0.004) / (peak + 0.004)
    dye = ((chroma - 0.58) / 0.25).clip(0, 1)
    weak = ((0.55 - ratio) / 0.35).clip(0, 1)
    pigment = ratio ** (0.1 + 1.4 * dye * weak)
    ball = finish == BALL
    ink = coverage * ((chroma[ball] - 0.36) / 0.30).clip(0, 1)
    pigment[ball] = ratio[ball] ** (2.6 * ink - 0.8)
    veil = ((luma[ball] / (peak[ball] + 0.01) - 0.22) / 0.56).clip(0, 1)
    gain[ball] *= (0.90 - 0.09 * chroma[ball]) * (1 - 0.9 * ink * veil)
    out = gain * pigment
    out[ball] += 0.003 / np.maximum(rgb[ball], 0.005)
    out[finish == FABRIC] = 0.31 + 0.54 * gain[finish == FABRIC]
    out[finish == SKIN] = (
        (0.65 + 0.35 * gain[finish == SKIN])
        * np.array([0.34, 0.25, 0.22])
        * skin_return
    )
    if fibre.any():
        amount = fibre * ((chroma - 0.18) / 0.35).clip(0, 1)
        neutral = 0.075 * np.sqrt(luma) / np.maximum(rgb, 0.004)
        out += (1 if dye_return is None else 0.08) * amount * (neutral - out)
        if dye_return is not None:
            lift = (0.15 / peak.clip(0.04, 0.48)) ** 0.4
            out *= 1 + amount * dye_return * lift * ratio**1.4
    return out


def shade(
    prepared: PreparedScene,
    index: int,
    venue: Venue,
    room: Room,
    appearance: Appearance,
    p: Projection,
    y: np.ndarray,
    x: np.ndarray,
    world: np.ndarray,
    rgb: np.ndarray,
) -> np.ndarray:
    surfaces = p.surfaces[y, x] if p.surfaces is not None else None
    finish, fibre, shadow = _finishes(prepared, index, p.ids[y, x], surfaces)
    n = _normals(p, y, x, world)
    ball = finish == BALL
    sphere = prepared.layout.scenes[index].ball
    if sphere:
        n[ball] = _unit(world[ball] - sphere.position)
    turf = room.turf(world[:, :2])
    diffuse = _irradiance(
        turf, room.reference, world, n, ball, venue.survey.lamps
    )
    # A print feature about 5 mm wide fades into its ground coat at distance.
    distance = np.linalg.norm(world[ball] - p.camera.pos, axis=1, keepdims=True)
    coverage = np.minimum(
        1, 0.005 * p.camera.intrinsics[0, 0] / np.maximum(distance, 1e-4)
    )
    gain = _response(
        rgb,
        finish,
        fibre,
        coverage,
        room.reference,
        appearance.cloth_return,
        venue.manifest.response.skin_return,
        n[:, 2:3],
    )
    # Feather only the change in diffuse return at supersampled silhouettes.
    correction = np.zeros((*p.ids.shape, 3), np.float32)
    correction[y, x] = diffuse * gain - 1
    smooth = cv2.GaussianBlur(correction, (0, 0), 0.55)
    lit = rgb * (1 + 0.83 * correction[y, x] + 0.17 * smooth[y, x])
    height = world[~ball, 2:3].clip(0, 1)
    lit[~ball] += (
        0.002 * (0.65 + 0.35 * height) * (1 - rgb[~ball]) ** 3 * [0.89, 1, 1.05]
    )
    head = finish == HEAD
    lit[head] -= 0.35 * np.minimum(lit[head], 0.012)
    seed = prepared.layout.scenes[index].frame.condition.seed
    lit += _reflection(room, world, n, p.camera.pos, finish, turf, seed)
    delta = lit - rgb
    lit = rgb + delta / (1 + np.maximum(delta, 0) / np.maximum(1 - rgb, 1e-6))
    if appearance.shadow_return is not None:
        level = 0.73 * (lit @ LUMA[:, None]) + 0.27 * lit.max(
            axis=1, keepdims=True
        )
        toe = level**2 / (level**2 + 0.008**2)
        lit *= 1 - (1 - appearance.shadow_return) * shadow * toe / (
            1 + (level / 0.18) ** 2
        )
    return lit


def _ceiling(
    panels: np.ndarray,
    world: np.ndarray,
    reflected: np.ndarray,
    spread: np.ndarray,
) -> np.ndarray:
    """Integrate each angular lobe over a rectangle in the ceiling plane."""
    radiance = np.zeros_like(world)
    up = reflected[:, 2] > 0.12
    if not up.any():
        return radiance
    rays = reflected[up]
    slope = rays[:, :2] / rays[:, 2:]
    scale = np.sqrt(1 + slope**2) * spread[up, None] / rays[:, 2:]
    points = world[up]
    total = np.zeros_like(points)
    for z in np.unique(panels[:, 4]):
        dz = z - points[:, 2:]
        centre = points[:, :2] + dz * slope
        sigma = scale * np.maximum(dz, 1e-4)
        for panel in panels[panels[:, 4] == z]:
            hi = ndtr((panel[[1, 3]] - centre) / sigma)
            lo = ndtr((panel[[0, 2]] - centre) / sigma)
            total += (
                (hi - lo).prod(axis=1, keepdims=True) * panel[5:] * (dz > 0)
            )
    # Taper the unstable footprint at grazing incidence.
    t = ((rays[:, 2:] - 0.12) / 0.28).clip(0, 1)
    radiance[up] = total * t**2 * (3 - 2 * t)
    return radiance


def _reflection(
    room: Room,
    world: np.ndarray,
    normals: np.ndarray,
    eye: np.ndarray,
    finish: np.ndarray,
    turf: np.ndarray,
    seed: int,
) -> np.ndarray:
    # Effective angular spread and specular return of each glossy finish.
    spread = np.zeros(len(world))
    strength = np.zeros(len(world))
    for material, width, gain in (
        (HEAD, 0.17, 1.90),
        (SHELL, 0.19, 0.32),
        (BALL, 0.18, 0.32),
        (ALLOY, 0.22, 0.70),
        (TITANIUM, 0.25, 1.70),
    ):
        spread[finish == material] = width
        strength[finish == material] = gain
    glossy = strength > 0
    n = normals[glossy]
    view = _unit(eye - world[glossy])
    cosine = (view * n).sum(axis=1, keepdims=True).clip(0, 1)
    reflected = 2 * cosine * n - view
    roughness = roughness_gain(seed)
    light = _ceiling(
        room.panels, world[glossy], reflected, spread[glossy] * roughness**2
    )
    reflected_room = room.sample(world[glossy], reflected)
    # Nyx already supplies the diffuse pedestal. Keep bright room contrast.
    peak = np.maximum(0, reflected_room.mean(axis=1, keepdims=True) - 0.115)
    light += peak * (0.65 + reflected_room)
    up = np.sqrt(reflected[:, 2:].clip(0, 1))
    down = (-1.5 * reflected[:, 2:]).clip(0, 1)
    light += up * turf[glossy, 1:2] ** 2.2 + 0.045 * down * turf[glossy] ** 2.2
    fresnel = (0.055 + 0.22 * (1 - cosine) ** 5) * np.minimum(5 * cosine, 1)
    result = np.zeros_like(world)
    result[glossy] = light * fresnel * strength[glossy, None]
    return result
