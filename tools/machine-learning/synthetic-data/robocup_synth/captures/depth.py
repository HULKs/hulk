"""Measure optical evidence on the sharp raster's rays and resolve owners."""

from collections.abc import Iterator
from dataclasses import replace

import numpy as np
import torch
from torch import Tensor

from ..camera import Camera
from ..records import VIEWS, Part
from ..render.capture import Projection
from ..render.image import render_camera, sample_map
from . import tiles
from .venue import Selection
from .visibility import Visibility

_CHUNK = 1 << 18
_SORT_ROWS = 1 << 23  # at most 64 MiB of indices in one stable sort
_ENVIRONMENT = Part(
    "splat_environment", "", "border_object", "environment", None
)


def _check_targets(projection: Projection) -> None:
    shape = projection.camera.height, projection.camera.width
    if (
        projection.depth.shape != shape
        or projection.ids.shape != shape
        or projection.ids.dtype.kind not in "iu"
        or not np.isfinite(projection.depth).all()
    ):
        message = "Invalid sharp targets for label camera"
        raise ValueError(message)


def resolve(projection: Projection, visibility: Visibility) -> Projection:
    """Deny occluded and unsupported owners, keeping the input for shading."""
    _check_targets(projection)
    alpha = visibility.alpha
    front = visibility.foreground
    z = visibility.expected_z
    if any(x.shape != projection.depth.shape for x in (alpha, front, z)):
        message = "Gaussian evidence does not match the label camera"
        raise ValueError(message)

    hidden = (projection.ids != 0) & visibility.hidden
    denied = hidden | (
        ~visibility.reliable & (projection.ground | projection.uprights)
    )

    parts = projection.parts.copy()
    ids = projection.ids.astype(np.int32)
    if denied.any():
        key = next(
            (i for i, part in parts.items() if i and part == _ENVIRONMENT),
            max(parts, default=0) + 1,
        )
        if key > np.iinfo(np.uint16).max:
            message = "No segment ID available for splat environment"
            raise ValueError(message)
        parts[key] = _ENVIRONMENT
        ids[denied] = key
    depth = projection.depth.copy()
    np.minimum(depth, z, out=depth, where=hidden & visibility.reliable)
    return replace(projection, depth=depth, ids=ids, parts=parts)


def _samples(projection: Projection) -> np.ndarray:
    """Map the raster's nearest native texels back to rectified coordinates."""
    _check_targets(projection)
    camera, scale = projection.camera, projection.scale
    if (
        scale <= 0
        or not 0 < camera.near < camera.far < np.inf
        or any(
            (camera.width, camera.height) == (w, h) and scale != factor
            for w, h, factor in VIEWS
        )
        or not np.isfinite(camera.intrinsics).all()
        or not np.isfinite(camera.world_to_camera).all()
        or min(camera.intrinsics[0, 0], camera.intrinsics[1, 1]) <= 0
    ):
        message = "Invalid Gaussian camera"
        raise ValueError(message)
    native = render_camera(camera, scale)
    # sample_map is top-down. The Y flip in the GL gather is storage only.
    mx, my = sample_map(camera, scale)
    # A rectified pinhole map is separable. Avoid a full H x W x 3 ray grid.
    nk = native.intrinsics
    x = (np.rint(mx[0]) + 0.5 - nk[0, 2]) / nk[0, 0]
    y = (np.rint(my[:, 0]) + 0.5 - nk[1, 2]) / nk[1, 1]
    k = camera.intrinsics
    samples = np.empty((*projection.depth.shape, 4), np.float32)
    samples[:, :, 0] = k[0, 0] * x + k[0, 2]
    samples[:, :, 1] = k[1, 1] * y[:, None] + k[1, 2]
    samples[:, :, 2] = projection.depth
    up = camera.world_to_camera[:3, 2]
    ray_z = up[0] * x + up[1] * y[:, None] + up[2]
    height = camera.pos[2] + projection.depth * ray_z
    samples[:, :, 3] = projection.ground | (
        projection.uprights
        & (np.abs(height.astype(np.float32)) <= tiles.FLOOR_BAND)
    )
    return samples


def _axes(quaternions: Tensor) -> Tensor:
    """Unit WXYZ to matrices whose columns are the three principal axes."""
    w, x, y, z = quaternions.unbind(1)
    return torch.stack(
        (
            1 - 2 * (y * y + z * z),
            2 * (x * y - z * w),
            2 * (x * z + y * w),
            2 * (x * y + z * w),
            1 - 2 * (x * x + z * z),
            2 * (y * z - x * w),
            2 * (x * z - y * w),
            2 * (y * z + x * w),
            1 - 2 * (x * x + y * y),
        ),
        1,
    ).view(-1, 3, 3)


