"""Small worker requests and durable frame identity."""

import json
import os
import re
from dataclasses import dataclass, field
from pathlib import Path

from pydantic import TypeAdapter

from .records import VIEWS, Frame
from .storage import content_key, digest

ARTIFACTS = {
    f"{width}x{height}/{name}"
    for width, height, _ in VIEWS
    for name in ("rgb.png", "depth.png", "segments.png", "record.json")
}


class RejectedView(Exception):
    """An unusable image needs a recorded recapture or a new scene."""

    def __init__(self, name: str, width: int, reason: str) -> None:
        super().__init__(name, width, reason)
        self.name = name
        self.width = width
        self.reason = reason


class RetryFrame(Exception):
    """Request another attempt with the same inputs in a fresh worker."""


@dataclass(frozen=True)
class Batch:
    """One appearance, with both projections of each physical scene."""

    frames: tuple[Frame, ...]
    scratch: Path
    output: Path
    records: tuple[Path, ...] = ()
    fingerprint: str = ""
    assembly: tuple[Path, ...] = ()

    def seal(self, index: int) -> None:
        """A crash can leave any prefix of a batch, even half a marker."""
        frame = self.frames[index]
        directory = self.output / frame.name
        data = checkpoint(directory, frame, self.fingerprint)
        if self.records:
            data["scene"] = self.records[index].name
        temp = self.scratch / "checksums.tmp"
        temp.write_text(json.dumps(data, sort_keys=True))
        temp.replace(directory / "checksums.json")

    @property
    def run(self) -> Path:
        return self.output.parents[2]


def checkpoint(directory: Path, frame: Frame, fingerprint: str) -> dict:
    """Recompute the digest of every image and record."""
    if directory.is_symlink() or not directory.is_dir():
        message = f"Invalid frame directory: {directory}"
        raise ValueError(message)
    files = {}
    for path in directory.rglob("*"):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            message = f"Invalid frame artifact: {path}"
            raise ValueError(message)
        if path.is_file() and path != directory / "checksums.json":
            if not path.stat().st_size:
                message = f"Empty frame artifact: {path}"
                raise ValueError(message)
            files[str(path.relative_to(directory))] = digest(path)
    if files.keys() != ARTIFACTS:
        message = (
            f"Wrong frame artifacts in {directory}: {ARTIFACTS ^ files.keys()}"
        )
        raise ValueError(message)
    return {"frame": frame.name, "inputs": fingerprint, "files": files}


def verify_checkpoint(
    directory: Path, frame: Frame, fingerprint: str, key: str = ""
) -> None:
    marker = directory / "checksums.json"
    if marker.is_symlink() or not marker.is_file():
        message = f"Missing checkpoint: {directory}"
        raise ValueError(message)
    expected = checkpoint(directory, frame, fingerprint)
    if key:
        expected["scene"] = key
    if expected != json.loads(marker.read_bytes()):
        message = f"Damaged checkpoint: {directory}"
        raise ValueError(message)


@dataclass
class Plan:
    backend: str
    fingerprint: str
    schedule: str
    frames: tuple[Frame, ...]
    scenes: dict[str, str] = field(default_factory=dict)
    history: dict[str, list[dict]] = field(default_factory=dict)
    pending: tuple[str, ...] = ()
    volumes: dict[str, str] = field(default_factory=dict)

    def __post_init__(self) -> None:
        names = {f.name for f in self.frames}
        if self.volumes.keys() != {
            f.name for f in self.frames if f.condition.venue == "capture"
        }:
            message = "Missing or unexpected capture volume"
            raise ValueError(message)
        if (
            not names
            or len(names) != len(self.frames)
            or not all(re.fullmatch(r"[a-zA-Z0-9_-]+", name) for name in names)
            or not names.issuperset(self.pending)
        ):
            message = "Expected distinct, safe frame names"
            raise ValueError(message)
        if self.scenes and (
            self.scenes.keys() != names
            or not all(
                re.fullmatch(r"[0-9a-f]{64}", key)
                for key in self.scenes.values()
            )
        ):
            message = "Invalid scene index"
            raise ValueError(message)

    def save(self, output: Path) -> None:
        data = _PLAN.dump_python(self, mode="json")
        data["checksum"] = content_key(data)
        temp = output / ".work/plan.tmp"
        temp.parent.mkdir(exist_ok=True)
        temp.unlink(missing_ok=True)
        with temp.open("x") as stream:
            json.dump(data, stream, sort_keys=True)
            stream.flush()
            os.fsync(stream.fileno())
        temp.replace(output / "plan.json")
        directory = os.open(output, os.O_DIRECTORY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)

    @classmethod
    def load(cls, output: Path) -> "Plan":
        data = json.loads((output / "plan.json").read_bytes())
        if not isinstance(data, dict) or data.pop(
            "checksum", None
        ) != content_key(data):
            message = "Plan checksum mismatch"
            raise ValueError(message)
        return _PLAN.validate_python(data)


_PLAN = TypeAdapter(Plan)
