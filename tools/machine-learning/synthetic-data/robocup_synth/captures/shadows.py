"""One posed floor shadow map for both projections, in field metres."""

from dataclasses import dataclass

import cv2
import numpy as np
import trimesh
from scipy.ndimage import map_coordinates

from ..prepared import PreparedScene
from ..records import Ball
from ..render.raster import outfit
from .survey import Survey

RESOLUTION = 96
STRENGTH = 0.65
ACTORS = {"robot", "own_body", "person", "ball"}
# Extremal points preserve thin limbs without projecting the full mesh for
# every emitter. Keep the sphere denser so its distant penumbra stays round.
_DIRECTIONS = np.asarray(trimesh.creation.icosphere(subdivisions=1).vertices)
_SPHERE = np.asarray(trimesh.creation.icosphere(subdivisions=2).vertices)


def _support(points: np.ndarray) -> np.ndarray:
    if len(points) <= len(_DIRECTIONS):
        return points
    # A dense shell can have millions of triangle corners. Only a block's
    # extrema can win globally. Keep each projection under 6 MiB.
    block = 16384
    if len(points) > block:
        groups = np.array_split(points, (len(points) + block - 1) // block)
        return _support(np.vstack([_support(group) for group in groups]))
    indices = np.argmax(_DIRECTIONS @ points.T, axis=1)
    return points[np.unique(indices)]


def _bodies(
    prepared: PreparedScene, index: int, supports: dict[int, np.ndarray]
) -> list[np.ndarray]:
    bodies = []
    for i, item in enumerate(prepared.layout.instances):
        if (
            not prepared.active[index, i]
            or item.raster is None
            or item.part.kind not in ACTORS
            or item.part.kind == "ball"
        ):
            continue
        pose = prepared.transforms[index, i]
        if item.part.kind == "person" and item.mesh:
            pieces = []
            for name, points, _ in outfit(item.mesh):
                if name in {"skin", "bottom", "sock"}:
                    # Keep hands, head and individual legs separate.
                    groups = 2 * np.floor(points[:, 2] / 0.4) + (
                        points[:, 0] > 0
                    )
                    pieces.extend(
                        points[groups == g] for g in np.unique(groups)
                    )
                else:
                    pieces.append(points)
            pieces = [_support(piece) for piece in pieces]
        else:
            if item.raster not in supports:
                vertices = prepared.triangles[item.raster].reshape(-1, 3)
                supports[item.raster] = _support(vertices)
            pieces = [supports[item.raster]]
        for piece in pieces:
            bodies.append(piece @ pose[:3, :3].T + pose[:3, 3])
    return bodies


def _weight(lamp: np.ndarray, xyz: np.ndarray) -> np.ndarray:
    delta = lamp[:3] - xyz
    d2 = np.maximum(np.einsum("...i,...i->...", delta, delta), 1e-6)
    power = lamp[6] * (lamp[3:6] @ [0.2126, 0.7152, 0.0722])
    return power * np.maximum(delta[..., 2], 0) / d2**1.5


def _ball_contact(ball: Ball, xyz: np.ndarray) -> np.ndarray:
    """Cosine-weighted solid angle subtended by the sphere."""
    delta = ball.position - xyz
    z = np.maximum(ball.radius, delta[..., 2])
    d2 = delta[..., 0] ** 2 + delta[..., 1] ** 2 + z**2
    return np.maximum(ball.radius**2 * z / d2**1.5 - 0.02, 0)


@dataclass(frozen=True)
class Atlas:
    minimum: np.ndarray
    amount: np.ndarray

    def sample(self, xy: np.ndarray) -> np.ndarray:
        uv = (xy - self.minimum) * RESOLUTION - 0.5
        return map_coordinates(
            self.amount, uv[:, ::-1].T, order=1, mode="constant"
        )


class Floor:
    def __init__(self, prepared: PreparedScene, survey: Survey) -> None:
        self.prepared = prepared
        self.survey = survey
        self.supports: dict[int, np.ndarray] = {}
        field = prepared.layout.field
        size = np.array([field.length, field.width]) + 2 * field.border
        self.minimum = -size / 2
        w, h = np.ceil(size * RESOLUTION).astype(int)
        xy = np.stack(np.meshgrid(np.arange(w), np.arange(h)), axis=-1).astype(
            float
        )
        xy = (xy + 0.5) / RESOLUTION + self.minimum
        self.xyz = np.dstack((xy, survey.height_at(xy))).astype(np.float32)
        # Ceiling irradiance varies slowly compared with the silhouettes.
        # Evaluate the unblocked denominator on a coarser grid.
        coarse = cv2.resize(
            self.xyz,
            (max(1, w // 12), max(1, h // 12)),
            interpolation=cv2.INTER_AREA,
        )
        total = np.zeros(coarse.shape[:2], np.float32)
        fill = np.zeros_like(total)
        for lamp in survey.lamps:
            weight = _weight(lamp, coarse)
            total += weight
            if not lamp[7]:
                fill += weight
        self.total = cv2.resize(total, (w, h))
        self.fill = cv2.resize(fill, (w, h))

    def _contact(self, bodies: list[np.ndarray]) -> np.ndarray:
        mask = np.zeros_like(self.total)
        gaps = [p[:, 2] - self.survey.height_at(p[:, :2]) for p in bodies]
        # Draw the strongest underside last even on a sloping receiver.
        order = sorted(
            range(len(gaps)), key=lambda i: gaps[i].min(), reverse=True
        )
        for i in order:
            body, gap = bodies[i], gaps[i]
            height = max(0.0, float(gap.min()))
            if height >= 0.08:
                continue
            sole = body[gap <= min(0.08, height + 0.025), :2]
            uv = np.rint((sole - self.minimum) * RESOLUTION - 0.5)
            hull = cv2.convexHull(uv.astype(np.int32))
            cv2.fillConvexPoly(mask, hull, (1 - height / 0.08) ** 2)
        kernel = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (3, 3))
        mask = cv2.GaussianBlur(
            cv2.dilate(mask, kernel), (0, 0), 0.014 * RESOLUTION
        )
        broad = cv2.GaussianBlur(mask, (0, 0), 0.075 * RESOLUTION)
        return mask + (1 - mask) * 0.75 * broad

    def _cast(self, bodies: list[np.ndarray]) -> tuple[np.ndarray, np.ndarray]:
        blocked = np.zeros_like(self.total)
        fill = np.zeros_like(self.total)
        if not bodies:
            return blocked, fill
        vertices = np.concatenate(bodies)
        ends = np.cumsum([len(body) for body in bodies])
        mask = np.zeros(blocked.shape, np.uint8)
        xyz = self.xyz.reshape(-1, 3)
        for i, lamp in enumerate(self.survey.lamps, 1):
            dz = lamp[2] - vertices[:, 2]
            if np.any(dz < 1e-4):
                if not lamp[7]:
                    continue
                message = (
                    f"Shadow lamp {i} at {lamp[2]:.3f} m needs to be above "
                    f"the caster at {vertices[:, 2].max():.3f} m"
                )
                raise ValueError(message)
            # Refine the ray-plane intersection against the survey. A
            # single height lookup is sufficient on the shallow pitch.
            slope = (vertices[:, :2] - lamp[:2]) / dz[:, None]
            xy = lamp[:2] + lamp[2] * slope
            xy -= self.survey.height_at(xy)[:, None] * slope
            pixels = ((xy - self.minimum) * RESOLUTION - 0.5).astype(np.float32)
            mask.fill(0)
            start = 0
            for end in ends:
                hull = cv2.convexHull(pixels[start:end])
                cv2.fillConvexPoly(mask, np.rint(hull).astype(np.int32), 1)
                start = end
            indices = np.flatnonzero(mask.view(bool))
            target = blocked if lamp[7] else fill
            target.ravel()[indices] += _weight(lamp, xyz[indices])
        fill = cv2.GaussianBlur(fill, (0, 0), 0.05 * RESOLUTION)
        fraction = (blocked + fill) / np.maximum(self.total, 1e-8)
        direct = cv2.GaussianBlur(fraction, (0, 0), 0.035 * RESOLUTION)
        return direct.clip(0, 1), (fill / np.maximum(self.fill, 1e-8)).clip(
            0, 1
        )

    def render(self, index: int) -> Atlas:
        bodies = _bodies(self.prepared, index, self.supports)
        contact = self._contact(bodies)
        ball = self.prepared.layout.scenes[index].ball
        if ball:
            contact = np.maximum(contact, _ball_contact(ball, self.xyz))
            bodies.append(ball.position + ball.radius * _SPHERE)
        cast, fill = self._cast(bodies)
        contact += (1 - contact) * 0.5 * fill
        amount = STRENGTH * cast
        amount += (1 - amount) * STRENGTH * contact
        return Atlas(self.minimum, amount)