def _project(
    camera: Camera, xy: Tensor, z: Tensor, axes: Tensor
) -> tuple[Tensor, Tensor, Tensor]:
    """Project scaled camera axes to an inverse covariance and tile radius."""
    k = xy.new_tensor(camera.intrinsics)
    focal = k.diagonal()[:2]
    origin = k[:2, 2]
    size = xy.new_tensor([camera.width, camera.height])
    slope = xy / z[:, None]
    centers = origin + slope * focal
    limited = slope.clamp(
        (-origin - 0.15 * size) / focal, (1.15 * size - origin) / focal
    )
    # Apply the pinhole Jacobian to the square root of the covariance.
    projected = (axes[:, :2] - limited[:, :, None] * axes[:, 2:]) * (
        focal / z[:, None]
    )[:, :, None]
    u, v = projected.unbind(1)
    xx, yy = (projected.square().sum(2) + 0.3).unbind(1)
    cross = (u * v).sum(1)
    # Compute det from the area to avoid cancellation for thin, long splats.
    area = torch.linalg.cross(u, v).square().sum(1)
    det = area + 0.3 * (xx + yy - 0.3)
    # Complete the square before rounding the inverse covariance. For a
    # long diagonal splat the expanded quadratic can lose the entire weight.
    conics = torch.stack((yy / det, -cross / yy, 1 / yy), 1)
    b = (xx + yy) / 2
    radius = (3 * (b + (b.square() - det).clamp(min=0.01).sqrt()).sqrt()).ceil()
    return centers, conics, radius


def _ordered(depth: Tensor, indices: Tensor) -> Iterator[Tensor]:
    """Keep the PLY order within ties, including ties larger than a run."""
    if not len(indices):
        return
    z = depth[indices]
    if len(indices) <= _SORT_ROWS:
        yield from indices[z.argsort(stable=True)].split(_CHUNK)
        return
    middle = z.median()
    yield from _ordered(depth, indices[z < middle])
    yield from indices[z == middle].split(_CHUNK)
    yield from _ordered(depth, indices[z > middle])


class Cloud:
    """One volume's metric means, axes, radii and opacity on the worker."""

    def __init__(self, selection: Selection, device: str) -> None:
        splat = selection.splat
        source = splat.rows()
        self.rows = torch.empty(
            (splat.count, 11), device=device, dtype=torch.float32
        )
        alignment = selection.source_to_field
        matrix = self.rows.new_tensor(alignment.matrix())
        self.rotation = matrix[:3, :3] / alignment.scale
        names = "x y z rot_0 rot_1 rot_2 rot_3 scale_0 scale_1 scale_2 opacity"
        columns = [splat.columns.index(name) for name in names.split()]
        for start in range(0, splat.count, _CHUNK):
            block = self.rows[start : start + _CHUNK]
            block.copy_(
                torch.from_numpy(source[start : start + _CHUNK, columns])
            )
            block[:, :3] = block[:, :3] @ matrix[:3, :3].T + matrix[:3, 3]
            q = block[:, 3:7]
            # Squaring finite PLY components can overflow or underflow float32.
            q /= torch.linalg.vector_norm(
                q, dim=1, keepdim=True, dtype=torch.float64
            )
            radii = block[:, 7:10].exp_().mul_(alignment.scale)
            block[:, 10].sigmoid_()
            if not torch.isfinite(block).all() or (radii <= 0).any():
                message = "Invalid metric Gaussian parameters"
                raise ValueError(message)

    def _runs(self, camera: Camera) -> Iterator[tuple[Tensor, Tensor]]:
        view = self.rows.new_tensor(camera.world_to_camera)
        rotation = view[:3, :3] @ self.rotation
        # Ordering before projection allows even screen-filling Gaussians
        # to stream through bounded tile lists without a final merge.
        depth = self.rows[:, :3] @ view[2, :3] + view[2, 3]
        if not torch.isfinite(depth).all():
            message = "Non-finite optical depth"
            raise ValueError(message)
        visible = (
            (
                (depth > camera.near)
                & (depth < camera.far)
                & (self.rows[:, 10] >= tiles.MIN_ALPHA)
            )
            .nonzero()
            .flatten()
        )
        for indices in _ordered(depth, visible):
            rows = self.rows[indices]
            z = depth[indices]
            xy = rows[:, :3] @ view[:2, :3].T + view[:2, 3]
            axes = (rotation @ _axes(rows[:, 3:7])) * rows[:, None, 7:10]
            centers, conics, radius = _project(camera, xy, z, axes)
            data = torch.cat(
                (centers, conics, rows[:, 10:], z[:, None], rows[:, 2:3]), 1
            )
            if (
                not torch.isfinite(data).all()
                or not torch.isfinite(radius).all()
            ):
                message = "Non-finite projected Gaussian"
                raise ValueError(message)
            yield data, radius

    @torch.no_grad()
    def visibility(self, projection: Projection) -> Visibility:
        """Evaluate both total and pre-target opacity on the original rays."""
        samples = torch.as_tensor(_samples(projection), device=self.rows.device)
        image = tiles.render(samples, self._runs(projection.camera))
        if not torch.isfinite(image).all():
            message = "Invalid Gaussian visibility"
            raise ValueError(message)
        alpha, front, z = image.permute(2, 0, 1).contiguous().cpu().numpy()
        return Visibility(alpha, front, z)
