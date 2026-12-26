#!/usr/bin/env python3
"""Fault injection and timing trace for the Rust external driver tests."""

import os
import socket
import time
from pathlib import Path

import k1
import robot_pb2 as wire


def make_ready(action: str) -> wire.Ready:
    ready = wire.Ready(
        version=1,
        world_every_n_steps=int(action == "world"),
        camera_every_n_steps=int(action == "camera"),
    )
    if action == "features":
        ready.camera_features = 99
    return ready


def main() -> None:
    action = Path("action").read_text()
    with (
        Path("trace").open("a", buffering=1) as trace,
        socket.socket(socket.AF_UNIX) as sock,
    ):
        sock.connect(os.environ["SIMULATOR_SOCKET"])
        stream = sock.makefile("rb")
        request = k1._receive(stream, 0)
        if request.setup.world_available:
            message = "World access enabled for motion test"
            raise ValueError(message)
        print("start", os.getpid(), file=trace)
        ready = make_ready(action)
        k1._send(sock, wire.Reply(ready=ready))
        seq = 0
        while True:
            seq += 1
            request = k1._receive(stream, seq)
            if request.HasField("stop"):
                print("stop", file=trace)
                k1._send(sock, wire.Reply(sequence=seq, stopped=wire.Stopped()))
                if action == "hang_exit":
                    time.sleep(30)
                return
            sample = request.sensors
            print(sample.time_ns, sample.mode, len(sample.buttons), file=trace)
            if action == "debugger" and seq == 1:
                time.sleep(1.2)
            if action == "timeout":
                time.sleep(30)
            if action == "disconnect":
                return
            if action == "oversized":
                sock.sendall((k1.MAX_FRAME + 1).to_bytes(4, "big"))
                return
            cmd = wire.Actuators(mode=wire.CUSTOM)
            for joint in sample.joints:
                cmd.joints.add(q=joint.q, kp=-1 if action == "negative" else 10)
            reply_seq = seq - 1 if action == "stale" else seq
            k1._send(sock, wire.Reply(sequence=reply_seq, actuators=cmd))


if __name__ == "__main__":
    main()
