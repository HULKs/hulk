"""Exercise a K1 client over a local socket without running the simulator."""

import socket
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import k1
import robot_pb2 as wire


def hold_pose(_setup: wire.Setup) -> k1.Step:
    def step(sensors: wire.Sensors) -> wire.Actuators:
        return wire.Actuators(
            mode=wire.CUSTOM,
            joints=[
                wire.JointCommand(q=j.q, kp=10, kd=1) for j in sensors.joints
            ],
        )

    return step


class SocketHost(unittest.TestCase):
    def setUp(self) -> None:
        directory = self.enterContext(tempfile.TemporaryDirectory())
        path = str(Path(directory) / "robot")
        server = self.enterContext(socket.socket(socket.AF_UNIX))
        server.bind(path)
        server.listen(1)
        server.settimeout(3)
        self.path = path
        self.server = server
        self.setup = wire.Setup(
            version=1,
            team=5,
            player=1,
            step_ns=2_000_000,
            joint_names=k1.JOINTS,
        )

    def accept(self) -> None:
        self.sock = self.enterContext(self.server.accept()[0])
        self.sock.settimeout(3)
        self.stream = self.enterContext(self.sock.makefile("rb"))

    def exchange(self, request: wire.Request) -> wire.Reply:
        payload = request.SerializeToString()
        self.sock.sendall(len(payload).to_bytes(4, "big") + payload)
        size = int.from_bytes(self.stream.read(4), "big")
        self.assertTrue(0 < size <= k1.MAX_FRAME)
        reply = wire.Reply.FromString(self.stream.read(size))
        self.assertEqual(reply.sequence, request.sequence)
        return reply


class CameraTest(SocketHost):
    def test_markings_only(self) -> None:
        self.setup.camera_available = True
        threads = self.enterContext(ThreadPoolExecutor(1))
        client = threads.submit(
            k1.run,
            self.path,
            hold_pose,
            camera_every_n_steps=10,
            camera_features=wire.MARKINGS_ONLY,
        )
        self.accept()
        ready = self.exchange(wire.Request(setup=self.setup)).ready
        self.assertEqual(ready.camera_features, wire.MARKINGS_ONLY)
        self.assertEqual(ready.camera_every_n_steps, 10)
        self.exchange(wire.Request(sequence=1, stop=wire.Stop()))
        client.result(timeout=3)


class ClientTest(SocketHost):
    def setUp(self) -> None:
        super().setUp()
        threads = self.enterContext(ThreadPoolExecutor(1))
        self.client = threads.submit(k1.run, self.path, hold_pose)
        self.accept()

    def test_control(self) -> None:
        ready = self.exchange(wire.Request(setup=self.setup)).ready
        self.assertEqual(ready.version, 1)
        self.assertEqual(ready.world_every_n_steps, 0)
        self.assertEqual(ready.camera_every_n_steps, 0)
        self.assertFalse(ready.HasField("camera_features"))
        for i in range(2):
            sensors = wire.Sensors(
                time_ns=i * self.setup.step_ns, imu=wire.Imu()
            )
            for index in range(22):
                sensors.joints.add(q=(index + i) / 100)
            reply = self.exchange(wire.Request(sequence=i + 1, sensors=sensors))
            self.assertEqual(reply.actuators.mode, wire.CUSTOM)
            self.assertEqual(
                [j.q for j in reply.actuators.joints],
                [j.q for j in sensors.joints],
            )
        reply = self.exchange(wire.Request(sequence=3, stop=wire.Stop()))
        self.assertTrue(reply.HasField("stopped"))
        self.client.result(timeout=3)

    def test_skipped_tick(self) -> None:
        self.exchange(wire.Request(setup=self.setup))
        sample = wire.Sensors(
            time_ns=50_000_000, joints=[wire.JointState() for _ in k1.JOINTS]
        )
        self.exchange(wire.Request(sequence=1, sensors=sample))
        sample.time_ns += 2 * self.setup.step_ns
        reply = self.exchange(wire.Request(sequence=2, sensors=sample))
        self.assertIn("clock", reply.error)
        with self.assertRaises(ValueError):
            self.client.result(timeout=3)

    def test_wrong_order(self) -> None:
        self.setup.joint_names.reverse()
        reply = self.exchange(wire.Request(setup=self.setup))
        self.assertIn("joint order", reply.error)
        with self.assertRaises(ValueError):
            self.client.result(timeout=3)


if __name__ == "__main__":
    unittest.main()
