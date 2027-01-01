"""One display-referred response for the room and its synthetic subjects."""

import json
from functools import lru_cache

import cv2
import numpy as np

from ..camera import Camera
from ..poses import DATA
from ..records import VIEWS, Scene
from ..render import image
from ..render.capture import Projection
from ..scene import observer
from .venue import Appearance, Response


def _defocus(rgb: np.ndarray, camera: Camera, depth: np.ndarray) -> np.ndarray:
    near = (depth > 0) & (depth < 0.42)
    if not near.any():
        return rgb
    # Match the second moment of a disc from a 2 mm pupil focused at 1 m.
    f = float(camera.intrinsics[0, 0])
    variance = np.zeros_like(depth, dtype=np.float32)
    variance[near] = (
        0.002 * f / 4 * (1 / np.maximum(depth[near], camera.near) - 1)
    ) ** 2
    previous = 0.0
    result = rgb
    for angle in (0.003, 0.0065, 0.011):
        sigma = f * angle
        amount = ((variance - previous) / (sigma**2 - previous)).clip(0, 1)
        if not amount.any():
            break
        edge = cv2.GaussianBlur(amount, (0, 0), sigma)
        blur = cv2.GaussianBlur(rgb, (0, 0), sigma)
        result = result + (blur - result) * np.maximum(amount, edge)[..., None]
        previous = sigma**2
    return result


@lru_cache(maxsize=2)
def _radial(width: int, height: int, k: tuple) -> list:
    """Extra radial spread from the native lens near the rectified edges."""
    native = json.loads((DATA / "x5.json").read_bytes())["native"]
    fx, fy, cx, cy = k[0], k[4], k[2], k[5]
    y, x = np.indices((height, width), dtype=np.float32)
    u, v = (x + 0.5 - cx) / fx, (y + 0.5 - cy) / fy
    radius = cv2.magnitude(u, v)
    r = np.linspace(0, radius.max(), 128)
    # Translation columns give the derivatives along the two lens axes at Z=1.
    _, jac = cv2.projectPoints(
        np.column_stack((r, np.zeros_like(r), np.ones_like(r))),
        np.zeros(3),
        np.zeros(3),
        np.eye(3),
        np.array(native["left_d"]),
    )
    extra = np.sqrt(np.maximum(0, jac[::2, 3] ** -2 - jac[1::2, 4] ** -2))
    step = np.interp(radius, r, extra).astype(np.float32)
    step *= 0.65 / native["left_k"][0] / np.maximum(radius, 1e-6)
    return [
        (
            weight,
            cv2.convertMaps(
                x + offset * fx * u * step,
                y + offset * fy * v * step,
                cv2.CV_16SC2,
            ),
        )
        for offset, weight in (
            (-1.9, 0.1),
            (-0.75, 0.25),
            (0.75, 0.25),
            (1.9, 0.1),
        )
    ]


def _tone(
    rgb: np.ndarray,
    *,
    shoulder: bool,
    sharpen: float | None,
    motion_gain: float = 1,
) -> np.ndarray:
    if shoulder:
        r, g, b = cv2.split(rgb)
        green = ((g - np.maximum(r, b)) / np.maximum(g, 1)).clip(0, 0.26)
        strength = 0.22 + 0.70 * ((g - 58) / 105).clip(0, 1)
        rgb = rgb * (1 - green * strength)[..., None]
        excess = np.maximum(rgb - 215, 0)
        rgb = np.minimum(rgb, 215) + 128 * excess / (128 + excess)
    x = rgb.clip(0, 255)
    x += 0.08 * (x - cv2.cvtColor(x, cv2.COLOR_RGB2GRAY)[..., None])
    r, g, b = cv2.split(x)
    green = (g - np.maximum(r, b)).clip(0, 100)
    x[..., 0] += 0.30 * green
    x[..., 1] -= 0.12 * green
    x[..., 2] -= 0.5 * green * ((g - b) / np.maximum(g, 1)) ** 2
    luma = cv2.cvtColor(x, cv2.COLOR_RGB2GRAY)
    scale = (x.shape[1] / 544) ** 0.5
    detail = luma - cv2.GaussianBlur(luma, (0, 0), 0.92 * scale)
    # Preserve the measured edge response while limiting texture halos.
    gain = 1.4 if shoulder else 1.8
    if sharpen is not None:
        mean = cv2.GaussianBlur(luma, (0, 0), 1.75 * scale)
        square = cv2.GaussianBlur(luma**2, (0, 0), 1.75 * scale)
        deviation = np.sqrt(np.maximum(square - mean**2, 0))
        gain = sharpen + (gain - sharpen) * ((deviation - 10) / 9).clip(0, 1)
    return x + (motion_gain * gain * detail.clip(-17, 17))[..., None]


