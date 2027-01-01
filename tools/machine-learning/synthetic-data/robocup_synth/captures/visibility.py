"""Continuous Gaussian evidence at the sharp camera's label rays."""

from dataclasses import dataclass
from functools import cached_property

import numpy as np

CONFIDENCE = 0.95


@dataclass(frozen=True)
class Visibility:
    """Total opacity, foreground opacity and expected optical Z in metres."""

    alpha: np.ndarray
    foreground: np.ndarray
    expected_z: np.ndarray

    @cached_property
    def reliable(self) -> np.ndarray:
        return (
            np.isfinite(self.alpha)
            & (self.alpha >= CONFIDENCE)
            & np.isfinite(self.foreground)
            & np.isfinite(self.expected_z)
            & (self.expected_z > 0)
        )

    @cached_property
    def hidden(self) -> np.ndarray:
        return np.isfinite(self.foreground) & (self.foreground >= CONFIDENCE)
