"""Portable input identities and immutable files shared by local workers."""

import hashlib
import json
from collections.abc import Callable, Generator, Iterable
from concurrent.futures import ProcessPoolExecutor
from contextlib import contextmanager
from itertools import batched
from multiprocessing import get_context
from pathlib import Path
from tempfile import NamedTemporaryFile
from typing import IO

from . import PROJECT


def ordered[T, R](
    function: Callable[[T], R], items: Iterable[T], workers: int
) -> Generator[R]:
    """Bound queued records while preserving manifest order."""
    if workers == 1:
        yield from map(function, items)
        return
    with ProcessPoolExecutor(
        max_workers=workers, mp_context=get_context("spawn")
    ) as pool:
        for chunk in batched(items, 4 * workers):
            yield from pool.map(function, chunk)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checksum(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def content_key(*inputs: object) -> str:
    """Include the operation, source digests and effective settings in order."""
    data = json.dumps(inputs, sort_keys=True, allow_nan=False).encode()
    return checksum(data)


def builder_key(*sources: str) -> str:
    """Identify a derived asset by its builder files and locked dependencies."""
    package = PROJECT / "robocup_synth"
    paths = (
        path for pattern in sources for path in sorted(package.glob(pattern))
    )
    return content_key(digest(PROJECT / "uv.lock"), [digest(p) for p in paths])


@contextmanager
def publish(path: Path) -> Generator[IO[bytes]]:
    """First writer wins. A conflict indicates a missing cache input."""
    path.parent.mkdir(parents=True, exist_ok=True)
    # Run caches share the scratch directory reclaimed under the run lock.
    staging = path.parent
    for folder in path.parents:
        if folder.name == "cache" and (folder.parent / ".work").is_dir():
            staging = folder.parent / ".work"
            break
    with NamedTemporaryFile(dir=staging, delete_on_close=False) as tmp:
        yield tmp.file
        tmp.close()
        try:
            path.hardlink_to(tmp.name)
        except FileExistsError:
            if path.is_symlink() or digest(path) != digest(Path(tmp.name)):
                message = f"Conflicting cache entry: {path}"
                raise ValueError(message) from None
