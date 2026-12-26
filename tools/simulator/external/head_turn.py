#!/usr/bin/env python3
"""Exercise the draft motion interface with a 50 Hz policy on a 500 Hz body."""

import os

import k1
import robot_pb2 as wire


def initialize(setup: wire.Setup) -> k1.Step:
    yaw = tuple(setup.joint_names).index("head_yaw")
    tick = 0
    target = wire.Actuators(mode=wire.CUSTOM)

    def step(sample: wire.Sensors) -> wire.Actuators:
        nonlocal tick
        if sample.HasField("world") or sample.HasField("match"):
            message = "Expected a motion-only session"
            raise ValueError(message)
        expected = wire.DAMPING if tick == 0 else wire.CUSTOM
        if sample.mode != expected:
            message = "Unexpected mode"
            raise ValueError(message)
        if tick == 0:
            for i, joint in enumerate(sample.joints):
                kp, kd = (80, 4) if i >= 10 else (10, 0.5)
                target.joints.add(q=joint.q, kp=kp, kd=kd)
        if tick % 10 == 0:
            target.joints[yaw].q = 0.25 if tick % 500 < 250 else -0.25
        if tick in (200, 450):
            measured = sample.joints[yaw].q
            if abs(measured - target.joints[yaw].q) > 0.1:
                message = f"Head did not follow command at tick {tick}"
                raise ValueError(message)
            print(f"Tick {tick}, measured head yaw {measured:.3f} rad")
        tick += 1
        return target

    return step


if __name__ == "__main__":
    k1.run(os.environ["SIMULATOR_SOCKET"], initialize)
