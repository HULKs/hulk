"""Paint the UV islands of the authored clothes in sRGB, with V up."""

import numpy as np
from PIL import Image, ImageDraw, ImageFont

HAIR = {
    "black": "28211d",
    "brown": "35241a",
    "blond": "8c6c44",
    "red": "6e3219",
    "grey": "8d8a85",
}


def tone(code: str) -> np.ndarray:
    return np.array(list(bytes.fromhex(code))) / 255


def grid(size: int) -> tuple[np.ndarray, np.ndarray]:
    axis = (np.arange(size, dtype=np.float32) + 0.5) / size
    return np.meshgrid(axis, 1 - axis)


def grain(
    rng: np.random.Generator, size: int, vertical: float, horizontal: float
) -> np.ndarray:
    """Periodic Gaussian noise, normalized to unit standard deviation."""
    noise = rng.standard_normal((size, size)).astype(np.float32)
    y = np.fft.fftfreq(size)[:, None] * vertical
    x = np.fft.rfftfreq(size) * horizontal
    kernel = np.exp(-2 * np.pi**2 * (x * x + y * y))
    blurred = np.fft.irfft2(np.fft.rfft2(noise) * kernel)
    return blurred / blurred.std()


def band(axis: np.ndarray, center: float, radius: float) -> np.ndarray:
    return np.clip((radius - np.abs(axis - center)) * 400, 0, 1)


def dye(pixels: np.ndarray, mask: np.ndarray, color: np.ndarray) -> None:
    """Overprint colour, retaining the underlying weave."""
    light = pixels.mean(axis=2, keepdims=True)
    ink = color.astype(np.float32) * np.clip(
        light / max(float(light.mean()), 0.001), 0.85, 1.15
    )
    pixels += mask.clip(0, 1).astype(np.float32)[..., None] * (ink - pixels)


def fabric(rng: np.random.Generator, look: dict, size: int) -> np.ndarray:
    shade = (
        1
        + 0.035 * grain(rng, size, 60, 40)
        + 0.03 * grain(rng, size, 1, 1)
        + look.get("heather", 0) * grain(rng, size, 0.8, 3)
    )
    base = tone(look["color"]).astype(np.float32)
    return (base * shade[..., None] + 0.012).astype(np.float32)


def lettering(text: str, width: float, size: int) -> np.ndarray:
    """Mirror the lettering because U decreases to the viewer's right."""
    font = ImageFont.load_default(
        size=int(width * size / max(len(text), 3) * 1.7)
    )
    _, _, right, bottom = font.getbbox(text)
    image = Image.new("L", (int(right) + 4, int(bottom) + 4))
    ImageDraw.Draw(image).text((2, 2), text, 255, font)
    scale = width * size / image.width
    shape = (int(width * size), int(image.height * scale * 1.05))
    return np.asarray(image.resize(shape), np.float32)[:, ::-1] / 255


def emblem(rng: np.random.Generator, size: int) -> np.ndarray:
    axis = np.linspace(-1, 1, size)
    x, y = np.meshgrid(axis, axis)
    radius = np.hypot(x, y)
    phase = rng.integers(3, 9) * np.arctan2(y, x) + rng.uniform(0, 6)
    mask = radius < 0.68 + 0.25 * np.cos(phase) * rng.uniform(0.1, 1)
    mask ^= np.abs(radius - 0.45) < 0.08 * rng.integers(0, 2)
    return (mask & (radius >= rng.choice([0, 0.25]))).astype(np.float32)


def print_shirt(
    rng: np.random.Generator, pixels: np.ndarray, look: dict
) -> None:
    size = len(pixels)
    ink = tone("22252a" if "vest" in look else look["accent"]).astype(
        np.float32
    )

    def stamp(mask: np.ndarray, u: float, v: float) -> None:
        # Back lettering crosses the U seam.
        h, w = mask.shape
        y = int((1 - v) * size) - h // 2
        cols = np.arange(w) + int(u * size) - w // 2
        index = np.ix_(np.arange(y, y + h), cols % size)
        share = 0.92 * mask[..., None]
        pixels[index] = pixels[index] * (1 - share) + share * ink

    if "back" in look:
        stamp(lettering(look["back"], 0.24, size), 0, 0.84)
    match look.get("chest"):
        case "emblem":
            stamp(emblem(rng, int(0.055 * size)), 0.575, 0.83)
        case "large":
            stamp(emblem(rng, int(0.17 * size)), 0.5, 0.79)
            stamp(lettering(look["word"], 0.17, size), 0.5, 0.685)
        case "word":
            stamp(lettering(look["word"], 0.21, size), 0.5, 0.79)


