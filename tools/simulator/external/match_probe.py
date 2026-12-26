#!/usr/bin/env python3
"""Exercise both halves of a 1v1 match against HULK."""

import os
import struct
from pathlib import Path

import k1
import robot_pb2 as wire


def check_world(sample: wire.Sensors, tick: int) -> None:
    k1._require(sample.HasField("match"), "missing match input")
    k1._require(
        sample.HasField("world") == (tick % 10 == 0), "wrong world cadence"
    )
    k1._require(
        sample.HasField("camera") == (tick % 25 == 0), "wrong camera cadence"
    )
    if sample.HasField("camera"):
        camera = sample.camera
        k1._require(not camera.markings, "received unsubscribed markings")
        k1._require(
            camera.time_ns == sample.time_ns
            and (camera.width, camera.height) == (640, 544)
            and camera.fx == camera.fy > 0,
            "invalid camera frame",
        )
    if not sample.HasField("world"):
        return
    frame = sample.world
    k1._require(
        len(frame.others) == 1 and frame.HasField("ball"),
        "missing player or ball",
    )
    other = frame.others[0]
    k1._require(
        (other.team, other.player) == (24, 1), "other player lost its identity"
    )
    if tick == 0:
        k1._require(
            frame.self_pose.x < -1 and other.pose.x > 1,
            "wrong field frame after spawn",
        )


def initialize(setup: wire.Setup) -> k1.Step:
    k1._require(
        setup.match_available
        and setup.camera_available
        and (setup.team, setup.player) == (5, 1),
        "unexpected external match slot",
    )
    tick = 0
    penalized = initialized = False
    print("start", file=trace)

    def step(sample: wire.Sensors) -> wire.Actuators:
        nonlocal tick, penalized, initialized
        check_world(sample, tick)
        tick += 1
        for edge in sample.buttons:
            print("button", edge.button, edge.pressed, file=trace)
        for when in sample.match.whistle_times_ns:
            print("whistle", when, sample.time_ns, file=trace)
        k1._require(
            not sample.match.team_packets, "opponent or looped-back team packet"
        )
        output = wire.Actuators(mode=wire.PREPARE)
        if tick == 1:
            output.match.team_packets.append(b"test")
        for packet in sample.match.game_controller:
            k1._require(
                len(packet) == 158
                and packet[:4] == b"RGme"
                and packet[4] == 20,
                "invalid GameController packet",
            )
            offset = 88 if packet[12] else 18
            k1._require(
                packet[offset] == setup.team,
                "unexpected side or HULK translation",
            )
            penalized = packet[offset + 10] != 0
            initialized = not packet[12] and packet[10] == 0
            print("state", packet[12], packet[10], penalized, file=trace)
            output.match.game_controller_return = struct.pack(
                "<4sBBBB6f",
                b"RGrt",
                4,
                setup.player,
                setup.team,
                0,
                0,
                0,
                0,
                -1,
                0,
                0,
            )
        output.match.penalized = penalized
        output.match.second_half_initialized = initialized
        return output

    return step


if __name__ == "__main__":
    with Path("match.log").open("a", buffering=1) as trace:
        k1.run(
            os.environ["SIMULATOR_SOCKET"],
            initialize,
            world_every_n_steps=10,
            camera_every_n_steps=25,
            camera_features=wire.OBJECTS_ONLY,
        )
