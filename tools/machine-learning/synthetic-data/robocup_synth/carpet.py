"""Seeded turf texture coordinates, paint coverage and PBR map export."""

from collections.abc import Callable
from dataclasses import dataclass, field, replace
from zipfile import ZipFile

import cv2
import numpy as np

from .assets import Asset
from .fields import FIELDS, Field
from .records import Condition
from .scene.schedule import TURF


@dataclass
class Canvas:
    """A strip in an atlas. Coordinates and noise refer to the full extent."""

    bounds: np.ndarray
    size: tuple[int, int]
    seed: int
    first: int = 0
    last: int = 0
    grids: dict = field(default_factory=dict, repr=False)

    def __post_init__(self) -> None:
        self.last = self.last or self.size[1]
        self.shape = self.last - self.first, self.size[0]
        self.ppm = self.size[0] / (self.bounds[1, 0] - self.bounds[0, 0])
        self.rows = np.arange(self.first, self.last)
        self.x = self.bounds[0, 0] + (np.arange(self.size[0]) + 0.5) / self.ppm
        self.y = self.bounds[1, 1] - (self.rows + 0.5) / self.ppm

    def window(self, first: int, last: int) -> "Canvas":
        return replace(self, first=first, last=last)

    def pixels(self, points: np.ndarray) -> np.ndarray:
        """OpenCV paths use sixteenths of a pixel with Y pointing down."""
        uv = (points - self.bounds[0]) * self.ppm
        uv[..., 1] = self.size[1] - uv[..., 1]
        return np.rint((uv - 0.5) * 16).astype(np.int32)

    def spots(self, places: list) -> np.ndarray:
        result = np.zeros(self.shape, np.float32)
        for x, y, radius in places:
            col = np.exp(-(((self.y - y) / radius) ** 2)).astype(np.float32)
            if col.max() > 1e-3:
                row = np.exp(-(((self.x - x) / radius) ** 2)).astype(np.float32)
                np.maximum(result, col[:, None] * row, out=result)
        return result

    def noise(
        self,
        wavelength: float,
        stream: int,
        *,
        stretch: float = 1,
        heading: float = 0,
    ) -> np.ndarray:
        """Interpolate a rotated grid. Only fine detail repeats."""
        key = wavelength, stream, stretch, heading
        if key not in self.grids:
            rng = np.random.default_rng([self.seed, 7132, stream])
            c, s = np.cos(heading), np.sin(heading)
            turn = np.array([[c / stretch, -s / stretch], [s, c]]) / (
                wavelength / 2 * self.ppm
            )
            reach = np.abs(turn) @ self.size
            shape = np.minimum(np.ceil(reach) + 8, 768).astype(int)[::-1]
            grid = rng.standard_normal(tuple(shape), dtype=np.float32)
            offset = 2 + rng.random(2) - np.minimum(turn, 0) @ self.size
            self.grids[key] = grid, turn, offset
        grid, turn, offset = self.grids[key]
        matrix = np.column_stack((turn, offset + turn[:, 1] * self.first))
        return 1.35 * cv2.warpAffine(
            grid,
            matrix,
            self.shape[::-1],
            flags=cv2.INTER_CUBIC | cv2.WARP_INVERSE_MAP,
            borderMode=cv2.BORDER_WRAP,
        )


class TileLayer:
    """Blend two displaced copies of a zero-mean tile at constant contrast."""

    def __init__(self, tile: np.ndarray, canvas: Canvas, meters: float) -> None:
        n = round(meters * canvas.ppm)
        self.patch = 0.73 * meters
        # Area interpolation supports at most four channels per pass.
        self.tile = np.dstack(
            [
                cv2.resize(group, (n, n), interpolation=cv2.INTER_AREA)
                for group in np.split(tile, 2, axis=2)
            ]
        )
        rng = np.random.default_rng([canvas.seed, 7133])
        self.shifts = rng.integers(0, n, (2, 2))

    def __call__(self, canvas: Canvas) -> np.ndarray:
        weight = np.clip(canvas.noise(self.patch, 100) * 1.5 + 0.5, 0, 1)
        weight /= np.sqrt(weight**2 + (1 - weight) ** 2)
        n = len(self.tile)
        x = np.arange(canvas.size[0])
        a, b = (
            self.tile[(canvas.rows[:, None] + i) % n, (x + j) % n]
            for i, j in self.shifts
        )
        return a * weight[..., None] + b * np.sqrt(1 - weight**2)[..., None]


