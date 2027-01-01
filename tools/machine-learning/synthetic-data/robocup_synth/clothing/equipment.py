"""Print team bibs on fitted cuts and scuff match balls."""

from pathlib import Path

import numpy as np
from PIL import Image, ImageChops, ImageDraw, ImageFont

from .. import gltf

COLORS = {
    "navy": (25, 35, 92),
    "cyan": (20, 155, 210),
    "red": (200, 28, 44),
    "yellow": (240, 210, 30),
    "green": (25, 145, 65),
    "purple": (130, 50, 170),
    "orange": (240, 110, 25),
    "white": (225, 225, 215),
}
DESIGNS = ("plain", "panel", "band", "sides")


def _print(color: str, design: str, number: int) -> Image.Image:
    base = COLORS[color]
    ink = (
        (18, 23, 30)
        if color in {"yellow", "white", "orange"}
        else (240, 240, 230)
    )
    shade = tuple(int(c * 0.69) for c in base)
    # Both sides have identical trim. Add the crest and numbers after tiling.
    panel = Image.new("RGB", (512, 512), base)
    draw = ImageDraw.Draw(panel)
    draw.rectangle((0, 493, 511, 511), shade)
    for x in range(0, 506, 10):
        draw.line((x, 498, x + 5, 498), base, 2)
    if design == "panel":
        for y in (141, 393):
            draw.rectangle((78, y, 434, y + 27), ink)
            draw.text(
                (256, y + 13),
                "R O B O T I C S",
                base,
                ImageFont.load_default(size=20),
                anchor="mm",
            )
    elif design == "band":
        draw.rectangle((5, 115, 506, 130), shade)
        draw.rectangle((5, 135, 506, 141), ink)
    elif design == "sides":
        for sign in (-1, 1):
            edge = 256 + sign * 254
            draw.polygon(
                [
                    (edge, 24),
                    (edge - sign * 34, 240),
                    (edge - sign * 62, 493),
                    (edge, 493),
                ],
                shade,
            )

    image = Image.new("RGB", (1024, 512))
    image.paste(panel)
    image.paste(panel, (512, 0))
    draw = ImageDraw.Draw(image)
    draw.polygon(
        [(356, 67), (408, 67), (405, 106), (382, 121), (359, 106)], ink
    )
    draw.polygon([(366, 95), (382, 76), (398, 95), (382, 88)], base)
    front = (135, 202, 105) if design == "plain" else (256, 280, 228)
    for x, y, size in (front, (768, 280, 244)):
        font = ImageFont.load_default(size=210 if design == "panel" else size)
        draw.text((x, y), str(number), ink, font, anchor="mm", stroke_width=3)
    y, x = np.ogrid[:512, :1024]
    weave = 1 + 0.018 * np.cos(x * np.pi) * np.cos(y * np.pi / 2)
    return Image.fromarray(
        (np.asarray(image) * weave[..., None]).clip(0, 255).astype(np.uint8)
    )


def jersey(cut: Path, color: str, design: str, number: int) -> gltf.Primitive:
    if design not in DESIGNS or not 1 <= number <= 99:
        raise ValueError((design, number))
    [part] = gltf.parts(cut).values()
    part.dye(_print(color, design, number))
    return part


def match_ball(path: Path, wear: float, seed: int) -> list[gltf.Primitive]:
    """Apply scuffs to each panel without flattening multi-material balls."""
    parts = list(gltf.parts(path).values())
    rng = np.random.default_rng([seed, 7201])
    for part in parts:
        pbr = part.pbr
        base = (
            pbr.get("roughnessFactor", 1)
            if "metallicRoughnessTexture" in pbr
            else rng.uniform(0.36, 0.48)
        )
        pbr["roughnessFactor"] = min(0.8, base) + wear
        if wear and "baseColorTexture" in pbr:
            color = part.color().convert("RGB")
            part.dye(_scuff(color, rng, wear))
    return parts


def _scuff(
    color: Image.Image, rng: np.random.Generator, wear: float
) -> Image.Image:
    def noise(side: int) -> Image.Image:
        grain = rng.integers(0, 256, (side, side), dtype=np.uint8)
        return Image.fromarray(grain).resize(
            color.size, Image.Resampling.BICUBIC
        )

    rub = ImageChops.multiply(noise(24), noise(384))
    mask = rub.point(lambda value: max(0, value - 64) * 3 * wear)
    color.paste((126, 117, 99), (0, 0, *color.size), mask)
    return color
