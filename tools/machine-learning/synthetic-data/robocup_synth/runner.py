"""Render one range of a frozen population on one device."""

import errno
import fcntl
import os
import shutil
import sys
import time
from collections import Counter, defaultdict, deque
from collections.abc import Generator
from contextlib import ExitStack, contextmanager, suppress
from itertools import batched
from pathlib import Path
from tempfile import mkdtemp
from typing import IO

from . import population
from .inputs import Inputs
from .plan import Batch, Plan, RejectedView, RetryFrame, verify_checkpoint
from .scene.schedule import BATCH_SIZE, CAPTURE_BATCH_SIZE
from .worker import Worker, WorkerLost


def _claim(file: IO, start: int = 0, stop: int | None = None) -> None:
    # Each byte represents a possible first pair. Zero length locks to EOF.
    length = stop - start if stop is not None else 0
    fcntl.lockf(file, fcntl.LOCK_EX | fcntl.LOCK_NB, length, start)


@contextmanager
def locked(output: Path, *, release: bool = True) -> Generator[None]:
    """Serialize plan edits. Release also needs every rendering range."""
    fd = os.open(output, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | (fcntl.LOCK_NB if release else 0))
        marker = output / ".planning"
        if release and marker.exists():
            with marker.open("r+") as file:
                _claim(file)
        yield
    except BlockingIOError as error:
        message = f"Another command is using {output}"
        raise RuntimeError(message) from error
    finally:
        os.close(fd)


def _staging(output: Path) -> None:
    if any(
        (output / name).is_symlink()
        for name in ("plan.json", "frames", ".work", "cache", ".planning")
    ):
        message = f"Unexpected link in {output}"
        raise ValueError(message)
    marker = output / ".planning"
    work = output / ".work"
    manifest = output / "plan.json"
    if not manifest.exists():
        scratch = {marker, output / "cache", work}
        allowed = scratch if marker.exists() else set()
        if set(output.iterdir()) - allowed:
            message = f"Missing plan in nonempty directory: {output}"
            raise ValueError(message)
    if work.exists():
        # Closing this file releases the whole-run claim before range selection.
        with marker.open("a+") as file, suppress(BlockingIOError):
            _claim(file)
            if manifest.exists():
                Plan.load(output)  # Protect unrelated scratch on invalid runs.
            shutil.rmtree(work)


def _groups(
    plan: Plan, pairs: population.Pairs, indices: range
) -> Generator[tuple[str, ...]]:
    groups = defaultdict(list)
    for frame in plan.frames:
        name = frame.name
        # A camera may change volumes, but must never change range owners.
        history = plan.history.get(name)
        volume = (
            history[0]["before_volume"]
            if history and name not in pairs
            else plan.volumes.get(name)
        )
        groups[frame.group, pairs.get(name), volume].append(name)
    positions = {f.name: i for i, f in enumerate(plan.frames)}
    for (_, _, volume), group in groups.items():
        size = CAPTURE_BATCH_SIZE if volume else BATCH_SIZE
        for names in batched(group, size):
            if positions[names[0]] in indices:
                yield from _volumes(plan, names)


def _volumes(plan: Plan, names: tuple[str, ...]) -> Generator[tuple[str, ...]]:
    volumes = defaultdict(list)
    for name in names:
        volumes[plan.volumes.get(name)].append(name)
    yield from map(tuple, volumes.values())


def _pending(
    output: Path, plan: Plan, groups: list[tuple[str, ...]]
) -> set[str]:
    finished = output / "frames"
    finished.mkdir(exist_ok=True)
    for entry in finished.iterdir():
        if entry.is_symlink() or entry.name not in plan.scenes:
            message = f"Unexpected checkpoint: {entry}"
            raise ValueError(message)
    pending = {name for group in groups for name in group}
    for frame in plan.frames:
        name = frame.name
        path = finished / name
        if name in pending and path.exists():
            verify_checkpoint(path, frame, plan.fingerprint, plan.scenes[name])
            pending.remove(name)
    return pending


def _publish(batch: Batch, pending: set[str], *, partial: bool) -> None:
    for frame in batch.frames:
        folder = batch.output / frame.name
        if (folder / "checksums.json").is_file():
            folder.rename(batch.run / "frames" / frame.name)
            pending.remove(frame.name)
        elif not partial:
            message = f"Missing checkpoint: {folder}"
            raise RuntimeError(message)


