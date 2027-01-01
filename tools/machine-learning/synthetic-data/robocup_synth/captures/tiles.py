"""Stream depth-ordered Gaussian runs through bounded tile lists."""

from collections.abc import Iterator

import torch
from torch import Tensor

SIDE = 16
_PIXELS = SIDE**2
_MAX_HITS = 1 << 20  # Gaussian/tile pairs in one sort
# Rows per ray and pixel-Gaussian pairs per pass. Larger GPU scans amortize
# kernel launches and host synchronizations on dense tiles.
_CPU_SCAN = (256, 1 << 20)
_GPU_SCAN = (2048, 1 << 22)
MIN_ALPHA = 1 / 255
FLOOR_BAND = 0.20


def _bands(
    lower: Tensor, upper: Tensor, start: int, end: int, offset: int = 0
) -> Iterator[tuple[Tensor, Tensor]]:
    """Expand half-open tile bounds, preserving depth order within a tile."""
    left, top = lower.unbind(1)
    right, bottom = upper.unbind(1)
    top = top.clamp(min=start)
    spans = right - left
    counts = spans * (bottom.clamp(max=end) - top).clamp(min=0)
    total = int(counts.sum())
    if not total:
        return
    if total > _MAX_HITS:
        if end - start > 1:
            middle = (start + end) // 2
            yield from _bands(lower, upper, start, middle, offset)
            yield from _bands(lower, upper, middle, end, offset)
        else:
            # A single dense row can itself exceed the workspace. Split
            # in depth so the next run sees exactly the preceding ray state.
            half = len(lower) // 2
            if not half:
                message = "One tile span exceeds the intersection workspace"
                raise ValueError(message)
            yield from _bands(lower[:half], upper[:half], start, end, offset)
            yield from _bands(
                lower[half:], upper[half:], start, end, offset + half
            )
        return

    rows = torch.repeat_interleave(counts, output_size=total)
    within = (
        torch.arange(total, device=lower.device)
        - (counts.cumsum(0) - counts)[rows]
    )
    x = left[rows] + within % spans[rows]
    y = top[rows] + within // spans[rows]
    yield torch.stack((x, y), 1), rows + offset


def intersections(
    centers: Tensor, radius: Tensor, width: int, height: int
) -> Iterator[tuple[Tensor, Tensor]]:
    """Yield tile indices and projected row indices for each sorted run."""
    cols = (width + SIDE - 1) // SIDE
    rows = (height + SIDE - 1) // SIDE
    size = centers.new_tensor([width, height])
    low = centers - radius[:, None]
    high = centers + radius[:, None]
    lower = torch.minimum(low.clamp(min=0), size).div(SIDE).floor().long()
    upper = torch.minimum(high.clamp(min=0), size).div(SIDE).ceil().long()
    # The last tile may extend beyond the image.
    lower = torch.where(low >= size, upper, lower)
    for xy, indices in _bands(lower, upper, 0, rows):
        tiles = xy[:, 1] * cols + xy[:, 0]
        order = tiles.argsort(stable=True)
        yield tiles[order], indices[order]


def _accumulate(
    state: Tensor, targets: Tensor, conics: Tensor, valid: Tensor
) -> Tensor:
    """One bounded batch [tile, pixel, Gaussian], before the exclusive stop."""
    transmission, front, moment, done = state.unbind(2)
    px, py, target, floor = targets.unbind(2)
    u, v, a, b, c, opacity, z, height = conics[:, None].unbind(3)
    x, y = px[..., None] - u, py[..., None] - v
    q = 0.5 * (a * (x + b * y).square() + c * y.square())
    alpha = (opacity * torch.exp(-q)).clamp(max=0.999)
    keep = (q >= 0) & (alpha >= MIN_ALPHA) & valid[:, None]
    alpha = torch.where(keep, alpha, 0.0)

    initial = transmission[..., None]
    remaining = initial * (1 - alpha).cumprod(2)
    accepted = (remaining > 1e-4) & ~done.bool()[..., None]
    alpha = torch.where(accepted, alpha, 0.0)
    after = initial * (1 - alpha).cumprod(2)
    before = torch.cat((initial, after[..., :-1]), 2)
    moment = moment + (before * alpha * z).sum(2)
    blocker = (z < target[..., None] - 0.15) & (
        ~floor.bool()[..., None] | (height > FLOOR_BAND)
    )
    front = front * torch.where(blocker, 1 - alpha, 1.0).prod(2)
    return torch.stack((after[..., -1], front, moment, ~accepted[..., -1]), 2)


def _reduce(
    state: Tensor,
    targets: Tensor,
    conics: Tensor,
    tiles: Tensor,
    indices: Tensor,
) -> None:
    numbers, counts = torch.unique_consecutive(tiles, return_counts=True)
    starts = counts.cumsum(0) - counts
    # Group similar lengths. A single long ray must not pad an entire band.
    finished = state[:, :, 3].bool().all(1)
    lengths, order = counts.masked_fill(finished[numbers], 0).sort(
        descending=True
    )
    numbers = numbers[order]
    starts = starts[order]
    sizes = lengths.tolist()
    rows_per_ray, pairs = _GPU_SCAN if state.is_cuda else _CPU_SCAN
    begin = 0
    while begin < len(sizes) and sizes[begin]:
        step = min(rows_per_ray, sizes[begin])
        limit = min(begin + pairs // (_PIXELS * step), len(sizes))
        end = begin + 1
        while end < limit and sizes[end] > sizes[begin] // 2:
            end += 1
        keys = numbers[begin:end]
        rays = targets[keys]
        current = state[keys]
        columns = torch.arange(step, device=state.device)
        for first in range(0, sizes[begin], step):
            if first and current[:, :, 3].all():
                break
            pos = first + columns
            valid = pos < lengths[begin:end, None]
            rows = indices[starts[begin:end, None] + torch.where(valid, pos, 0)]
            current = _accumulate(current, rays, conics[rows], valid)
        state[keys] = current
        begin = end


def render(samples: Tensor, runs: Iterator[tuple[Tensor, Tensor]]) -> Tensor:
    """Return total opacity, foreground opacity and optical Z at each ray."""
    height, width, _ = samples.shape
    rows, cols = (height + SIDE - 1) // SIDE, (width + SIDE - 1) // SIDE
    padded = samples.new_zeros((rows * SIDE, cols * SIDE, 4))
    padded[:height, :width] = samples
    targets = padded.view(rows, SIDE, cols, SIDE, 4).transpose(1, 2)
    targets = targets.reshape(-1, _PIXELS, 4)
    state = torch.zeros_like(targets)
    state[:, :, :2] = 1
    for conics, radius in runs:
        for tiles, indices in intersections(
            conics[:, :2], radius, width, height
        ):
            _reduce(state, targets, conics, tiles, indices)

    grid = state.view(rows, cols, SIDE, SIDE, 4).transpose(1, 2)
    image = grid.reshape(rows * SIDE, cols * SIDE, 4)[:height, :width]
    transmission, front, moment, _ = image.unbind(2)
    alpha = 1 - transmission
    z = moment / alpha.clamp(min=1e-10)
    return torch.stack((alpha, 1 - front, z), 2)
