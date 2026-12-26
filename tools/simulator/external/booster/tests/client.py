"""Run the C++ SDK client against a deterministic, unpaced socket peer."""

import os
import subprocess
import time
import unittest

import k1
import robot_pb2 as wire
from smoke import SocketHost


class BoosterTest(SocketHost):
    def start(self, action: str) -> wire.Reply:
        self.process = subprocess.Popen(  # noqa: S603 - CMake-built test binary
            [os.environ["K1_PROBE"], action],
            env={**os.environ, "SIMULATOR_SOCKET": self.path},
        )
        self.addCleanup(self.process.wait, timeout=3)
        self.addCleanup(self.process.kill)
        self.accept()
        self.match = action == "match"
        self.setup.camera_available = action == "objects"
        self.setup.match_available = self.match
        self.setup.world_available = self.match
        self.tick = 0
        self.mode = wire.DAMPING
        return self.exchange(wire.Request(setup=self.setup))

    def step(self) -> wire.Reply:
        sample = wire.Sensors(
            time_ns=25_000_000_000 + self.tick * self.setup.step_ns,
            mode=self.mode,
            imu=wire.Imu(),
            joints=[wire.JointState(q=self.tick / 100) for _ in k1.JOINTS],
        )
        if not self.tick:
            sample.buttons.add(pressed=True)
        if self.match:
            sample.world.self_pose.x = 1.25
            sample.match.whistle_times_ns.append(sample.time_ns)
            sample.match.team_packets.append(bytes([0, 3, 0, 255]))
        self.tick += 1
        reply = self.exchange(wire.Request(sequence=self.tick, sensors=sample))
        self.mode = reply.actuators.mode
        return reply

    def stop(self) -> None:
        reply = self.exchange(
            wire.Request(sequence=self.tick + 1, stop=wire.Stop())
        )
        self.assertTrue(reply.HasField("stopped"))
        self.assertEqual(self.process.wait(timeout=3), 0)

    def test_subscribe_to_objects_only(self) -> None:
        ready = self.start("objects").ready
        self.assertEqual(ready.camera_every_n_steps, 10)
        self.assertEqual(ready.camera_features, wire.OBJECTS_ONLY)
        self.stop()

    def test_mode_changes_before_first_sample_and_between_ticks(self) -> None:
        self.assertTrue(self.start("modes").HasField("ready"))
        for mode in [wire.PREPARE, wire.DAMPING, wire.DAMPING]:
            reply = self.step()
            self.assertTrue(reply.HasField("actuators"))
            self.assertEqual(reply.actuators.mode, mode)
            self.assertFalse(reply.actuators.joints)
        self.stop()

    def test_unsupported_topic_fails_setup(self) -> None:
        self.assertIn("rt/no_such_topic", self.start("topic").error)
        self.assertEqual(self.process.wait(timeout=3), 1)

    def test_callback_publishes_current_measurement(self) -> None:
        self.start("callback")
        for tick in range(12):
            self.assertAlmostEqual(
                self.step().actuators.joints[0].q, tick / 100
            )
        self.stop()

    def test_optional_match_input_and_reply(self) -> None:
        self.assertEqual(self.start("match").ready.world_every_n_steps, 10)
        output = self.step().actuators.match
        self.assertTrue(output.penalized)
        self.assertEqual(list(output.team_packets), [bytes([0, 3, 0, 255])])
        self.stop()

    def test_factory_channels_and_motor_mode(self) -> None:
        self.start("factory")
        for tick in range(3):
            reply = self.step()
            self.assertTrue(reply.HasField("actuators"), reply.error)
            self.assertAlmostEqual(reply.actuators.joints[0].q, tick / 100)
        self.stop()

    def test_two_workers_follow_simulation_time(self) -> None:
        self.start("workers")
        for tick in range(31):
            if tick == 6:
                time.sleep(0.05)
            cmd = self.step().actuators
            self.assertEqual(cmd.mode, wire.CUSTOM)
            self.assertEqual(len(cmd.joints), 22)
            self.assertAlmostEqual(cmd.joints[0].q, (tick // 10) / 10)
            self.assertEqual(cmd.led_rgb, tick // 2)
        self.stop()

    def test_command_expires_at_20_simulated_ms(self) -> None:
        self.start("expire")
        for _ in range(10):
            self.assertEqual(len(self.step().actuators.joints), 22)
        self.assertIn("expired Custom joint packet", self.step().error)
        self.assertEqual(self.process.wait(timeout=3), 1)

    def test_strict_client_requires_a_packet_every_tick(self) -> None:
        self.start("strict")
        self.assertEqual(len(self.step().actuators.joints), 22)
        self.assertIn("expired Custom joint packet", self.step().error)
        self.assertEqual(self.process.wait(timeout=3), 1)

    def test_damping_discards_custom_target(self) -> None:
        self.start("switch")
        self.assertEqual(self.step().actuators.mode, wire.CUSTOM)
        self.assertEqual(self.step().actuators.mode, wire.DAMPING)
        self.assertIn("missing Custom joint packet", self.step().error)
        self.assertEqual(self.process.wait(timeout=3), 1)


if __name__ == "__main__":
    unittest.main()