class _Run:
    def __init__(
        self, output: Path, plan: Plan, pairs: population.Pairs, indices: range
    ) -> None:
        self.output, self.plan, self.pairs = output, plan, pairs
        groups = list(_groups(plan, pairs, indices))
        self.pending = _pending(output, plan, groups)
        self.frames = {f.name: f for f in plan.frames}
        self.todo = deque(g for g in groups if self.pending.intersection(g))
        self.streak = 0
        self.losses = Counter()
        self.prepared: deque[tuple[tuple[str, ...], Batch, Worker]] = deque()

    def retry(
        self, batch: Batch, names: tuple[str, ...], error: RetryFrame
    ) -> None:
        if isinstance(error, WorkerLost):
            _publish(batch, self.pending, partial=True)
        self.losses[names] += 1
        detail = str(error)
        path = batch.scratch / "native.log"
        with suppress(OSError), path.open("rb") as log:
            log.seek(max(0, os.fstat(log.fileno()).st_size - 8192))
            detail += "\n" + "\n".join(
                log.read().decode(errors="replace").splitlines()[-20:]
            )
        if self.losses[names] == 3 and self.pending.intersection(names):
            message = f"Failed three times: {names}\n{detail}"
            raise RuntimeError(message) from error
        print(detail, file=sys.stderr)

    def reject(
        self, batch: Batch, names: tuple[str, ...], error: RejectedView
    ) -> None:
        before = len(self.pending)
        name = error.name
        if name not in names or name not in self.pending:
            raise ValueError(name) from error
        if name not in self.pairs:
            _publish(batch, self.pending, partial=True)
        owner = self.pairs.get(name, (name,))[0]
        if owner not in self.plan.history:
            self.streak = 1 if len(self.pending) < before else self.streak + 1
            if self.streak >= 3:
                message = f"Rejected three new scenes in a row: {error}"
                raise RuntimeError(message) from error
        with locked(self.output, release=False):
            self.plan = population.redraw(
                self.output, (name,), error.reason, width=error.width
            )
        self.frames = {f.name: f for f in self.plan.frames}
        self.pending.update(self.pairs.get(name, (name,)))

    def batch(self, names: tuple[str, ...]) -> Batch:
        rows = tuple(self.frames[n] for n in names if n in self.pending)
        root = Path(mkdtemp(dir=self.output / ".work"))
        (root / "scratch").mkdir()
        (root / "output").mkdir()
        cache = self.output / "cache/scenes"
        records = tuple(cache / self.plan.scenes[f.name] for f in rows)
        assembly = tuple(cache / self.plan.scenes[n] for n in names)
        return Batch(
            rows,
            root / "scratch",
            root / "output",
            records,
            self.plan.fingerprint,
            assembly if records != assembly else (),
        )

    def prepare(self, worker: Worker) -> None:
        if self.todo:
            names = self.todo.popleft()
            batch = self.batch(names)
            worker.submit(batch)
            self.prepared.append((names, batch, worker))

    def render(self, device: int, planners: int) -> None:
        cpu = [Worker(self.plan.backend) for _ in range(planners)]
        gpu = Worker(self.plan.backend, device)
        total = len(self.pending)
        start = time.monotonic()
        try:
            for worker in cpu:
                self.prepare(worker)
            while self.prepared:
                names, batch, planner = self.prepared.popleft()
                active = planner
                before = len(self.pending)
                try:
                    planner.result()
                    active = gpu
                    gpu.submit(batch)
                    self.prepare(planner)
                    gpu.result()
                    _publish(batch, self.pending, partial=False)
                except RetryFrame as error:
                    active.stop()
                    self.retry(batch, names, error)
                except RejectedView as error:
                    self.reject(batch, names, error)
                shutil.rmtree(batch.output.parent)
                for group in _volumes(self.plan, names):
                    if self.pending.intersection(group):
                        self.todo.appendleft(group)
                if not any(w is planner for _, _, w in self.prepared):
                    self.prepare(planner)
                if len(self.pending) < before:
                    self.streak = 0
                    done = total - len(self.pending)
                    rate = done * 3600 / (time.monotonic() - start)
                    print(
                        f"{done}/{total} pairs, {rate:.0f}/h", file=sys.stderr
                    )
        finally:
            for worker in cpu:
                worker.stop()
            gpu.stop(graceful=not self.pending)


def run(
    output: Path,
    inputs: Inputs,
    *,
    backend: str,
    device: int = 0,
    planners: int = 2,
    start: int = 0,
    stop: int | None = None,
    smoke: bool = False,
) -> None:
    invalid_range = start < 0 or (stop is not None and stop <= start)
    if device < 0 or planners < 1 or invalid_range:
        message = "Invalid device, planner count or pair range"
        raise ValueError(message)
    try:
        output.mkdir(parents=True, exist_ok=True)
        marker = output / ".planning"
        with ExitStack() as stack:
            with locked(output, release=False):
                _staging(output)
                if shutil.disk_usage(output).free < 5 * 2**30:
                    message = f"Need 5 GiB free disk space at {output}"
                    raise RuntimeError(message)
                file = stack.enter_context(marker.open("a+"))
                try:
                    _claim(file, start, stop)
                except BlockingIOError as error:
                    message = f"Range overlaps another command in {output}"
                    raise RuntimeError(message) from error
                (output / ".work").mkdir(exist_ok=True)
                plan, pairs = population.open_plan(
                    output, inputs, backend, smoke=smoke, workers=planners
                )
                population.save_inputs(output, inputs)
            indices = range(
                start, stop if stop is not None else len(plan.frames)
            )
            _Run(output, plan, pairs, indices).render(device, planners)
            with locked(output, release=False), file, suppress(BlockingIOError):
                _claim(file)
                shutil.rmtree(output / ".work")
                marker.unlink()
    except OSError as error:
        if error.errno in (errno.ENOSPC, errno.EDQUOT):
            raise OSError(
                error.errno,
                f"Disk or quota full under {output}. Resume after cleanup.",
            ) from error
        raise
