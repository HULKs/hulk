"""Reference client for the draft K1 protocol. Generate robot_pb2 first."""

import socket
from collections.abc import Callable
from contextlib import suppress
from typing import BinaryIO

import robot_pb2 as wire

VERSION = 1
MAX_FRAME = 1 << 20
JOINTS = (
    "head_yaw",
    "head_pitch",
    "left_shoulder_pitch",
    "left_shoulder_roll",
    "left_elbow_pitch",
    "left_elbow_yaw",
    "right_shoulder_pitch",
    "right_shoulder_roll",
    "right_elbow_pitch",
    "right_elbow_yaw",
    "left_hip_pitch",
    "left_hip_roll",
    "left_hip_yaw",
    "left_knee_pitch",
    "left_ankle_pitch",
    "left_ankle_roll",
    "right_hip_pitch",
    "right_hip_roll",
    "right_hip_yaw",
    "right_knee_pitch",
    "right_ankle_pitch",
    "right_ankle_roll",
)

Step = Callable[[wire.Sensors], wire.Actuators]


def _require(condition: bool, message: str) -> None:  # noqa: FBT001
    if not condition:
        raise ValueError(message)


def _read(stream: BinaryIO, size: int) -> bytes:
    data = stream.read(size)
    _require(len(data) == size, "Simulator disconnected")
    return data


def _receive(stream: BinaryIO, sequence: int) -> wire.Request:
    size = int.from_bytes(_read(stream, 4), "big")
    _require(0 < size <= MAX_FRAME, "Invalid request length")
    request = wire.Request.FromString(_read(stream, size))
    _require(request.sequence == sequence, "Unexpected request sequence")
    return request


def _send(sock: socket.socket, reply: wire.Reply) -> None:
    data = reply.SerializeToString()
    _require(len(data) <= MAX_FRAME, "Reply exceeds frame limit")
    sock.sendall(len(data).to_bytes(4, "big") + data)


def _start(
    setup: wire.Setup,
    initialize: Callable[[wire.Setup], Step],
    world_period: int,
    camera_period: int,
) -> Step:
    _require(setup.version == VERSION, "Unsupported K1 version")
    _require(setup.step_ns == 2_000_000, "Unsupported K1 period")
    _require(tuple(setup.joint_names) == JOINTS, "Unexpected K1 joint order")
    _require(
        not world_period or setup.world_available, "World data unavailable"
    )
    _require(not camera_period or setup.camera_available, "Camera unavailable")
    return initialize(setup)


def run(
    path: str,
    initialize: Callable[[wire.Setup], Step],
    *,
    world_every_n_steps: int = 0,
    camera_every_n_steps: int = 0,
    camera_features: int | None = None,
) -> None:
    """Connect one player. The simulator owns the clock and calls step."""
    with socket.socket(socket.AF_UNIX) as sock:
        sock.connect(path)
        with sock.makefile("rb") as stream:
            sequence = 0
            try:
                request = _receive(stream, sequence)
                _require(request.HasField("setup"), "Expected Setup")
                step = _start(
                    request.setup,
                    initialize,
                    world_every_n_steps,
                    camera_every_n_steps,
                )
                ready = wire.Ready(
                    version=VERSION,
                    world_every_n_steps=world_every_n_steps,
                    camera_every_n_steps=camera_every_n_steps,
                    camera_features=camera_features,
                )
                _send(sock, wire.Reply(sequence=sequence, ready=ready))
                setup_period = request.setup.step_ns
                previous = None
                while True:
                    sequence += 1
                    request = _receive(stream, sequence)
                    if request.HasField("stop"):
                        stopped = wire.Stopped()
                        _send(
                            sock, wire.Reply(sequence=sequence, stopped=stopped)
                        )
                        return
                    _require(
                        len(request.sensors.joints) == len(JOINTS),
                        "Expected 22 serial joint samples",
                    )
                    now = request.sensors.time_ns
                    _require(
                        previous is None or now == previous + setup_period,
                        "Unexpected simulation clock increment",
                    )
                    previous = now
                    commands = step(request.sensors)
                    _send(
                        sock, wire.Reply(sequence=sequence, actuators=commands)
                    )
            except Exception as error:
                message = str(error) or type(error).__name__
                with suppress(OSError, ValueError):
                    _send(sock, wire.Reply(sequence=sequence, error=message))
                raise