def shirt(
    rng: np.random.Generator, style: str, look: dict, size: int
) -> np.ndarray:
    pixels = fabric(rng, look, size)
    u, v = grid(size)
    torso = v > 0.37
    h = (v - 0.4) / 0.6
    accent = tone(look["accent"])
    if "stripes" in look:
        around = np.where(torso, h, u) * 13 % 1
        dye(
            pixels, (np.abs(around - 0.5) < 0.17) & (~torso | (h < 0.8)), accent
        )
    if "sides" in look:
        dye(pixels, torso & (np.abs(np.abs(u - 0.5) - 0.25) < 0.045), accent)
        dye(pixels, ~torso * band(v, 0.175, 0.012), accent)
    if "vest" in look:
        vest = torso & (h < 0.965)
        dye(pixels, vest, tone(look["vest"]))
        for level in (0.22, 0.46):
            dye(pixels, torso * band(h, level, 0.036), tone("c9cbc6"))
        for side in (0.38, 0.62, 0.12, 0.88):
            dye(
                pixels, vest * (h > 0.46) * band(u, side, 0.018), tone("c9cbc6")
            )
        dye(pixels, vest * band(u, 0.5, 0.004), tone("30302c"))
    print_shirt(rng, pixels, look)
    dark = tone(look["color"]) * 0.72
    dye(pixels, torso * band(h, 0.028, 0.0022) * 0.7, dark)
    if style == "hoodie":
        dye(pixels, torso * (h < 0.07) * 0.35, dark)
        # Outline the pocket and add ribbed cuffs and drawstrings.
        edge = np.abs(u - 0.5) + 0.22 * np.clip(h - 0.2, 0, 1)
        outer = (edge < 0.12) & (h > 0.10) & (h < 0.36)
        inner = (edge < 0.114) & (h > 0.107) & (h < 0.353)
        dye(pixels, (outer & ~inner) * 0.85, dark)
        dye(pixels, (~torso & (u > 0.86)) * 0.35, dark)
        for side in (0.478, 0.522):
            dye(pixels, band(u, side, 0.0022) * (h > 0.70) * (h < 0.90), accent)
    if style == "polo":
        dye(pixels, (h > 0.955) * 0.8, accent)
        placket = band(u, 0.5, 0.016) - band(u, 0.5, 0.0135)
        dye(pixels, placket * (h > 0.72), dark)
        for level in (0.77, 0.83, 0.89):
            spot = ((u - 0.5) * 1.05) ** 2 + ((h - level) * 0.6) ** 2
            dye(pixels, spot < 0.004**2 * 1.5, tone("d8d6cc"))
    return pixels.clip(0, 1)


