"""One decision for every ideal landmark, including outside anchors."""

import cv2
import numpy as np

from ..captures import marks
from . import paint
from .geometry import Pitch
from .view import View, bounds, patch, region

FAINT = "unrecognizable_marking_support"
HIDDEN = "occluded_marking_arm"
SMALL = "insufficient_visible_support"
BROKEN = "unrecognizable_post"
OUTSIDE = "anchor_outside_camera"
INCOMPLETE = "incomplete_marking"


def upright(mask: np.ndarray) -> bool:
    """A cropped base needs a broad, long shaft to train a detection."""
    h, w = mask.shape
    x, y, u, v = bounds(mask)
    return bool(
        v - y >= max(h / 2, 2 * (u - x))
        and (mask[y:v, x:u].sum(axis=1) >= w / 100).mean() >= 0.75
    )


def spans(mask: np.ndarray) -> np.ndarray:
    return cv2.connectedComponentsWithStats(mask.view(np.uint8))[2][1:, 2:4]


def trace(mask: np.ndarray) -> bool:
    length = max(mask.shape)
    longest = spans(mask).max(initial=0)
    if longest >= length / 8:
        return True
    _, _, w, h = cv2.boundingRect(mask.view(np.uint8))
    return max(w, h) >= length / 2 and longest >= length / 16


def bridge(mask: np.ndarray, nets: np.ndarray) -> bool:
    """Close short breaks along the long axis only through net pixels."""
    axis = int(mask.shape[0] >= mask.shape[1])
    if mask.any(axis=axis).mean() < 0.5:
        return False
    kernel = np.ones((5, 1) if axis else (1, 5), np.uint8)
    closed = cv2.morphologyEx(mask.view(np.uint8), cv2.MORPH_CLOSE, kernel)
    return trace(mask | (nets & (closed != 0)))


def cut_post(
    view: View, entry: dict, mask: np.ndarray, diameter: float
) -> bool:
    w, h = np.subtract(entry["bbox"][2:], entry["bbox"][:2])
    width, length = sorted((w, h))
    occupied = mask.any(axis=int(h >= w)).sum()
    if occupied < 0.75 * length:
        # A tilted box includes the lean. Limit width to the diameter.
        z = view.camera.optical(np.asarray(entry["world_keypoints"][0]))[2]
        width = min(width, view.camera.intrinsics[0, 0] * diameter / z)
        if mask.sum() < max(0.32 * length * width, 0.45 * occupied * width):
            return False
    if trace(mask):
        return True
    roi = region(entry["bbox"])
    return bridge(view.mask(entry["id"])[roi], view.mask("nets")[roi])


def fragment(entry: dict, box: list, count: int) -> dict:
    return {
        **entry,
        "reason": BROKEN,
        "status": "fragment",
        "supervision": "ignore",
        "visibility": "occluded",
        "keypoints": [[0, 0, 0]],
        "bbox": box,
        "visible_pixels": count,
    }


