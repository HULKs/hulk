"""Memory-map Gaussian attributes in the column order of the capture."""

from dataclasses import dataclass
from functools import lru_cache
from pathlib import Path
from typing import BinaryIO

import numpy as np


@dataclass(frozen=True)
class Splat:
    path: Path
    sha256: str
    columns: tuple[str, ...]
    offset: int
    count: int

    def rows(self) -> np.memmap:
        return np.memmap(
            self.path,
            "<f4",
            "r",
            offset=self.offset,
            shape=(self.count, len(self.columns)),
        )


def _header(source: BinaryIO) -> tuple[int, tuple[str, ...]]:
    if (
        source.readline(80).strip() != b"ply"
        or source.readline(80).strip() != b"format binary_little_endian 1.0"
    ):
        message = "Expected a binary little-endian Gaussian PLY"
        raise ValueError(message)
    count = 0
    names = []
    for _ in range(256):
        match source.readline(1024).decode("ascii").split():
            case ["comment", *_]:
                continue
            case ["element", "vertex", size] if not count:
                count = int(size)
            case ["property", "float", name] if count:
                names.append(name)
            case ["end_header"]:
                break
            case _:
                message = "Unsupported PLY property or element"
                raise ValueError(message)
    else:
        message = "Missing PLY header terminator"
        raise ValueError(message)
    required = {"x", "y", "z", "opacity"}
    for prefix, n in (("scale", 3), ("rot", 4), ("f_dc", 3)):
        required.update(f"{prefix}_{i}" for i in range(n))
    rest = {k for k in names if k.startswith("f_rest_")}
    if (
        count <= 0
        or len(set(names)) != len(names)
        or not required.issubset(names)
        or len(rest) not in (0, 9, 24, 45)
        or rest != {f"f_rest_{i}" for i in range(len(rest))}
    ):
        message = "Invalid Gaussian PLY columns"
        raise ValueError(message)
    return count, tuple(names)


@lru_cache(maxsize=32)
def read_splat(path: Path, sha256: str) -> Splat:
    """Scan once per verified asset per worker. Cache just the descriptor."""
    with path.open("rb") as source:
        count, columns = _header(source)
        offset = source.tell()
        if path.stat().st_size != offset + count * len(columns) * 4:
            message = "Incorrect Gaussian payload size"
            raise ValueError(message)
        while block := source.read(1024 * 1024):
            if not np.isfinite(np.frombuffer(block, "<f4")).all():
                message = "Non-finite Gaussian parameters"
                raise ValueError(message)
    return Splat(path, sha256, columns, offset, count)
