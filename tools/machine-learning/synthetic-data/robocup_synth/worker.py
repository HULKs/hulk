"""One persistent backend per process. Only the parent publishes frames."""

import ctypes
import os
import resource
import signal
import traceback
from contextlib import suppress
from importlib import import_module
from multiprocessing import Pipe, Process
from multiprocessing.connection import Connection
from pathlib import Path
from time import monotonic

from .plan import Batch, RejectedView, RetryFrame

BATCH_TIMEOUT = 30 * 60


def _serve(
    parent: int, channel: Connection, backend: str, device: int | None
) -> None:
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    _guard(parent)
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    if device is None:
        os.environ.update(CUDA_VISIBLE_DEVICES="-1", HIP_VISIBLE_DEVICES="-1")
    module = import_module(backend)
    while batch := channel.recv():
        try:
            if device is None:
                module.prepare(batch)
            else:
                module.render(batch, device)
        except Exception as error:
            if not isinstance(error, (RejectedView, RetryFrame)):
                traceback.print_exc()
            channel.send(error)
        else:
            channel.send(None)
    if device is not None:
        module.shutdown()
    os._exit(0)


def _guard(parent: int) -> None:
    """Reap even compiler descendants that create a new session."""
    libc = ctypes.CDLL(None, use_errno=True)
    signals = {signal.SIGTERM, signal.SIGCHLD}
    previous = signal.pthread_sigmask(signal.SIG_BLOCK, signals)
    # PR_SET_CHILD_SUBREAPER and PR_SET_PDEATHSIG. Only this process's
    # children can be adopted here. The coordinator can have other children.
    if libc.prctl(36, 1, 0, 0, 0) or libc.prctl(1, signal.SIGTERM, 0, 0, 0):
        raise OSError(ctypes.get_errno(), "Cannot supervise worker")
    if os.getppid() != parent:
        os._exit(1)
    guard = os.getpid()
    child = os.fork()
    if not child:
        if libc.prctl(1, signal.SIGKILL, 0, 0, 0) or os.getppid() != guard:
            os._exit(1)
        signal.pthread_sigmask(signal.SIG_SETMASK, previous)
        return
    while signal.sigwait(signals) != signal.SIGTERM:
        pid, _ = os.waitpid(child, os.WNOHANG)
        if pid:
            break
    # Each PID remains ours until we reap it. Killing a parent can transfer
    # another generation, so refresh the list after every pass.
    children = Path("/proc/thread-self/children")
    while pids := children.read_text().split():
        for pid in map(int, pids):
            os.kill(pid, signal.SIGKILL)
            os.waitpid(pid, 0)
    os._exit(0)


class WorkerLost(RetryFrame):
    """Only sealed pairs are safe to publish after an interrupted render."""


class Worker:
    def __init__(self, backend: str, device: int | None = None) -> None:
        self.backend = backend
        self.device = device
        self.process: Process | None = None
        self.channel: Connection

    def submit(self, batch: Batch) -> None:
        if self.process is None:
            self.channel, child = Pipe()
            with child:
                self.process = Process(
                    target=_serve,
                    args=(os.getpid(), child, self.backend, self.device),
                )
                self.process.start()
        self.deadline = monotonic() + BATCH_TIMEOUT
        with suppress(ConnectionError):
            self.channel.send(batch)

    def result(self) -> None:
        try:
            if not self.channel.poll(max(0, self.deadline - monotonic())):
                message = "Batch timed out"
                raise WorkerLost(message)
            error = self.channel.recv()
        except (EOFError, ConnectionError) as error:
            message = "Worker lost"
            raise WorkerLost(message) from error
        if error is not None:
            raise error

    def stop(self, *, graceful: bool = False) -> None:
        if self.process is None:
            return
        if graceful:
            with suppress(ConnectionError):
                self.channel.send(None)
                self.process.join(10)
        self.channel.close()
        if self.process.is_alive():
            self.process.terminate()
        self.process.join()
        self.process = None
