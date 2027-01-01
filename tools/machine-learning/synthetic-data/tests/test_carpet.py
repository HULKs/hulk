"""Check world-space continuity and material channels with generated maps."""

import numpy as np
import pytest
from robocup_synth.carpet import Canvas, Paint, Surface, TileLayer, paint_field
from robocup_synth.fields import FIELDS


def test_strips_reuse_tile_phase() -> None:
    canvas = Canvas(np.array([[0, 0], [1, 1]]), (101, 101), 3)
    tile = np.random.default_rng(42).standard_normal(
        (128, 128, 6), dtype=np.float32
    )
    layer = TileLayer(tile, canvas, 0.5)
    np.testing.assert_allclose(
        layer(canvas)[42:], layer(canvas.window(42, 101)), atol=1e-5
    )
    np.testing.assert_array_equal(
        canvas.pixels(np.array([[0.0, 1.0]])), [[-8, -8]]
    )


def _green(window: Canvas) -> Surface:
    full = np.ones(window.shape, np.float32)
    return Surface(
        full[..., None] * np.array([60, 80, 40], np.float32),
        np.zeros((*window.shape, 2), np.float32),
        full * 0.6,
        full * 0.5,
        full * 0,
        full * 0,
        full * 0,
    )


@pytest.mark.parametrize("kind", ["spray", "carpet_print", "carpet_fibers"])
def test_worn_stripe_across_window(kind: str) -> None:
    canvas = Canvas(np.array([[0, 0], [1, 4]]), (101, 404), 17)
    mask = np.zeros(canvas.shape, np.uint8)
    mask[:, 44:57] = 255
    paint = Paint.sample(17, kind, 0.65, FIELDS["small"], thin_spray=True)
    color, normal, arm = paint_field(
        _green, canvas, paint, mask, canvas, 0.35, 1
    )
    assert np.all(color[380:389, 50, 0] > 80)
    assert np.all(color[:, 0] == [60, 80, 40])
    assert np.all(normal == [128, 128, 255])
    assert arm.shape == (202, 51, 3)
    assert arm[192, 25, 2] < arm[192, 0, 2]
    surface = _green(canvas)
    surface.debris[:, 50] = 1
    cover = paint.coat(surface, mask.astype(np.float32) / 255, canvas, 0.35, 1)
    assert not cover[:, 50].any()
    assert (mask[:, 50] == 255).all()