@dataclass
class Surface:
    color: np.ndarray
    slope: np.ndarray
    roughness: np.ndarray
    metalness: np.ndarray
    detail: np.ndarray
    wear: np.ndarray
    debris: np.ndarray

    def encode(self) -> tuple[np.ndarray, ...]:
        """RGB, tangent normal and ambient occlusion/roughness/metalness."""
        length = np.sqrt(1 + (self.slope**2).sum(axis=2))
        normal = np.dstack((self.slope / length[..., None], 1 / length))
        arm = np.dstack((np.ones_like(length), self.roughness, self.metalness))
        return (
            cv2.convertScaleAbs(self.color.clip(0, 255)),
            cv2.convertScaleAbs(normal * 127.5 + 127.5),
            cv2.convertScaleAbs(arm * 255),
        )


@dataclass(frozen=True)
class Paint:
    body: float
    edge: float
    ragged: float
    overspray: float
    uneven: float
    grain: float
    white: np.ndarray
    scuffed: float

    @classmethod
    def sample(
        cls,
        seed: int,
        material: str,
        fade: float,
        field: Field,
        *,
        thin_spray: bool = False,
    ) -> "Paint":
        rng = np.random.default_rng([seed, 7137])
        white = rng.normal((226, 227, 218), 4).astype(np.float32)
        ragged = (0.002, 0.004)
        if material == "carpet_fibers":
            return cls(
                1.4,
                0.0015,
                rng.uniform(*ragged),
                0,
                0.05,
                rng.uniform(0.12, 0.20),
                white,
                fade,
            )
        crisp = material == "carpet_print" or rng.random() < 0.2
        thin = 0.0
        if thin_spray and material == "spray":
            thin = min(1.0, max(0.0, (fade - 0.25) / 0.5))
        edge = (
            rng.uniform(0.0025, 0.004)
            if crisp
            else rng.uniform(0.004, 0.009)
            * np.clip(field.line_width / FIELDS["small"].line_width, 1, 2)
        )
        return cls(
            (1.25 - 0.5 * fade**1.3) * (1 - 0.35 * thin),
            float(edge),
            rng.uniform(*ragged),
            0 if crisp else rng.uniform(0, 0.12),
            rng.uniform(0.1, 0.4) * (1 - 0.45 * thin),
            rng.uniform(0.15, 0.26) * (1 - 0.55 * thin),
            white,
            fade * rng.uniform(0.4, 1),
        )

    def coat(
        self,
        surface: Surface,
        mask: np.ndarray,
        canvas: Canvas,
        patch: float,
        brightness: float,
    ) -> np.ndarray:
        """Apply a film at blade tips without changing the ideal label mask."""
        if not mask.any():
            return mask
        ppm = canvas.ppm
        side = 2 * round(0.09 * ppm) + 1
        near = cv2.dilate(mask, np.ones((side, side), np.uint8)) > 0

        def noise(scale: float, stream: int) -> np.ndarray:
            return canvas.noise(scale, stream)[near]

        y, x = np.nonzero(near)
        points = np.column_stack(
            [
                coord
                + (noise(0.012, i) * 0.8 + noise(0.05, i + 1) * 0.6)
                * (self.ragged * ppm)
                for coord, i in ((x, 20), (y, 22))
            ]
        ).astype(np.float32)

        def sample(sigma: float) -> np.ndarray:
            # OpenCV limits each side of the destination to 32766.
            uv = np.resize(points, ((len(points) + 4095) // 4096, 4096, 2))
            blurred = cv2.GaussianBlur(mask, (0, 0), sigma)
            return cv2.remap(
                blurred,
                uv[..., 0],
                uv[..., 1],
                cv2.INTER_LINEAR,
                borderMode=cv2.BORDER_REPLICATE,
            ).ravel()[: len(points)]

        edge = sample(max(self.edge * ppm, 0.4))
        if self.overspray:
            edge = np.maximum(edge, self.overspray * sample(0.02 * ppm))
        uneven = noise(patch, 24) * 0.6 + noise(0.09, 25) * 0.5
        film = edge * self.body * (1 + self.uneven * uneven)
        worn = 0.5 * noise(0.3, 26) + 0.5 * noise(0.06, 27)
        left = 1 - 0.5 * self.scuffed * np.clip(worn + 0.2, 0, 1)
        film *= np.maximum(left * (1 - 0.35 * surface.wear[near]), 0.6)
        tip = np.clip(surface.detail[near] * 2.2, -1.2, 1.2)
        cover = np.clip(
            film * (1 + self.grain * (tip + noise(0.018, 28) * 0.5)), 0, 0.97
        )
        cover *= 1 - surface.debris[near]
        shade = (
            self.white
            * brightness
            * (1 - 0.20 * self.scuffed * np.clip(0.4 + 0.6 * uneven, 0, 1))[
                :, None
            ]
        )
        shade *= (1 + 0.10 * tip)[:, None]
        surface.color[near] += cover[:, None] * (shade - surface.color[near])
        surface.metalness[near] *= 1 - cover
        surface.roughness[near] += cover * (0.86 - surface.roughness[near])
        surface.slope[near] *= (1 - 0.35 * cover)[:, None]
        result = np.zeros_like(mask)
        result[near] = cover
        return result


def paint_field(
    lay: Callable[[Canvas], Surface],
    canvas: Canvas,
    paint: Paint | None,
    mask: np.ndarray,
    lines: Canvas,
    patch: float,
    brightness: float,
) -> tuple[np.ndarray, ...]:
    """Bound memory by working in overlapping strips on the preparing worker."""
    h, w = mask.shape
    maps = [np.empty((h, w, 3), np.uint8) for _ in range(3)]
    for start in range(0, h, 384):
        stop = min(start + 384, h)
        first, last = max(0, start - 32), min(h, stop + 32)
        surface = lay(canvas.window(first, last))
        if paint:
            strip = mask[first:last].astype(np.float32) / 255
            paint.coat(
                surface, strip, lines.window(first, last), patch, brightness
            )
        for target, part in zip(maps, surface.encode(), strict=True):
            target[start:stop] = part[start - first : stop - first]
    color, normal, arm = maps
    half = ((w + 1) // 2, (h + 1) // 2)
    return color, normal, cv2.resize(arm, half, interpolation=cv2.INTER_AREA)


type Limits = tuple[float, float]


@dataclass(frozen=True)
class Yarn:
    """Artificial grass colours, relief and wear. Lengths in metres."""

    share: float
    dark: tuple[int, int, int]
    light: tuple[int, int, int]
    depth: Limits
    relief: Limits
    clumps: Limits
    drift: Limits
    blade: Limits
    brushed: float
    wrinkle_chance: float
    wear: Limits


YARNS = {
    "turf_clumped": Yarn(
        0.28,
        (52, 71, 13),
        (74, 94, 22),
        (0.65, 0.85),
        (0.3, 0.6),
        (0.075, 0.11),
        (0.02, 0.06),
        (0.012, 0.020),
        0.20,
        0.6,
        (0.1, 0.5),
    ),
    "turf_short": Yarn(
        0.32,
        (49, 61, 35),
        (71, 84, 51),
        (0.2, 0.5),
        (0.7, 1.4),
        (0.04, 0.075),
        (0.02, 0.05),
        (0.007, 0.011),
        0.14,
        0.25,
        (0.1, 0.6),
    ),
    "turf_garden": Yarn(
        0.20,
        (43, 61, 19),
        (71, 87, 25),
        (0.4, 0.75),
        (0.6, 1.0),
        (0.05, 0.09),
        (0.02, 0.06),
        (0.018, 0.028),
        0.26,
        0.4,
        (0.1, 0.5),
    ),
    "turf_worn": Yarn(
        0.20,
        (40, 70, 45),
        (62, 88, 64),
        (0.2, 0.5),
        (0.6, 1.2),
        (0.045, 0.08),
        (0.02, 0.06),
        (0.009, 0.015),
        0.16,
        0.3,
        (0.2, 1.0),
    ),
}


@dataclass(frozen=True)
class Carpet:
    pile: str
    color: np.ndarray
    depth: float
    relief: float
    clumps: float
    drift: float
    blade: float
    brushed: float
    heading: float
    roll_axis: int
    roll_width: float
    roll_offset: float
    roll_tone: float
    seam: float
    seam_width: float
    wrinkles: int
    worn: float
    debris: float
    roughness: float
    normal_strength: float
    brightness: float
    patch: float

    @classmethod
    def sample(cls, condition: Condition, *, sunlit: bool) -> "Carpet":
        rng = np.random.default_rng([condition.seed, 7131])
        pile = str(rng.choice(list(YARNS), p=[y.share for y in YARNS.values()]))
        yarn = YARNS[pile]
        base = np.array(yarn.dark, dtype=float)
        base += (yarn.light - base) * rng.random()
        base *= rng.uniform(0.95, 1.05, 3)
        tint = np.array(TURF[condition.turf_palette])
        tint = (tint / tint.mean()) ** 0.25
        depth = rng.uniform(*yarn.depth)
        # Keep high contrast in the tufts from amplifying the larger clumps.
        relief, clumps = rng.random(2)
        clumps *= 1 - 0.5 * relief
        # Independently vary the whole field about the midpoint of each range.
        finish = np.random.default_rng([condition.seed, 7140])
        drift = finish.uniform(0.04, 0.18) / 0.11
        seam = finish.uniform(0.04, 0.16) / 0.10
        wear = finish.uniform(0.15, 0.4) / 0.275
        roughness = finish.uniform(0.75, 1.2)
        if sunlit:
            # Reduce grazing reflections when dry grass faces a direct beam.
            depth *= 0.25
            roughness = max(1.15, roughness)
        return cls(
            pile=pile,
            color=(base * tint / tint.mean()).astype(np.float32),
            depth=depth,
            relief=float(np.interp(relief, (0, 1), yarn.relief)),
            clumps=float(np.interp(clumps, (0, 1), yarn.clumps)),
            drift=rng.uniform(*yarn.drift) * drift,
            blade=rng.uniform(*yarn.blade),
            brushed=yarn.brushed * rng.uniform(0.6, 1.4),
            heading=rng.uniform(0, 2 * np.pi),
            roll_axis=int(rng.integers(2)),
            roll_width=rng.choice([1.33, 2.0, 2.0, 4.0]).item(),
            roll_offset=rng.uniform(0, 4),
            roll_tone=rng.uniform(0, 0.05),
            seam=min(rng.uniform(0.1, 0.6) * seam, 0.8),
            seam_width=rng.uniform(0.002, 0.007),
            wrinkles=int(rng.integers(2, 8))
            if rng.random() < yarn.wrinkle_chance
            else 0,
            worn=rng.uniform(*yarn.wear) * wear,
            debris=float(
                rng.choice([0, 0.1, 0.5, 1.5], p=[0.3, 0.35, 0.25, 0.1])
            ),
            roughness=roughness,
            normal_strength=finish.uniform(0.5, 1.5),
            brightness=finish.uniform(0.8, 1.03),
            patch=finish.uniform(0.1, 1),
        )


def _pile(asset: Asset, canvas: Canvas) -> tuple[TileLayer, float]:
    """Displace fine structure only. Larger repeating patches betray tiles."""
    meters = asset.measurements["tile_meters"]
    with ZipFile(asset.path) as archive:

        def read(name: str, mode: int = cv2.IMREAD_COLOR_RGB) -> np.ndarray:
            data = archive.read(f"{asset.id}_{name}.jpg")
            image = cv2.imdecode(np.frombuffer(data, np.uint8), mode)
            if image is None:
                raise ValueError(asset.id)
            return image.astype(np.float32)

        color = read("Color")
        normal = read("NormalGL") / 127.5 - 1
        rough = read("Roughness", cv2.IMREAD_GRAYSCALE) / 255
    tile = np.dstack(
        (
            color / color.mean(axis=(0, 1)),
            normal[..., :2] / np.maximum(normal[..., 2:], 0.35),
            rough,
        )
    )
    # Remove tones broader than five centimetres with wrap-around padding.
    small = cv2.resize(tile, (128, 128), interpolation=cv2.INTER_AREA)
    padded = np.pad(small, ((16, 16), (16, 16), (0, 0)), mode="wrap")
    broad = cv2.GaussianBlur(padded, (0, 0), 0.05 * 128 / meters)
    scale = len(tile) / 128
    broad = cv2.resize(broad, None, fx=scale, fy=scale)
    edge = len(tile) // 8
    tile -= broad[edge:-edge, edge:-edge]
    return TileLayer(tile, canvas, meters), float(rough.mean())


def _rolls(c: Carpet, view: Canvas) -> tuple[np.ndarray, np.ndarray]:
    """Bend the roll seams by a few millimetres. Keep each roll's dye lot."""
    along, across = (view.x, view.y) if c.roll_axis == 0 else (view.y, view.x)
    rng = np.random.default_rng([view.seed, 7134])
    bend = np.zeros_like(along)
    for frequency, phase in zip(
        rng.uniform(0.4, 3, 4), rng.uniform(0, 6, 4), strict=True
    ):
        bend += 0.004 * np.sin(along * frequency + phase)
    tones = rng.normal(0, c.roll_tone, 256).astype(np.float32)
    gaps = rng.uniform(0.2, 1, 256).astype(np.float32)
    # Offset the origin beyond the longest pitch so roll indices stay positive.
    rolls = ((across + c.roll_offset + 40) / c.roll_width).astype(np.float32)
    location = np.subtract.outer(
        rolls, (bend / c.roll_width).astype(np.float32)
    )
    tone = tones[location.astype(np.int32)]
    nearest = np.rint(location)
    distance = (location - nearest) * (c.roll_width / c.seam_width)
    seam = np.exp(-(distance**2)) * gaps[nearest.astype(np.int32)]
    return (tone, seam) if c.roll_axis == 0 else (tone.T, seam.T)


def _ridges(c: Carpet, canvas: Canvas) -> np.ndarray:
    """Trace ridges at quarter size and differentiate height into slope."""
    rng = np.random.default_rng([canvas.seed, 7135])
    height = np.zeros(tuple(n // 4 for n in canvas.shape), np.float32)
    for _ in range(c.wrinkles):
        start = rng.uniform(*canvas.bounds)
        turn = (
            c.roll_axis * np.pi / 2
            + rng.choice([0, np.pi / 2])
            + rng.normal(0, 0.25)
        )
        steps = np.linspace(0, rng.uniform(0.8, 4), 24)
        angle = turn + rng.normal(0, 0.12) * steps
        delta = np.column_stack((np.cos(angle), np.sin(angle))) * steps[1]
        path = canvas.pixels(start + delta.cumsum(axis=0)) // 4
        ridge = np.zeros_like(height)
        cv2.polylines(
            ridge,
            [path],
            isClosed=False,
            color=1,
            thickness=2,
            lineType=cv2.LINE_AA,
            shift=4,
        )
        width = rng.uniform(0.010, 0.026) * canvas.ppm / 4
        ridge = cv2.GaussianBlur(ridge, (0, 0), width)
        height += ridge * np.float32(
            rng.uniform(0.003, 0.010) / max(ridge.max(), 1e-6)
        )
    scale = canvas.ppm / 32  # Sobel gain of eight at quarter resolution.
    return np.dstack(
        (
            -cv2.Sobel(height, cv2.CV_32F, 1, 0, scale=scale),
            cv2.Sobel(height, cv2.CV_32F, 0, 1, scale=scale),
        )
    )


def _litter(c: Carpet, canvas: Canvas) -> tuple[np.ndarray, np.ndarray]:
    """Leaves, paper and crumbs accumulate preferentially near the border."""
    rng = np.random.default_rng([canvas.seed, 7136])
    color = np.zeros((*canvas.shape, 3), np.uint8)
    cover = np.zeros(canvas.shape, np.uint8)
    low, high = canvas.bounds
    count = rng.poisson(c.debris * np.prod(high - low))
    sizes = ((0.008, 0.028), (0.006, 0.018), (0.003, 0.007))
    for kind in rng.choice(3, count, p=[0.45, 0.15, 0.4]):
        center = rng.uniform(low, high)
        if rng.random() < 0.5:
            axis = rng.integers(2)
            center[axis] = rng.choice(canvas.bounds[:, axis]) + rng.normal(
                0, 0.6
            )
        size = rng.uniform(*sizes[kind])
        angles = np.sort(rng.uniform(0, 2 * np.pi, 7))
        shape = np.column_stack((np.cos(angles), np.sin(angles)))
        shape *= rng.uniform(0.5, 1, (7, 1)) * [
            size,
            size * rng.uniform(0.3, 0.9),
        ]
        angle = rng.uniform(0, np.pi)
        cos, sin = np.cos(angle), np.sin(angle)
        outline = [canvas.pixels(center + shape @ [[cos, -sin], [sin, cos]])]
        shade = (
            np.array([120, 88, 44]) * rng.uniform(0.5, 1.3),
            np.array([205, 203, 196]) * rng.uniform(0.7, 1),
            np.array([30, 30, 28]) * rng.uniform(0.6, 1.5),
        )[kind]
        cv2.fillPoly(color, outline, shade.tolist(), shift=4)
        cv2.fillPoly(cover, outline, 255, cv2.LINE_AA, shift=4)
    return color, cover


class Layer:
    """Whole-field effects prepared once, then combined a strip at a time."""

    def __init__(
        self, field: Field, carpet: Carpet, asset: Asset, canvas: Canvas
    ) -> None:
        self.carpet = carpet
        self.tile, self.roughness = _pile(asset, canvas)
        self.ridges = _ridges(carpet, canvas) if carpet.wrinkles else None
        self.litter = _litter(carpet, canvas) if carpet.debris else None
        # Repeated footfalls at kick-off, in the goals and at the penalty marks.
        goal = field.length / 2 - 0.45
        penalty = field.length / 2 - field.penalty_distance
        self.spots = [
            (0, 0, 0.9),
            *((s * goal, 0, 0.3 * field.goal_area_width) for s in (-1, 1)),
            *((s * penalty, 0, 0.45) for s in (-1, 1)),
        ]

    def _slope(
        self, view: Canvas, pile: np.ndarray, wear: np.ndarray
    ) -> np.ndarray:
        c = self.carpet
        turn = 0.9 * view.noise(0.6, 9) + 0.5 * view.noise(0.16, 10)
        lean = c.brushed * (1 + 0.5 * view.noise(0.25, 11)) * (1 - wear)
        slope = pile[..., 3:5] * c.normal_strength * min(c.relief, 1)
        slope[..., 0] += lean * np.cos(c.heading + turn)
        slope[..., 1] += lean * np.sin(c.heading + turn)
        if self.ridges is not None:
            # Map pixel centres to the quarter-size height field.
            matrix = np.array(
                [[0.25, 0, -0.375], [0, 0.25, view.first / 4 - 0.375]]
            )
            slope += cv2.warpAffine(
                self.ridges,
                matrix,
                view.shape[::-1],
                flags=cv2.INTER_LINEAR | cv2.WARP_INVERSE_MAP,
                borderMode=cv2.BORDER_REPLICATE,
            )
        return slope

    def __call__(self, view: Canvas) -> Surface:
        c = self.carpet
        pile = self.tile(view)
        detail = pile[..., :3].mean(axis=2)
        # Brushing draws out clumps along the grain at several length scales.
        clumps = 0.62 * view.noise(0.035, 1, stretch=1.8, heading=c.heading)
        clumps += 0.62 * view.noise(0.08, 2, stretch=2.2, heading=c.heading)
        clumps += 0.48 * view.noise(0.2, 3, stretch=1.6, heading=c.heading)
        clumps *= 1 + 0.45 * view.noise(0.9, 4)
        clumps = np.tanh(clumps * 0.8) * 1.25
        drift = 0.7 * view.noise(0.55, 5) + 0.7 * view.noise(2.1, 6)
        tone, gap = _rolls(c, view)
        light = (1 + c.clumps * clumps + c.drift * drift + tone) * (
            1 - c.seam * gap
        )

        uneven = 0.5 + 0.5 * np.tanh(
            1.4 * view.noise(0.45, 7) + 0.9 * view.noise(0.11, 8)
        )
        wear = view.spots(self.spots) * (0.35 + 0.65 * uneven)
        wear = np.clip(wear * c.worn * 1.6, 0, 1)
        relief = c.relief * (1 - 0.25 * wear)
        color = 1 + pile[..., :3] * relief[..., None]
        color *= np.maximum(light, 0.25)[..., None]
        color *= c.color
        warm = np.clip(0.2 * (light - 1), -0.05, 0.05)
        color[..., 0] *= 1 + warm
        color[..., 2] *= 1 - 0.8 * warm
        pale = c.color.astype(float) * 0.6 + [38, 35, 25]
        share = 0.5 * wear[..., None]
        color = color * (1 - share) + share * pale * (
            1 + 0.5 * detail[..., None]
        )
        rough = np.clip(
            (pile[..., 5] + self.roughness) * c.roughness - 0.08 * wear, 0.45, 1
        )
        metal = np.clip(c.depth * (1 - 0.6 * wear), 0, 1)
        if self.litter is None:
            litter = np.zeros(view.shape, np.float32)
        else:
            piece, cover = (
                layer[view.first : view.last] for layer in self.litter
            )
            litter = cover.astype(np.float32) / 255
            color += litter[..., None] * (piece - color)
            rough += litter * (0.7 - rough)
            metal *= 1 - litter
        return Surface(
            color,
            self._slope(view, pile, wear),
            rough,
            metal,
            detail,
            wear,
            litter,
        )
