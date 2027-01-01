"""One front frame per goal, ordered from the pitch even in rear views."""

import numpy as np

from ..prepared import PreparedScene
from .view import View, patch


def _top(base: np.ndarray, post: np.ndarray, bar: np.ndarray) -> np.ndarray:
    """Intersect the surveyed upright and bar using their local midlines."""
    shaft = post.reshape(-1, 3)
    tip = shaft[shaft[:, 2] > shaft[:, 2].max() - 0.05]
    xy = (tip.min(0) + tip.max(0))[:2] / 2
    rail = bar.reshape(-1, 3)
    distance = np.abs(rail[:, 1] - base[1])
    z = rail[distance < distance.min() + 0.12, 2]
    return np.r_[xy, (z.min() + z.max()) / 2]


def _points(
    view: View, frame: list[int], world: np.ndarray
) -> tuple[list, list[float]]:
    pixels, depths = view.camera.project(world)
    result = []
    scales = []
    for point, uv, z in zip(world, pixels, depths, strict=True):
        if not view.inside(uv, z):
            result.append([0, 0, 0])
            continue
        scale = view.camera.intrinsics[0, 0] / z
        scales.append(scale)
        centre = patch(uv, int(0.025 * scale))
        ids = view.ids[centre]
        solid = np.isin(ids, view.solids) & ~np.isin(ids, frame)
        covered = np.count_nonzero(solid & (view.depth[centre] < z))
        support = view.support(frame, point, uv, scale, 0.14)
        visible = 2 * covered <= ids.size and support >= max(
            2, 0.0025 * scale**2
        )
        result.append([*uv.tolist(), 2 if visible else 1])
    return result, scales


def _meshes(prepared: PreparedScene, index: int) -> tuple[dict, set]:
    """Collect the front frame. Survey proxies have no RGB mesh."""
    meshes = {}
    measured = set()
    for i, item in enumerate(prepared.layout.instances):
        name = item.part.name
        if (
            item.part.owner_link not in ("post", "crossbar")
            or item.part.kind != "goal_post"
        ):
            continue
        if item.raster is None or not prepared.active[index, i]:
            continue
        matrix = prepared.transforms[index, i]
        local = prepared.triangles[item.raster]
        meshes[name] = local @ matrix[:3, :3].T + matrix[:3, 3]
        if item.mesh is None:
            measured.add(name)

    return meshes, measured


def label(
    view: View, prepared: PreparedScene, index: int, record: dict
) -> list:
    """Use accepted uprights for recognition, including under blur."""
    bases = {
        p["id"]: np.asarray(p["position"])
        for p in record["ideal_field_landmarks"]
        if p["class_name"] == "GoalPost"
    }
    smear = record["exposure"].get("optics", {}).get("motion_length_px", 0)
    accepted = {a["id"] for a in record["annotations"]}
    goals = [
        {
            "id": a["id"],
            "bbox": a["bbox"],
            "supervision": "ignore",
            "reason": "recorded",
        }
        for a in record["actor_ignores"]
        if a["class"] == "GoalPost"
    ]
    meshes, measured = _meshes(prepared, index)
    field = prepared.layout.field
    height = field.goal_height + field.post_diameter / 2
    neighbours = prepared.layout.scenes[index].neighbours
    for i in range(-1, len(neighbours)):
        prefix = "" if i < 0 else f"neighbour/{i}/"
        for end in (-1, 1):
            posts = [f"{prefix}post_{end}_{s}" for s in (end, -end)]
            bar = f"{prefix}crossbar_{end}"
            names = [name for name in (*posts, bar) if name in meshes]
            ids = [v for n in names for v in view.by_part.get(n, [])]
            if not view.counts[ids].any():
                continue
            box = view.camera.bbox(np.concatenate([meshes[n] for n in names]))
            if box is None:
                continue
            goal = {
                "id": f"{prefix}goal_{end}",
                "bbox": box,
                "supervision": "ignore",
            }
            goals.append(goal)
            if prefix:
                goal["reason"] = "neighbour"
                continue
            if len(names) != 3 or not all(n in bases for n in posts):
                goal["reason"] = "incomplete"
                continue
            left, right = (bases[n] for n in posts)
            tops = [
                _top(bases[n], meshes[n], meshes[bar])
                if n in measured
                else bases[n] + [0, 0, height]
                for n in posts
            ]
            world = np.array([left, *tops, right])
            points, scales = _points(view, ids, world)
            goal.update(world_keypoints=world.tolist(), keypoints=points)
            # A surveyed base can lie just below the end of its mesh.
            inside = np.array([[x, y] for x, y, v in points if v])
            if len(inside):
                box[:2] = np.minimum(box[:2], inside.min(0)).tolist()
                box[2:] = np.maximum(box[2:], inside.max(0)).tolist()
            if len(inside) < 2:
                goal["reason"] = "crop"
            # Require a resolved frame even at the farther corner, and
            # enough area for four diameters of the nearer shaft.
            elif (
                accepted.isdisjoint(posts)
                or not any(v == 2 for _, _, v in points)
                or min(scales) * field.post_diameter < max(1, smear / 3)
                or view.counts[ids].sum()
                < 4 * (max(scales) * field.post_diameter) ** 2
            ):
                goal["reason"] = "unrecognizable"
            else:
                goal["supervision"] = "positive"
    return goals
