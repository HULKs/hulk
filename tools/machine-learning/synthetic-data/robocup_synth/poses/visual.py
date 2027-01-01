"""Support geometry and offline checks on the evaluated K1 Blender master."""

from dataclasses import dataclass
from pathlib import Path

import numpy as np
from scipy.spatial import ConvexHull
from scipy.spatial.transform import Rotation

# Two millimetres of compliance at a surface, including the turf.
TOLERANCE = 0.002


def hull(points: np.ndarray) -> np.ndarray:
    return points[ConvexHull(points).vertices]


def support_normal(points: np.ndarray) -> np.ndarray:
    """Inward normal of the lower hull face under the trunk origin."""
    planes = ConvexHull(points).equations
    lower = planes[planes[:, -2] < 0]
    # The highest lower bound at the origin supports the body on both sides.
    face = lower[np.argmax(-lower[:, -1] / lower[:, -2])]
    return -face[:-1]


def separated(a: np.ndarray, b: np.ndarray) -> bool:
    """Find a separating plane by approaching the closest pair of points.

    An axis is a certificate even if the closest points haven't converged.
    Reject ambiguous pairs conservatively at the iteration limit.
    """
    delta = a.mean(axis=0) - b.mean(axis=0)
    for _ in range(32):
        length = np.linalg.norm(delta)
        if length < 1e-10:
            return False
        axis = delta / length
        support = a[(a @ axis).argmin()] - b[(b @ axis).argmax()]
        if support @ axis >= -2 * TOLERANCE:
            return True
        step = support - delta
        delta += step * min(1.0, -(step @ delta) / (step @ step))
    return False


