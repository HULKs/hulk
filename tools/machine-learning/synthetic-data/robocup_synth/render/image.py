"""Rectified K1 camera geometry and sensor response."""

import json
from dataclasses import replace
from functools import cache

import cv2
import numpy as np

from ..camera import Camera
from ..color import linear, srgb
from ..poses import DATA
from ..records import VIEWS, Condition, Part, Point, Scene
from ..scene import observer


def render_camera(camera: Camera, scale: int) -> Camera:
    """Cover both sides of the principal point with aligned native buffers."""
    k = camera.intrinsics
    x, y = k[0, 2], k[1, 2]
    half_width = max(x, camera.width - x) * k[1, 1] / k[0, 0]
    half_height = max(y, camera.height - y)
    # Leave two pixels of interpolation margin and align to 32. Nyx stores
    # the vertical angle as a half-precision value in radians.
    width = 32 * int(np.ceil((half_width + 2) / 16)) * scale
    height = 32 * int(np.ceil((half_height + 2) / 16)) * scale
    fov = float(np.float16(2 * np.arctan(height / (2 * scale * k[1, 1]))))
    focal = height / (2 * np.tan(fov / 2))
    native = np.array(
        [[focal, 0, width / 2], [0, focal, height / 2], [0, 0, 1]]
    )
    return replace(camera, width=width, height=height, intrinsics=native)


def sample_map(
    camera: Camera, scale: int, *, high: bool = False
) -> tuple[np.ndarray, np.ndarray]:
    """Map output pixel centres to OpenCV indices in the native render."""
    source = render_camera(camera, scale).intrinsics
    target = camera.intrinsics
    samples = scale if high else 1

    def axis(size: int, i: int) -> np.ndarray:
        centres = (np.arange(size * samples) + 0.5) / samples
        offsets = (centres - target[i, 2]) * source[i, i] / target[i, i]
        return (offsets + source[i, 2] - 0.5).astype(np.float32)

    return np.meshgrid(axis(camera.width, 0), axis(camera.height, 1))


def _response(condition: Condition, scale: float) -> dict:
    """A session shares a colour response and codec, even across projections."""
    seed = condition.seed
    session = np.random.default_rng([seed, 7103])
    if session.random() >= 0.8:
        return {}
    rng = np.random.default_rng([seed, 4822])
    isp = {
        "denoise_strength": rng.uniform(8, 14),
        "denoise_sigma_px": 1.5 * scale,
        "gamma": rng.uniform(0.9, 1.25),
        "gain": rng.uniform(1.05, 1.5),
        "saturation": rng.uniform(0.7, 0.95),
        "sharpen": rng.uniform(0.6, 1.6),
        "sharpen_sigma_px": min(1.0, 0.8 * scale),
        "noise_sigma": rng.uniform(0.1, 0.4),
        "shot_noise": rng.uniform(0.002, 0.008),
        "output": "nv12" if rng.random() < 0.85 else "jpeg",
    }
    if isp["output"] == "jpeg":
        isp["jpeg_quality"] = int(session.integers(85, 98))
    rng = np.random.default_rng([seed, 4823])
    if rng.random() >= 0.2:
        indoor = condition.venue == "convention-hall"
        gamma = rng.uniform(0.84, 1.1) if indoor else rng.uniform(0.9, 1.15)
        gain = rng.uniform(1.16, 1.52) if indoor else rng.uniform(1.05, 1.3)
        saturation = rng.uniform(1.1, 1.42)
        # Lifting shadows and boosting chroma together turns olive fluorescent.
        if gain * 0.18**gamma <= 0.30:
            isp["saturation"] = saturation
        isp.update(
            gamma=gamma,
            gain=gain,
            denoise_strength=rng.uniform(3, 7),
            sharpen=rng.uniform(1.35, 2.1),
            noise_sigma=rng.uniform(0.8, 1.6),
            shot_noise=rng.uniform(0.006, 0.016),
        )
    return isp


def _balance(condition: Condition) -> list[float]:
    rng = np.random.default_rng([condition.seed, 7105])
    strength = 1 if condition.severity == "ordinary" else 1.6
    warm, tint, offset = rng.uniform(-1, 1, 3)
    warm *= 0.035 * strength
    offset *= 0.008 * strength
    return [
        1 + warm + offset,
        1 + 0.012 * strength * (tint - 0.4),
        1 - warm + offset,
    ]


def _radiance(gain: float) -> np.ndarray:
    """Invert sRGB and Reinhard. The final code covers the clipped tail."""
    v = np.minimum(np.arange(256), 254.5) / 255
    tone = linear(v)
    return gain * tone / (1 - tone)


