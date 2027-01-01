"""Space shared by hall construction, furniture and the crowd, in metres."""

from math import pi

import numpy as np

from ...assets import Lookup
from ...fields import FIELDS

GROUND = -0.005
STEP = 0.03


def rectangle(x0: float, y0: float, x1: float, y1: float) -> np.ndarray:
    return np.array([[x0, y0], [x1, y0], [x1, y1], [x0, y1]], float)


def footprint(
    bounds: list | np.ndarray, pos: list | tuple | np.ndarray, yaw: float
) -> np.ndarray:
    low, high = bounds
    c, s = np.cos(yaw), np.sin(yaw)
    return rectangle(*low[:2], *high[:2]) @ [[c, s], [-s, c]] + pos[:2]


def _contains(boxes: np.ndarray, seat: np.ndarray) -> np.ndarray:
    edges = np.roll(boxes, -1, axis=1) - boxes
    delta = seat[:2] - boxes
    cross = edges[..., 0] * delta[..., 1] - edges[..., 1] * delta[..., 0]
    return (cross >= 0).all(1) | (cross <= 0).all(1)


def intersects(body: np.ndarray, boxes: np.ndarray, gap: float) -> bool:
    """Oriented rectangles overlap unless a separating edge exists."""
    for box in boxes:
        edges = np.vstack((body[1:3] - body[:2], box[1:3] - box[:2]))
        axes = edges[:, ::-1] * [-1, 1]
        axes /= np.linalg.norm(axes, axis=1, keepdims=True)
        a, b = body @ axes.T, box @ axes.T
        if ((a.max(0) + gap > b.min(0)) & (b.max(0) + gap > a.min(0))).all():
            return True
    return False


class Floor:
    """Append-only rectangle index with a wall margin and named reservations."""

    def __init__(self, rect: list, margin: float = 0.3) -> None:
        low, high = np.reshape(rect, (2, 2))
        self.low, self.high = low + margin, high - margin
        self.names: list[str | None] = []
        self.supports: set[int] = set()
        self.boxes = np.empty((64, 4, 2))
        self.limits = np.empty((64, 2, 2))

    def take(
        self,
        polygon: np.ndarray,
        name: str | None = None,
        *,
        support: bool = False,
    ) -> None:
        i = len(self.names)
        if support:
            self.supports.add(i)
        if i == len(self.boxes):
            self.boxes = np.concatenate([self.boxes] * 2)
            self.limits = np.concatenate([self.limits] * 2)
        self.boxes[i] = polygon
        self.limits[i] = polygon.min(0), polygon.max(0)
        self.names.append(name)

    def free(
        self,
        body: np.ndarray,
        clearance: float = 0.02,
        *,
        ignore: tuple = (),
        seat: np.ndarray | None = None,
        edge: float = 0,
    ) -> bool:
        low, high = body.min(0), body.max(0)
        if (low < self.low + edge).any() or (high > self.high - edge).any():
            return False
        # Reject distant obstacles before testing rotated edges.
        start, end = self.limits[: len(self.names)].transpose(1, 0, 2)
        near = (start < high + clearance) & (end > low - clearance)
        indices = np.flatnonzero(near.all(1))
        if ignore:
            skip = set(ignore) - {None}
            indices = [i for i in indices if self.names[i] not in skip]
        boxes = self.boxes[indices]
        if seat is not None and len(boxes):
            below = _contains(boxes, np.asarray(seat))
            boxes = boxes[~(below & [i in self.supports for i in indices])]
        return not intersects(body, boxes, clearance)


def equipment(hall: dict, record: Lookup) -> list[tuple[str, np.ndarray]]:
    """Tape and thin cables can be stepped on, power strips cannot."""
    return [
        (name, footprint(record(name).bounds, [x, y], yaw))
        for name, x, y, yaw in hall["dressing"]
        if record(name).bounds[1][2] > STEP
    ]


def floor_for(
    layout: dict, record: Lookup, *, building: bool = False, pitch: bool = True
) -> Floor:
    """During furnishing reserve future seats. Afterwards use actual chairs."""
    hall = layout["hall"]
    floor = Floor(hall["rect"], 0 if building else 0.3)
    x, y = FIELDS[layout["field"]].extent
    if pitch:
        floor.take(rectangle(-x, -y, x, y))
    for center in hall["neighbours"]:
        floor.take(rectangle(-x, -y, x, y) + center)
    for p in layout["instances"]:
        if p["kind"] != "floor" and (building or p["kind"] != "person"):
            floor.take(np.array(p["footprint"]), p["id"])
    for _, polygon in hall["structure"]:
        floor.take(np.array(polygon))
    if building:
        floor.take(rectangle(-x - 4.3, -1.3, -x - 2.7, 1.3))
        floor.take(rectangle(-1.7, -y - 2.1, 1.7, -y - 0.05))
    else:
        for name, box in equipment(hall, record):
            floor.take(box, support=name == "bleacher")
    return floor


def seat_people(layout: dict, record: Lookup) -> tuple[list[dict], list[dict]]:
    """Replace placeholders with independent seats and slots."""
    slots: list[dict] = []
    kept: list[dict] = []
    chair = record("chair").bounds

    def add(role: str, side: int, pos: list, yaw: float, source: dict) -> None:
        seated = role != "spectator"
        slot = {
            "id": f"human_{len(slots)}",
            "role": role,
            "side": side,
            "posture": "sit" if seated else "stand",
            "position": pos,
            "yaw": yaw,
        }
        if seated:
            polygon = footprint(chair, pos, yaw)
            if role == "team_b" and intersects(
                polygon,
                np.array(
                    [p["footprint"] for p in kept if p["kind"] != "floor"]
                ),
                0.04,
            ):
                return
            slot["seat_id"] = f"surround/seat_{len(slots)}"
            kept.append(
                {
                    **source,
                    "kind": "chair",
                    "asset_id": "chair",
                    "side": side,
                    "id": slot["seat_id"],
                    "position": pos,
                    "yaw": yaw,
                    "footprint": polygon.tolist(),
                }
            )
        slots.append(slot)

    for p in layout["instances"]:
        if p["kind"] != "person":
            kept.append(p)
            continue
        table_id = None
        side, pos, yaw = p["side"], p["position"], p["yaw"]
        if side == 0:
            tables = [
                t for t in kept if t["kind"] == "table" and t["side"] == 0
            ]
            table = min(
                tables,
                key=lambda t: np.linalg.norm(np.subtract(t["position"], pos)),
            )
            # Keep the official's feet clear of the legs of the nearest desk.
            point = np.array(table["position"])
            point[:2] -= np.array([-np.sin(yaw), np.cos(yaw)]) * 0.85
            point[0] -= 0.32
            table_id = table["id"]
            pos = point.tolist()
        add(
            ("table_official", "team_a", "spectator", "spectator")[side],
            side,
            pos,
            yaw,
            p,
        )
        if side < 2:
            slots[-1]["table_id"] = table_id
    for y in (-0.65, 0.65):
        add(
            "team_b",
            2,
            [-FIELDS[layout["field"]].extent[0] - 3.5, y, GROUND],
            -pi / 2,
            {},
        )
    return slots, kept
