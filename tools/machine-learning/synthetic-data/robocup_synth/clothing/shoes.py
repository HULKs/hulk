"""Paint the upper, sole and four accessory cells of the shoe UV map."""

import numpy as np

from .paint import band, dye, grain, grid, tone


def _mark(kind: str, x: np.ndarray, y: np.ndarray) -> np.ndarray:
    lean = x + 0.16 * (y - 0.4)
    if kind == "wave":
        middle = 0.36 + 0.20 * np.sin((x - 0.12) * 17)
        width = 0.07 * np.clip((0.42 - x) / 0.2, 0, 1)
        return np.minimum(width - np.abs(y - middle), x - 0.13)
    if kind == "bars":
        shape = 0.012 - np.minimum(np.abs(lean - 0.235), np.abs(lean - 0.285))
    elif kind == "bar":
        shape = 0.026 - np.abs(lean - 0.27)
    elif kind == "arrow":
        shape = 0.017 - np.abs(x + np.abs(y - 0.42) * 0.22 - 0.30)
    else:
        shape = np.minimum(x - 0.15, 0.40 - x - 0.2 * y)
    return np.minimum(shape, np.minimum(y - 0.06, 0.8 - y))


def _panels(style: str, x: np.ndarray, y: np.ndarray) -> list[np.ndarray]:
    """Signed distances for the heel counter, eyestay and toe guard."""
    if style in {"knit", "sock"}:
        return []
    panels = [
        0.115 + 0.05 * np.cos(y * 3) - x,
        y - 0.80 - 0.3 * np.abs(x - 0.36) ** 1.2,
    ]
    if style in {"runner", "trainer", "boot"}:
        panels.append(x - 0.44 + 0.12 - 0.55 * y)
    if style in {"court", "canvas"}:
        panels.append(0.30 - y + 2.2 * np.clip(x - 0.44, -0.04, 1))
    return panels


def _sole(
    rng: np.random.Generator, look: dict, u: np.ndarray, v: np.ndarray
) -> np.ndarray:
    height = (v - 0.285) / 0.13
    pixels = np.full((*u.shape, 3), tone(look["sole"]), np.float32)
    dye(pixels, height < 0.18, tone(look["tread"]))
    if "line" in look:
        dye(pixels, band(height, 0.62, 0.07), tone(look["line"]))
    ridges = band((u * 90) % 1, 0.5, 0.12) * (height < 0.5)
    pixels *= (1 - 0.16 * ridges)[..., None]
    grime = np.clip(0.45 + 0.4 * grain(rng, len(u), 4, 12), 0, 1)
    dirt = np.clip(0.55 - 0.45 * height, 0, 1) * grime
    dust = np.array([0.36, 0.33, 0.28], np.float32)
    pixels += (0.45 * look["dirt"] * dirt)[..., None] * (dust - pixels)
    return pixels


def shoe(
    rng: np.random.Generator, style: str, look: dict, size: int
) -> np.ndarray:
    u, v = grid(size)
    pixels = np.full((size, size, 3), tone(look["upper"]), np.float32)
    upper = v > 0.435
    # Draw once for both sides, heel to toe.
    x = np.where(u < 0.555, u, 1.11 - u)
    y = (v - 0.46) / 0.53
    if style in {"runner", "knit", "trainer"}:
        holes = np.sin(u * 2 * np.pi * 110) * np.sin(y * 2 * np.pi * 42)
        pixels *= (1 - 0.22 * (upper & (holes > 0.35)))[..., None]
    elif style in {"leather", "boot"}:
        pixels *= (1 + 0.05 * grain(rng, size, 5, 5))[..., None]
    else:
        pixels *= (1 + 0.035 * grain(rng, size, 1.2, 1.2))[..., None]
    panel = tone(look["panel"])
    seam = np.zeros_like(u)
    for field in _panels(style, x, y):
        dye(pixels, upper * np.clip(field * 300, 0, 1), panel)
        for offset, scale, opacity in ((0, 260, 1), (0.012, 420, 0.5)):
            edge = np.clip(1 - np.abs(field - offset) * scale, 0, 1)
            seam = np.maximum(seam, opacity * upper * edge)
    if style == "court":
        spot = ((x * 60) % 1 - 0.5) ** 2 + ((y * 18) % 1 - 0.5) ** 2
        toe = upper & (x > 0.47) & (y > 0.42) & (y < 0.72)
        pixels *= (1 - 0.6 * (toe & (spot < 0.05)))[..., None]
    if "side" in look:
        mark = _mark(look["side"], x, y)
        dye(pixels, upper * np.clip(mark * 260, 0, 1), tone(look["mark"]))
    if style == "sock":
        pixels *= (1 + 0.05 * np.sin(u * 2 * np.pi * 90))[..., None]
        dye(pixels, upper * (x > 0.475) * 0.8, panel)
        dye(pixels, upper * (x < 0.1) * (y < 0.4) * 0.8, panel)
    else:
        dye(pixels, seam * 0.75, panel * 0.45)
    pixels *= (1 - 0.35 * upper * np.clip(1 - y / 0.1, 0, 1) ** 2)[..., None]
    wall = (v > 0.27) & ~upper
    pixels[wall] = _sole(rng, look, u, v)[wall]
    for i, name in enumerate(("laces", "tongue", "lining", "tread")):
        cell = (v <= 0.265) & (u >= i / 4) & (u < (i + 1) / 4)
        pixels[cell] = tone(look[name])
        pixels[cell] *= 1 + 0.05 * rng.standard_normal((int(cell.sum()), 1))
    if style == "canvas":
        eyelets = band(y, 0.92, 0.02) * (np.abs((x * 28) % 1 - 0.5) < 0.16)
        dye(pixels, upper * eyelets * (x > 0.25), tone("c8c8c4"))
    return pixels.clip(0, 1)