def collision_pairs(parents: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    # Adjacent links and those sharing a joint housing have nested shells.
    edges = np.eye(len(parents) + 1, dtype=bool)
    edges[parents, np.arange(1, len(edges))] = True
    adjacent = edges | edges.T
    first, second = np.nonzero(np.triu(~(adjacent @ adjacent), 1))
    return first, second


def clear(
    links: list[np.ndarray],
    lower: np.ndarray,
    upper: np.ndarray,
    pairs: tuple[np.ndarray, np.ndarray],
) -> bool:
    a, b = pairs
    overlap = np.minimum(upper[a], upper[b]) - np.maximum(lower[a], lower[b])
    possible = np.flatnonzero((overlap > 2 * TOLERANCE).all(axis=1))
    return all(separated(links[a[i]], links[b[i]]) for i in possible)


def transform(frame: np.ndarray, points: np.ndarray) -> np.ndarray:
    return points @ frame[:3, :3].T + frame[:3, 3]


@dataclass
class Cable:
    parent: int
    target: int
    bind: np.ndarray
    points: np.ndarray
    weights: np.ndarray
    radius: float

    def floor(self, frames: np.ndarray) -> float:
        fixed = frames[self.parent][2]
        moved = frames[self.target][2] @ self.bind
        z = self.points @ fixed[:3] + fixed[3]
        end = self.points @ moved[:3] + moved[3]
        return float((z + self.weights * (end - z)).min() - self.radius)


@dataclass
class Drive:
    shin: int
    foot: int
    pivots: np.ndarray
    crank: np.ndarray
    shaft: np.ndarray

    def floor(self, frames: np.ndarray) -> float:
        """Solve the fixed length in shin space on the saved crank branch."""
        pivot, bearing, socket, anchor = self.pivots
        shin = frames[self.shin]
        tip = transform(frames[self.foot], anchor)
        span = shin[:3, :3].T @ (tip - shin[:3, 3]) - pivot
        arm = bearing - pivot
        rod = socket - bearing
        # Expand |span - Ry(angle) arm|² = |rod|².
        x, y, z = arm
        cosine = x * span[0] + z * span[2]
        sine = z * span[0] - x * span[2]
        projection = (arm @ arm + span @ span - rod @ rod) / 2 - y * span[1]
        radius = np.hypot(sine, cosine)
        if abs(projection) > radius or radius == 0:
            return -np.inf
        branch = z * (socket[0] - pivot[0]) - x * (socket[2] - pivot[2])
        angle = np.arctan2(sine, cosine) - np.copysign(
            np.arccos(projection / radius), branch
        )
        turn = Rotation.from_euler("y", angle).as_matrix()
        crank = (self.crank - pivot) @ turn.T + pivot
        end = pivot + turn @ arm
        # Bound all twists of the shaft about its tracking axis.
        along = rod / np.linalg.norm(rod)
        offset = self.shaft - bearing
        distance = offset @ along
        radial = np.linalg.norm(offset - distance[:, None] * along, axis=1)
        slope = (tip[2] - transform(shin, end)[2]) / np.linalg.norm(rod)
        low = (
            transform(shin, end)[2]
            + slope * distance
            - np.sqrt(max(0.0, 1 - slope * slope)) * radial
        )
        return float(min(transform(shin, crank)[:, 2].min(), low.min()))


class Rig:
    def __init__(self, path: Path) -> None:
        with np.load(path) as data:
            self.names = tuple(data["names"].tolist())
            self.limits = data["limits"]
            self.parents = data["parents"]
            self.axes = data["axes"]
            self.offsets = data["offsets"]
            self.hulls = [
                hull(data[f"link{i}"]) for i in range(len(self.names) + 1)
            ]
            self.cables = [
                Cable(
                    int(data[f"cable{i}_parent"]),
                    int(data[f"cable{i}_target"]),
                    data[f"cable{i}_bind"],
                    data[f"cable{i}_points"],
                    data[f"cable{i}_weights"],
                    float(data[f"cable{i}_radius"]),
                )
                for i in range(4)
            ]
            self.drives = []
            for i, side in enumerate(("Left", "Left", "Right", "Right")):
                self.drives.append(
                    Drive(
                        self.names.index(side + "_Knee_Pitch") + 1,
                        self.names.index(side + "_Ankle_Roll") + 1,
                        data[f"drive{i}"],
                        hull(data[f"crank{i}"]),
                        hull(data[f"shaft{i}"]),
                    )
                )
        self.pairs = collision_pairs(self.parents)
        self.feet = [
            self.names.index(side + "_Ankle_Roll") + 1
            for side in ("Left", "Right")
        ]

    def frames(self, root: np.ndarray, joints: np.ndarray) -> np.ndarray:
        frames = np.tile(np.eye(4), (len(self.names) + 1, 1, 1))
        frames[0] = root
        frames[1:, :3, 3] = self.offsets
        frames[1:, :3, :3] = Rotation.from_rotvec(
            self.axes * joints[:, None]
        ).as_matrix()
        for i, parent in enumerate(self.parents, 1):
            frames[i] = frames[parent] @ frames[i]
        return frames

    def lying_rotation(self, joints: np.ndarray, direction: int) -> np.ndarray:
        """Rest the body on a supporting edge spanning the trunk origin."""
        axis = "x" if direction < 2 else "y"
        sign = (-1) ** direction
        vertical = Rotation.from_euler(axis, sign * np.pi / 2).as_matrix()[2]
        frames = self.frames(np.eye(4), joints)
        points = np.vstack(
            [transform(t, v) for t, v in zip(frames, self.hulls, strict=True)]
        )
        section = np.column_stack((points[:, 2], points @ vertical))
        a, b = support_normal(section)
        return Rotation.from_euler(axis, sign * np.arctan2(b, a)).as_matrix()

    def admit(
        self, root: np.ndarray, joints: np.ndarray, *, static: bool
    ) -> np.ndarray | None:
        """Ground static poses and return the admitted link frames."""
        if not (
            (self.limits[:, 0] <= joints) & (joints <= self.limits[:, 1])
        ).all():
            return None
        frames = self.frames(root, joints)
        links = [
            (t[:3, :3] @ v.T + t[:3, 3, None]).T
            for t, v in zip(frames, self.hulls, strict=True)
        ]
        lower = np.array([points.min(axis=0) for points in links])
        floor = lower[:, 2].min()
        # Allow brief flight while excluding launches during get-up.
        if not static and (floor < -TOLERANCE or floor > 0.02):
            return None
        upper = np.array([points.max(axis=0) for points in links])
        if not clear(links, lower, upper, self.pairs):
            return None
        if static:
            frames[:, 2, 3] += 0.001 - floor
        if any(
            part.floor(frames) < -TOLERANCE
            for part in self.drives + self.cables
        ):
            return None
        return frames