class Landmarks:
    def __init__(self, view: View, pitch: Pitch) -> None:
        self.pitch, self.view = pitch, view
        self.ground = view.mask("ground")
        self.paint = view.mask("markings")
        self.nets = view.mask("nets")
        self.surface = self.ground | self.paint | self.nets
        self.color = paint.recognizable(
            view.rgb,
            self.ground,
            self.paint,
            measured=pitch.halfway is not None,
        )
        self.recovered = []

    def reason(
        self,
        point: dict,
        pixel: np.ndarray,
        nominal: np.ndarray,
        visible: np.ndarray,
        count: int,
    ) -> str | None:
        name, position = point["id"], point["position"]
        view = self.view
        halfway = self.pitch.halfway
        x, y = pixel.astype(int)
        if count < 4 or not (
            paint.complete(view, nominal, visible, position)
            or (
                halfway is not None
                and self.paint[y, x]
                and marks.continuous(
                    view, self.ground, self.paint, self.pitch, point
                )
            )
        ):
            return FAINT
        if not visible[patch(pixel)].any():
            return "unrecognizable_marking_anchor"
        if (
            halfway is not None
            and point["class_name"] == "CenterSpot"
            and not marks.wings(view, visible, halfway)
        ):
            return FAINT
        if halfway is not None:
            return None
        if paint.occluded(
            view, self.surface, self.pitch.supports[name], position
        ):
            return HIDDEN
        if name == "center":
            ok = paint.kickoff(view, visible, position, self.pitch.dimensions)
        elif point["class_name"] == "PenaltySpot":
            ok = paint.penalty(view, self.ground, visible, pixel, 1)
            if not ok and view.camera.width > 544:
                ok = paint.penalty(
                    view, self.ground, visible, pixel, view.camera.width / 544
                )
        else:
            ok = self.ridge(name, adaptive=False)
        return None if ok else FAINT

    def ridge(self, name: str, *, adaptive: bool) -> bool:
        return paint.junction(
            self.view,
            self.ground,
            self.paint,
            self.pitch.arms[name],
            self.pitch.dimensions.line_width,
            adaptive=adaptive,
        )

    def marking(self, point: dict, pixel: np.ndarray, box: list) -> tuple:
        roi = region(box)
        nominal = np.zeros_like(self.paint)
        nominal[roi] = self.paint[roi]
        visible = nominal & self.color
        count = int(visible[roi].sum())
        reason = self.reason(point, pixel, nominal, visible, count)
        name = point["id"]
        x, y = pixel.astype(int)
        measured = self.pitch.halfway is not None
        # Retry failed crossings at the projected stroke scale. An exact
        # crossing can fall between segmentation samples on a shallow arm.
        if reason:
            if (
                count
                and (
                    not measured or (count >= 4 and visible[patch(pixel)].any())
                )
                and name in self.pitch.arms
                and max(np.subtract(box[2:], box[:2])) >= 1
                and (self.ground[y, x] or self.paint[y, x])
                and self.ridge(name, adaptive=True)
            ):
                reason = None
        elif (
            not measured
            and point["class_name"] == "LSpot"
            and self.nets[roi].mean() >= 0.2
            and not self.surface[roi].all()
            and not (spans(visible[roi]) >= max(visible[roi].shape) / 2).any()
        ):
            reason = HIDDEN
        if measured and reason is None:
            if paint.occluded(
                self.view,
                self.surface,
                self.pitch.supports[name],
                point["position"],
            ):
                reason = HIDDEN
            elif marks.displaced(self.view, point["position"], self.paint):
                reason = "displaced_tape"
        return visible, count, reason

    def post(self, name: str, mask: np.ndarray, box: list) -> tuple:
        roi = region(box)
        visible = np.zeros_like(mask)
        visible[roi] = mask[roi]
        count = int(visible[roi].sum())
        # A base can project inside even when only a sliver of the shaft
        # survives the crop. A narrow upright is easier to trace than a stub.
        h, w = mask.shape
        x, y, u, v = box
        scale = w / 544
        if (
            count < 4
            or ((y == 0 or v == h) and v - y <= 4 * scale)
            or ((x == 0 or u == w) and u - x <= 2 * scale)
        ):
            return visible, count, SMALL
        if self.pitch.halfway is None and not trace(visible[roi]):
            if not bridge(visible[roi], self.nets[roi]):
                return visible, count, BROKEN
            self.recovered.append(name)
        return visible, count, None

    def decide(self, point: dict) -> dict:
        name = point["id"]
        view = self.view
        pixel, z = view.camera.project(np.asarray(point["position"]))
        post = point["class_name"] == "GoalPost"
        raw = {"id": name, "class_name": point["class_name"]}
        common = {
            "class_id": point["class_id"],
            "task": "field_pose",
            "world_keypoints": [point["position"]],
        }
        mask = view.mask(name) if post else self.paint
        if not view.inside(pixel, float(z)):
            outside = {**raw, "reason": OUTSIDE, "visibility": "outside"}
            if not post or not mask.any():
                return {**outside, "status": "outside", "supervision": "none"}
            box = bounds(mask)
            detect = upright(mask)
            return {
                **({**point, "visible_bbox": box} if detect else outside),
                **common,
                "status": "truncated",
                "visibility": "outside",
                "bbox": box,
                "visible_pixels": int(mask.sum()),
                "keypoints": [[0, 0, 0]],
                "supervision": "positive" if detect else "ignore",
            }
        x, y = pixel.astype(int).tolist()
        box = view.camera.bbox(self.pitch.supports[name])
        if name in self.pitch.ignore_crossings:
            reason = INCOMPLETE
        elif box is None:
            reason = SMALL
        elif post:
            visible, count, reason = self.post(name, mask, box)
        else:
            visible, count, reason = self.marking(point, pixel, box)
        box = box or [x, y, x + 1, y + 1]
        common["bbox"] = box
        if reason:
            if post and (cut := view.cut(name, box)):
                own, _, (rows, cols) = cut
                return fragment(
                    {**raw, **common},
                    bounds(own, cols.start, rows.start),
                    int(own.sum()),
                )
            hidden = reason == HIDDEN or not (
                self.ground[y, x] or self.paint[y, x] or mask[y, x]
            )
            return {
                **raw,
                **common,
                "reason": reason,
                "supervision": "ignore",
                "status": "occluded" if hidden else "unresolvable",
                "visibility": "occluded" if hidden else "visible",
                "keypoints": [[*pixel.tolist(), 1]],
            }
        seen = not post or mask[patch(pixel)].any()
        return {
            **point,
            **common,
            "supervision": "positive",
            "visibility": "visible" if seen else "occluded",
            "visible_bbox": bounds(visible),
            "visible_pixels": count,
            "keypoints": [[*pixel.tolist(), 2 if seen else 1]],
        }

    def neighbours(
        self, offsets: tuple[tuple[float, float], ...]
    ) -> list[dict]:
        """Ignore features of another pitch with even one visible pixel."""
        view = self.view
        result = []
        for i, (dx, dy) in enumerate(offsets):
            shift = np.array([dx, dy, 0.0])
            for point in self.pitch.landmarks:
                name = point["id"]
                post = point["class_name"] == "GoalPost"
                owner = f"neighbour/{i}/{name if post else 'markings'}"
                if not view.count(owner):
                    continue
                value = view.by_part[owner][-1]
                if post:
                    box = bounds(view.ids == value)
                else:
                    box = view.camera.bbox(self.pitch.supports[name] + shift)
                    if (
                        box is None
                        or not (view.ids[region(box)] == value).any()
                    ):
                        continue
                world = point["position"] + shift
                pixel, z = view.camera.project(world)
                if z <= view.camera.near or not np.isfinite(pixel).all():
                    pixel = np.array([(box[0] + box[2]) / 2, box[3]])
                pixel = np.clip(
                    np.clip(pixel, box[:2], box[2:]),
                    0,
                    np.array(view.ids.shape[::-1]) - 0.001,
                )
                x, y = pixel.astype(int)
                result.append(
                    {
                        "id": f"neighbour_{i}/{name}",
                        "class_id": point["class_id"],
                        "class_name": point["class_name"],
                        "task": "field_pose",
                        "reason": "neighbouring_field",
                        "status": "neighbour",
                        "supervision": "ignore",
                        "bbox": box,
                        "visibility": "visible"
                        if view.ids[y, x] == value
                        else "occluded",
                        "keypoints": [[*pixel.tolist(), 1]],
                        "world_keypoints": [world.tolist()],
                    }
                )
        return result