def trousers(
    rng: np.random.Generator, style: str, look: dict, size: int
) -> np.ndarray:
    pixels = fabric(rng, look, size)
    u, v = grid(size)
    dark = tone(look["color"]) * 0.62
    thread = dark
    if "denim" in look:
        front = np.exp(-(((u - 0.5) / 0.13) ** 2) - ((v - 0.66) / 0.2) ** 2)
        back = np.exp(
            -((np.minimum(u, 1 - u) / 0.12) ** 2) - ((v - 0.78) / 0.15) ** 2
        )
        slub = grain(rng, size, 14, 0.6)
        fade = look["denim"] * (front + 0.6 * back) * (1 + 0.15 * slub)
        pixels *= (1 + 0.07 * slub)[..., None]
        pixels += fade.clip(0, 1)[..., None] * (
            np.array([0.62, 0.70, 0.78], np.float32) - pixels
        )
        thread = tone("9a7a48")
    distance = np.minimum(np.abs(u - 0.75), np.abs(u - 0.25))
    dye(pixels, np.clip((0.004 - distance) * 700, 0, 1) * 0.75, dark)
    if "denim" in look:
        dye(pixels, band(u, 0.763, 0.0012) * 0.5, thread)
    dye(pixels, band(v, 0.026, 0.0018) * 0.8, thread)
    if "stripe" in look:
        dye(pixels, band(u, 0.75, 0.020), tone(look["stripe"]))
    if "cargo" in look:
        flap = band(u, 0.74, 0.115) * band(v, 0.60, 0.085)
        inner = band(u, 0.74, 0.111) * band(v, 0.60, 0.081)
        lid = band(u, 0.74, 0.115) * band(v, 0.652, 0.0025)
        dye(pixels, np.clip(flap - inner + lid, 0, 1) * 0.85, dark)
    slant = np.abs((u - 0.60) - (0.96 - v) * 0.85)
    dye(
        pixels,
        np.clip((0.005 - slant) * 500, 0, 1) * (v > 0.83) * (v < 0.97) * 0.8,
        dark,
    )
    patch = band(u, 0.93, 0.062) * band(v, 0.865, 0.052)
    inner = band(u, 0.93, 0.058) * band(v, 0.865, 0.048)
    dye(pixels, (patch - inner) * 0.7, thread)
    if style == "jogger":
        dye(pixels, (v < 0.05) * (0.35 + 0.25 * np.sin(u * 500)), dark)
    dust = np.clip(0.1 - v, 0, 1) * 1.6 * (1 + 0.4 * grain(rng, size, 9, 14))
    pixels += dust.clip(0, 0.25)[..., None] * (0.45 - pixels) * 0.5
    return pixels.clip(0, 1)


def hair(rng: np.random.Generator, color: str) -> np.ndarray:
    """Combine fine strands, locks and broader, distant highlights."""
    size = 512
    fine = grain(rng, size, 90, 0.8)
    locks = grain(rng, size, 70, 7)
    depth = 0.38 if color == "black" else 0.08
    shade = 1 + 0.13 * fine + 0.13 * locks + depth * grain(rng, size, 160, 14)
    pixels = (
        tone(HAIR[color]).astype(np.float32) * shade.clip(0.35, 2.6)[..., None]
    )
    if color == "grey":
        pixels *= (1 - 0.25 * (locks > 0.7))[..., None]
    return pixels.clip(0, 1)


def skin(image: Image.Image) -> np.ndarray:
    """Reduce oversaturation, especially on the legs at low V."""
    rgb = np.asarray(image.convert("RGB"), np.float32) / 255
    mean = rgb.mean(axis=(0, 1))
    excess = 1.7 * (1 - float(mean.min() / max(mean.max(), 1e-6)) - 0.36)
    v = 1 - (np.arange(len(rgb), dtype=np.float32) + 0.5) / len(rgb)
    legs = 0.26 * np.clip((0.4 - v) / 0.08, 0, 1)
    amount = np.maximum(legs, np.clip(excess, 0, 0.4))[:, None, None]
    grey = 1.08 * rgb.mean(axis=2, keepdims=True)
    return (rgb + amount * (grey - rgb)).clip(0, 1)


def sock(rng: np.random.Generator, look: dict) -> np.ndarray:
    size = 128
    u, v = grid(size)
    ribs = 0.07 * np.sin(u * 2 * np.pi * 14)
    shade = 1 + ribs + 0.03 * grain(rng, size, 1, 1)
    pixels = tone(look["color"]).astype(np.float32) * shade[..., None]
    if "band" in look:
        for level in (0.46, 0.54):
            dye(pixels, band(v, level, 0.022), tone(look["band"]))
    return pixels.clip(0, 1)


def gear(strap: str) -> np.ndarray:
    colors = [tone(c) for c in (strap, "b9bab6", "15161a", "8f9296")]
    return np.repeat(
        np.tile(np.asarray(colors, np.float32), (16, 1, 1)), 16, axis=1
    )