def _encode(rgb: np.ndarray) -> np.ndarray:
    """Limited-range BT.709 with centred 4:2:0 and filtered chroma."""
    h, w = rgb.shape[:2]
    x = rgb.clip(0, 255)
    y = x @ np.array([0.2126, 0.7152, 0.0722], np.float32)
    diff = cv2.resize(
        x[..., ::2] - y[..., None],
        (w // 2, h // 2),
        interpolation=cv2.INTER_AREA,
    )
    step = np.array([1.5748, 1.8556], np.float32) * (255 / 224)
    diff = np.rint(cv2.GaussianBlur(diff, (3, 3), 0.55) / step) * step
    r, b = cv2.split(cv2.resize(diff, (w, h), interpolation=cv2.INTER_NEAREST))
    y = np.rint(y * (219 / 255)) * (255 / 219)
    out = cv2.merge((y + r, y - (0.2126 * r + 0.0722 * b) / 0.7152, y + b))
    return np.rint(out).clip(0, 255).astype(np.uint8)


def develop(
    scene: Scene,
    projection: Projection,
    rgb: np.ndarray,
    gain: float,
    response: Response,
    appearance: Appearance,
) -> tuple[np.ndarray, dict]:
    camera = projection.camera
    seed = scene.camera.sensor_seed
    # The seed gives both views the same exposure and white balance.
    rng = np.random.default_rng([seed, 7105])
    meter = {
        "gain": gain,
        "exposure": rng.uniform(0.8, 1.15),
        "balance": rng.uniform(0.93, 1.07, 3).tolist(),
    }
    small = observer.camera(scene.camera, *VIEWS[0][:2])
    optics, noise = image.optics(scene, camera)
    moving, lengths, ms = image.motion(
        scene, camera, rgb, projection.depth, projection.ids, projection.parts
    )
    shoulder = response.tone == "shoulder"
    exposure = meter["exposure"] ** (0.5 if shoulder else 1)
    table = (
        (np.arange(256)[:, None] - 3)
        * meter["gain"]
        * exposure
        * meter["balance"]
    )
    x = cv2.LUT(moving, table.astype(np.float32).reshape(256, 1, 3))
    x = _defocus(x, camera, projection.depth)
    extra = (0.28 if shoulder else 0.38) * (camera.width / 544) ** 0.5
    optics["blur_sigma_px"] = float(np.hypot(optics["blur_sigma_px"], extra))
    h, w = x.shape[:2]
    wide = (w, h) == (1280, 1088)
    if wide:
        # Sampling on the native lens already includes radial spread.
        x = image.lens(image.sweep(x, optics))
    x = cv2.GaussianBlur(x, (0, 0), optics["blur_sigma_px"])
    if not wide:
        radial = 0.30 * x
        k = tuple(camera.intrinsics.ravel().tolist())
        for weight, maps in _radial(w, h, k):
            sample = cv2.remap(
                x,
                *maps,
                interpolation=cv2.INTER_LINEAR,
                borderMode=cv2.BORDER_REPLICATE,
            )
            radial += weight * sample
        x = cv2.addWeighted(x, 0.25, radial, 0.75, 0) if shoulder else radial
        x = image.sweep(x, optics)
    sharpen = appearance.sharpen or (1.25 if shoulder else None)
    x = _tone(
        x,
        shoulder=shoulder,
        sharpen=sharpen,
        motion_gain=image.sharpening(optics),
    )
    image.vignette(x, optics)
    luma = cv2.cvtColor(x, cv2.COLOR_RGB2GRAY)
    sigma = np.sqrt(noise**2 + 0.021 * np.maximum(luma, 0))
    shot = np.random.default_rng(seed + 4821).standard_normal(
        luma.shape, dtype=np.float32
    )
    encoded = _encode(x + (sigma * shot)[..., None])
    return image.lens(encoded, rectify=True), {
        "meter": meter,
        "exposure": exposure,
        "white_balance": meter["balance"],
        "exposure_ms": ms,
        "isp": {"output": "nv12-bt709", "noise_sigma": noise},
        "optics": optics,
        "focal_544": float(small.intrinsics[0, 0]),
        **lengths,
    }