def _codes(light: np.ndarray, white: float) -> np.ndarray:
    x = (light * (1 + light / white**2) / (1 + light)).clip(0, 1)
    return 255 * srgb(x)


def _glare(
    rgb: np.ndarray,
    codes: np.ndarray,
    gain: float,
    white: float,
    strength: float,
) -> np.ndarray:
    """Spread clipped lamp and window energy at one eighth resolution."""
    height, width = rgb.shape[:2]
    table = _radiance(gain).astype(np.float32)
    table[table < white] = 0
    bright = cv2.LUT(rgb[::2, ::2], table)
    if not bright.any():
        return codes
    small = cv2.resize(
        bright, (width // 8, height // 8), interpolation=cv2.INTER_AREA
    )
    glow = np.zeros_like(small)
    for spread, share in ((1.2, 0.5), (4.0, 0.35), (18.0, 0.15)):
        sigma = max(0.4, spread * width / (544 * 8))
        glow = cv2.addWeighted(
            glow, 1, cv2.GaussianBlur(small, (0, 0), sigma), share, 0
        )
    veil = cv2.resize(
        _codes(strength * glow, white).astype(np.float32), (width, height)
    )
    # Display codes are close to square roots of incident energy.
    total = cv2.magnitude(
        codes.astype(np.float32).reshape(height, -1), veil.reshape(height, -1)
    )
    return cv2.convertScaleAbs(total).reshape(rgb.shape)


def _tone(gain: float, white: float, black: float) -> np.ndarray:
    light = np.maximum(0, _radiance(gain) - black) / (1 - black / white)
    return np.rint(_codes(light, white)).astype(np.uint8)


def _meter(
    rgb: np.ndarray, condition: Condition, balance: list, isp: dict
) -> dict:
    """Estimate final luminance before the crop and partly adapt to the view."""
    rng = np.random.default_rng([condition.seed, 4831])
    indoor = condition.venue == "convention-hall"
    target = float(np.clip(rng.normal(99 if indoor else 106, 10), 80, 119))
    white = rng.uniform(0.8, 1.4) if indoor else rng.uniform(0.95, 1.60)
    adaptation = rng.uniform(0.40, 0.70) if indoor else rng.uniform(0.68, 0.90)
    strength = rng.uniform(0.06, 0.30)
    black = rng.uniform(0.002, 0.009)
    if not indoor and condition.severity != "ordinary":
        # Preserve shadow detail on dark robots and headroom on sunlit paint.
        black = min(black, 0.005)
        white *= 2**0.5

    sample = rgb[::4, ::4].reshape(-1, 3)
    histogram = np.stack(
        [np.bincount(channel, minlength=256) for channel in sample.T], axis=1
    )
    low, high = np.log([0.12, 4])
    for _ in range(12):
        middle = (low + high) / 2
        codes = (
            _tone(float(np.exp(middle)), white, black)[:, None]
            * (1 / min(balance))
            * balance
        ).clip(0, 255)
        if isp:
            codes = 255 * ((codes / 255) ** isp["gamma"] * isp["gain"]).clip(
                0, 1
            )
        means = (histogram * codes).sum(axis=0) / len(sample)
        if means @ (0.2126, 0.7152, 0.0722) < target:
            low = middle
        else:
            high = middle
    gain = float(np.exp(adaptation * (low + high) / 2))
    return {
        "gain": gain,
        "white": white,
        "black": black,
        "adaptation": adaptation,
        "glare": strength,
        "target_mean": target,
    }


def _expose(rgb: np.ndarray, meter: dict) -> np.ndarray:
    gain, white = meter["gain"], meter["white"]
    codes = cv2.LUT(rgb, _tone(gain, white, meter["black"]))
    return _glare(rgb, codes, gain, white, meter["glare"])


def _kernel(length: float, angle: float) -> np.ndarray:
    """Bilinearly deposit a centred exposure path, including subpixel motion."""
    # Quarter-pixel steps keep thin stripes smooth even after sharpening.
    samples = max(25, int(np.ceil(length * 4)) + 1)
    radius = int(np.ceil(length / 2)) + 1
    kernel = np.zeros((2 * radius + 1,) * 2, np.float32)
    for step in np.linspace(-length / 2, length / 2, samples):
        x, y = radius + step * np.cos(angle), radius + step * np.sin(angle)
        i, j = int(x), int(y)
        dx, dy = x - i, y - j
        kernel[j : j + 2, i : i + 2] += np.outer([1 - dy, dy], [1 - dx, dx])
    return kernel / kernel.sum()


def _translate(
    rgb: np.ndarray,
    mask: np.ndarray,
    depth: np.ndarray,
    path: np.ndarray,
    *,
    rolling: bool,
) -> np.ndarray:
    """Translate a mid-exposure layer over an inpainted background."""
    length = float(np.hypot(*path))
    if length < 0.3 or not mask.any():
        return rgb
    kernel = _kernel(length, float(np.arctan2(path[1], path[0])))
    pad = int(np.ceil(length)) + 4
    y, x = np.nonzero(mask)
    region = np.s_[
        max(y.min() - pad, 0) : y.max() + pad + 1,
        max(x.min() - pad, 0) : x.max() + pad + 1,
    ]
    roi = rgb[region]
    zone = depth[region]
    selected = mask[region]
    alpha = selected.astype(np.float32)
    color = roi.astype(np.float32)

    def blur(values: np.ndarray) -> np.ndarray:
        # Reflection creates a second moving silhouette just outside the crop.
        return cv2.filter2D(values, -1, kernel, borderType=cv2.BORDER_REPLICATE)

    weight = blur(alpha)
    layer = blur(color * alpha[..., None])
    if rolling:
        # A rolling ball's print moves relative to its translating silhouette.
        smeared = layer / np.maximum(weight, 1e-6)[..., None]
        layer = blur(smeared * alpha[..., None])
    # Depth already measures the visible surface, including on a ball.
    surface = blur(np.where(selected, zone, 0).astype(np.float32))
    hole = cv2.dilate(selected.astype(np.uint8), np.ones((3, 3), np.uint8))
    background = cv2.inpaint(roi, hole, 3, cv2.INPAINT_TELEA).astype(np.float32)
    result = layer + (1 - weight[..., None]) * background
    front = ~selected & (
        (weight < 1e-6) | ((zone > 0) & (zone * weight < surface))
    )
    result[front] = color[front]
    output = rgb.copy()
    output[region] = np.rint(result).clip(0, 255).astype(np.uint8)
    return output


def _path(
    camera: Camera, point: Point, velocity: Point, ms: float
) -> np.ndarray:
    half = np.array(velocity) * ms / 2000
    pixels, z = camera.project(point + np.stack((-half, half)))
    if np.any(z <= 0) or not np.isfinite(pixels).all():
        return np.zeros(2)
    return pixels[1] - pixels[0]


def _moving(
    scene: Scene,
    camera: Camera,
    rgb: np.ndarray,
    depth: np.ndarray,
    ids: np.ndarray,
    parts: dict[int, Part],
    ms: float,
) -> tuple[np.ndarray, dict]:
    ball, foot = scene.ball, scene.foot_view
    lengths = {"ball_blur": 0.0, "foot_blur": 0.0}
    if ball is not None:
        path = _path(camera, ball.position, ball.velocity, ms)
        lengths["ball_blur"] = float(np.linalg.norm(path))
        lengths["ball_angle"] = float(np.arctan2(path[1], path[0]))
        targets = [i for i, p in parts.items() if p.name == "ball"]
        rgb = _translate(rgb, np.isin(ids, targets), depth, path, rolling=True)
    if (
        foot
        and foot.accepted
        and foot.link
        and foot.center_m
        and foot.velocity_mps
    ):
        # Coverage tracks the ankle joint. Only the foot mesh is translated.
        foot_link = foot.link.lower().split("_")[0] + "_foot_link"
        path = _path(camera, foot.center_m, foot.velocity_mps, ms)
        lengths["foot_blur"] = float(np.linalg.norm(path))
        targets = [
            i
            for i, p in parts.items()
            if p.name == foot.robot_id and p.link == foot_link
        ]
        rgb = _translate(rgb, np.isin(ids, targets), depth, path, rolling=False)
    return rgb, lengths


# Effective shutter times at 5-percentile intervals across 8,234 K1 frames.
# Divide blur along head motion by angular speed and focal length, then
# cap at 80 ms. Impacts can escape the gyro's 40 ms averaging window.
# fmt: off
HEAD_MS = (
    0, 0, 0, 0, 0, 0, 2.1,
    4.1, 5.8, 7.6, 9.2, 10.9, 12.9, 15.3,
    17.5, 20.9, 25.3, 32.8, 41.4, 57.3, 80,
)
# fmt: on


def optics(scene: Scene, camera: Camera) -> tuple[dict, float]:
    pose = scene.camera
    rng = np.random.default_rng([pose.sensor_seed, 4821])
    # Both views use the same lens blur relative to picture width.
    footprint = camera.width / 1280
    # The middle draw is read noise, supplied separately by the ISP.
    blur, noise, vignette = rng.uniform([0.35, 0.5, 0.02], [0.7, 1.1, 0.05])
    if pose.motion_index < 0:
        length = rng.uniform(0.6, 1.5) * footprint if rng.random() < 0.2 else 0
        angle = rng.uniform(0, np.pi)
    else:
        length, angle = _head_motion(scene, camera)
    return {
        "blur_sigma_px": blur * footprint,
        "vignette": vignette,
        "motion_length_px": length,
        "motion_angle": angle,
    }, float(noise)


def _head_motion(scene: Scene, camera: Camera) -> tuple[float, float]:
    pose = scene.camera
    pitch, yaw = observer.motion(pose.motion_index)
    rng = np.random.default_rng([pose.sensor_seed, 209])
    quantiles = np.linspace(0, 100, len(HEAD_MS))
    # Redraw the effective duration of extreme turns. Clamping would
    # concentrate them all at the limit. Test the angle before projection.
    while True:
        ms = np.interp(rng.uniform(0, 100), quantiles, HEAD_MS)
        sweep = np.hypot(yaw, pitch) * ms / 1000
        if sweep <= 7 / 216:
            break
    return float(sweep * camera.intrinsics[0, 0]), float(np.arctan2(pitch, yaw))


def check_buffers(
    camera: Camera,
    scale: int,
    rgb: np.ndarray,
    depth: np.ndarray,
    ids: np.ndarray,
) -> None:
    native = render_camera(camera, scale)
    if rgb.shape != (native.height, native.width, 3) or rgb.dtype != np.uint8:
        message = "Expected padded 8-bit RGB from the native camera"
        raise ValueError(message)
    if depth.shape != (camera.height, camera.width) or ids.shape != depth.shape:
        message = "Depth and part IDs must match the output projection"
        raise ValueError(message)


def crop(camera: Camera, scale: int, metered: np.ndarray) -> np.ndarray:
    x, y = sample_map(camera, scale, high=True)
    crop = cv2.remap(metered, x, y, cv2.INTER_LINEAR)
    return cv2.resize(
        crop, (camera.width, camera.height), interpolation=cv2.INTER_AREA
    )


def motion(
    scene: Scene,
    camera: Camera,
    image: np.ndarray,
    depth: np.ndarray,
    ids: np.ndarray,
    parts: dict[int, Part],
) -> tuple[np.ndarray, dict, float]:
    seed = scene.camera.sensor_seed
    ms = (
        np.random.default_rng([seed, 205]).uniform(4, 16)
        if scene.camera.motion_index >= 0
        else 8.0
    )
    image, lengths = _moving(scene, camera, image, depth, ids, parts, ms)
    return image, lengths, ms


def sweep(image: np.ndarray, optics: dict) -> np.ndarray:
    if length := optics["motion_length_px"]:
        image = cv2.filter2D(image, -1, _kernel(length, optics["motion_angle"]))
    return image


def vignette(x: np.ndarray, optics: dict) -> None:
    height, width = x.shape[:2]
    v, u = np.ogrid[-1 : 1 : height * 1j, -1 : 1 : width * 1j]
    x *= (1 - optics["vignette"] * (u * u + v * v) / 2)[..., None]


def sharpening(optics: dict) -> float:
    # Beyond a few pixels of motion an unsharp mask turns the two ends of
    # a stripe exposure into parallel lines. Taper gain beyond three pixels.
    return 3 / max(3, optics["motion_length_px"])


@cache
def _lens_maps() -> tuple:
    """Map the large view onto the native sensor and back, in pixel centres."""
    calibration = json.loads((DATA / "x5.json").read_bytes())
    native, wide = calibration["native"], calibration["modes"]["high"]
    k = np.reshape(native["left_k"], (3, 3))
    d = np.array(native["left_d"])
    p = np.reshape(wide["left_p"], (3, 4))[:, :3]
    w, h = wide["width"], wide["height"]
    straight = cv2.initUndistortRectifyMap(k, d, None, p, (w, h), cv2.CV_16SC2)
    # Invert the smooth distortion on a four-pixel grid. The default five
    # iterations leave a visible displacement at the corners.
    xy = np.indices((h // 4, w // 4), dtype=np.float32)[::-1]
    points = (4 * xy + 1.5).transpose(1, 2, 0).copy()
    criteria = (cv2.TERM_CRITERIA_COUNT, 40, 0)
    raw = cv2.undistortPoints(
        points.reshape(-1, 1, 2), k, d, P=p, criteria=criteria
    )
    bent = cv2.resize(raw.reshape(points.shape), (w, h))
    return cv2.convertMaps(bent[..., 0], bent[..., 1], cv2.CV_16SC2), straight


def lens(rgb: np.ndarray, *, rectify: bool = False) -> np.ndarray:
    """Keep the small driver view intact. Resample only large-view colour."""
    if rgb.shape[:2] != (1088, 1280):
        return rgb
    bent, straight = _lens_maps()
    xy, weights = straight if rectify else bent
    return cv2.remap(
        rgb, xy, weights, cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE
    )


def _process(rgb: np.ndarray, optics: dict, isp: dict, seed: int) -> np.ndarray:
    image = rgb.astype(np.float32)
    sigma = optics["blur_sigma_px"]
    wide = image.shape[:2] == (1088, 1280)
    if not wide:
        image = cv2.GaussianBlur(image, (0, 0), sigma)
    image = sweep(image, optics)
    if wide:
        # Sweep in pinhole pixels, then apply blur and grain on the sensor.
        image = cv2.GaussianBlur(lens(image), (0, 0), sigma)
    x = np.clip(
        np.power((image / 255).clip(0, 1), isp["gamma"]) * isp["gain"], 0, 1
    )
    # Compress bright greens after integrating the optical footprint.
    r, g, b = cv2.split(x)
    green = np.maximum(g - np.maximum(r, b), 0)
    x[..., 0] += 0.65 * np.clip(b + 0.55 * (g - b) - r, 0, green)
    x[..., 1] -= green * (0.10 + 0.40 * np.clip((g - 0.4) / 0.4, 0, 1))
    weights = np.array([0.299, 0.587, 0.114], np.float32)
    luma = (x @ weights)[..., None]
    x = (luma + isp["saturation"] * (x - luma)) * 255
    x = cv2.bilateralFilter(
        x, 5, isp["denoise_strength"], isp["denoise_sigma_px"]
    )
    luma = x @ weights
    detail = luma - cv2.GaussianBlur(luma, (0, 0), isp["sharpen_sigma_px"])
    x += isp["sharpen"] * sharpening(optics) * detail[..., None]
    vignette(x, optics)
    sigma = np.sqrt(
        isp["noise_sigma"] ** 2 + isp["shot_noise"] * np.maximum(x, 0)
    )
    rng = np.random.default_rng(seed + 4821)
    x += rng.normal(0, sigma, x.shape).astype(np.float32)
    pixels = np.rint(x).clip(0, 255).astype(np.uint8)
    if isp["output"] == "nv12":
        # Planar and interleaved 4:2:0 differ only in chroma storage order.
        yuv = cv2.cvtColor(pixels, cv2.COLOR_RGB2YUV_I420)
        return lens(cv2.cvtColor(yuv, cv2.COLOR_YUV2RGB_I420), rectify=True)
    ok, encoded = cv2.imencode(
        ".jpg",
        cv2.cvtColor(pixels, cv2.COLOR_RGB2BGR),
        [cv2.IMWRITE_JPEG_QUALITY, isp["jpeg_quality"]],
    )
    decoded = cv2.imdecode(encoded, cv2.IMREAD_COLOR) if ok else None
    if decoded is None:
        message = "Camera JPEG round trip failed"
        raise ValueError(message)
    return lens(cv2.cvtColor(decoded, cv2.COLOR_BGR2RGB), rectify=True)


def develop(
    scene: Scene,
    camera: Camera,
    scale: int,
    rgb: np.ndarray,
    depth: np.ndarray,
    ids: np.ndarray,
    parts: dict[int, Part],
) -> tuple[np.ndarray, dict]:
    """Meter the native buffer, develop RGB with sharp mid-exposure labels."""
    check_buffers(camera, scale, rgb, depth, ids)
    condition = scene.frame.condition
    small = observer.camera(scene.camera, *VIEWS[0][:2])
    isp = _response(condition, camera.width / 544)
    balance = _balance(condition)
    meter = _meter(rgb, condition, balance, isp)
    metered = _expose(rgb, meter)
    image = crop(camera, scale, metered)
    seed = scene.camera.sensor_seed
    image, lengths, ms = motion(scene, camera, image, depth, ids, parts)
    exposure = 1 / min(balance)
    table = np.arange(256, dtype=float)[:, None] * exposure * balance
    image = cv2.LUT(
        image, table.clip(0, 255).astype(np.uint8).reshape(256, 1, 3)
    )
    settings = {}
    if isp:
        settings, _ = optics(scene, camera)
        image = _process(image, settings, isp, seed)
    else:
        image = lens(lens(image), rectify=True)
    return image, {
        "meter": meter,
        "exposure": exposure,
        "white_balance": balance,
        "exposure_ms": ms,
        "isp": isp,
        "optics": settings,
        "focal_544": float(small.intrinsics[0, 0]),
        **lengths,
    }
