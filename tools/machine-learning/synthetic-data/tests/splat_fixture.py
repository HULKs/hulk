"""Generate a private-directory example with known metric ground truth."""

from dataclasses import asdict, replace
from pathlib import Path

import numpy as np
import trimesh
import yaml
from robocup_synth.captures.venue import Similarity, write_manifest
from robocup_synth.fields import FIELDS
from robocup_synth.labels.geometry import edges, length
from robocup_synth.scene.field import markings

FIELD = replace(FIELDS["small"], mark_shape="cross", mark_stroke=0.04)
ALIGNMENT = Similarity(
    translation=(-1, 2, 0), rotation=(0.5**0.5, 0, 0, -(0.5**0.5)), scale=0.5
)
PILLAR = (2.5, 1.5)


def height(xy: np.ndarray) -> np.ndarray:
    return 0.01 + xy[..., 0] * 0.003 + xy[..., 1] * 0.006


def _survey() -> dict[str, np.ndarray]:
    anchors, lines = markings(FIELD)
    for mark in anchors:
        x, y, _ = mark["position"]
        mark["position"][2] = float(height(np.array([x, y])))
        if mark["class_name"] in {"CenterSpot", "PenaltySpot"}:
            for i, axis in enumerate(np.eye(2)):
                if not x and i:
                    continue
                half = axis * FIELD.mark_diameter / 2
                lines.append(
                    {
                        "id": f"{mark['id']}_{i}",
                        "kind": "segment",
                        "start": np.array([x, y]) - half,
                        "end": np.array([x, y]) + half,
                    }
                )
    grid = np.stack(np.meshgrid(np.arange(-5, 6), np.arange(-3, 4)), -1)
    data = {
        "heights": height(grid),
        "anchor_ids": np.array([a["id"] for a in anchors]),
        "anchor_classes": np.array([a["class_name"] for a in anchors]),
        "anchor_xyz": np.array([a["position"] for a in anchors]),
        "coverage": np.array([[0, 0, 1, -2]]),
        "lamps": np.array([[0, 0, 4, 1, 1, 1, 1, 1]]),
        "panels": np.array([[-0.5, 0.5, -0.1, 0.1, 4, 1, 1, 1]]),
        "fixtures": np.array([[0, 0]]),
    }
    for line in lines:
        t = np.linspace(0, 1, int(np.ceil(length(line) / 0.04)) + 1)
        ribbon = edges(line, FIELD.line_width, t).swapaxes(0, 1)
        ribbon[:, :, 2] += height(ribbon[:, :, :2])
        data[f"line.{line['id']}"] = ribbon
    return data


def _box(data: dict, name: str, center: list, size: list) -> np.ndarray:
    mesh = trimesh.creation.box(extents=size).apply_translation(center)
    vertices = np.asarray(mesh.vertices)
    vertices[:, 2] += height(vertices[:, :2])
    data[f"vertices.{name}"] = vertices
    data[f"faces.{name}"] = np.asarray(mesh.faces)
    count = int(max(size) / 0.04) + 1
    xyz = np.tile(np.array(center, float), (count, 1))
    xyz[:, np.argmax(size)] += np.linspace(-max(size) / 2, max(size) / 2, count)
    xyz[:, 2] += height(xyz[:, :2])
    return xyz


def _goals(data: dict) -> np.ndarray:
    bars = []
    d = FIELD.post_diameter
    h = FIELD.goal_height + d / 2
    y = (FIELD.goal_width + d) / 2
    for end in (-1, 1):
        x = end * (FIELD.length - FIELD.line_width) / 2
        for side in (-1, 1):
            bars.append(
                _box(
                    data, f"post_{end}_{side}", [x, side * y, h / 2], [d, d, h]
                )
            )
        bars.append(_box(data, f"crossbar_{end}", [x, 0, h], [d, 2 * y, d]))
    return np.vstack(bars)


def _rows(xyz: np.ndarray, radii: list, color: list) -> np.ndarray:
    inverse = np.linalg.inv(ALIGNMENT.matrix())
    rows = np.zeros((len(xyz), 14), dtype="<f4")
    rows[:, :3] = xyz @ inverse[:3, :3].T + inverse[:3, 3]
    # Degree zero real spherical harmonic and opacity logit.
    rows[:, 3:6] = (np.array(color) - 0.5) * np.sqrt(4 * np.pi)
    rows[:, 6] = 5
    rows[:, 7:10] = np.log(np.array(radii) / ALIGNMENT.scale)
    rows[:, 10] = 1
    return rows


def _splat(path: Path, rows: np.ndarray) -> None:
    columns = (
        "x y z f_dc_0 f_dc_1 f_dc_2 opacity scale_0 scale_1 scale_2 "
        "rot_0 rot_1 rot_2 rot_3"
    )
    header = (
        f"ply\nformat binary_little_endian 1.0\nelement vertex {len(rows)}\n"
        + "".join(f"property float {name}\n" for name in columns.split())
        + "end_header\n"
    )
    path.write_bytes(header.encode() + rows.tobytes())


def index(root: Path, data: dict) -> None:
    (root / "venue.yaml").write_text(yaml.safe_dump(data))
    (root / "manifest.tsv").unlink(missing_ok=True)
    write_manifest(root, "Generated")


def write_pitch(root: Path) -> None:
    root.mkdir(exist_ok=True)
    data = _survey()
    xy = np.mgrid[-36:36, -24:24].reshape(2, -1).T / 8 + 1 / 16
    turf = np.column_stack((xy, height(xy)))
    paint = np.vstack(
        [v.mean(1) for k, v in data.items() if k.startswith("line.")]
    )
    pillar = _box(data, "pillar", [*PILLAR, 1], [0.2, 0.2, 2])
    light = np.mgrid[-5:6, -2:3].reshape(2, -1).T / 16
    white = [0.95] * 3
    rows = np.vstack(
        [
            _rows(turf, [0.09, 0.09, 0.008], [0.2, 0.55, 0.18]),
            _rows(paint, [0.022] * 3, white),
            _rows(_goals(data), [0.04] * 3, white),
            _rows(pillar, [0.09] * 3, [0.4, 0.25, 0.2]),
            _rows(
                np.column_stack((light, np.full(len(light), 4))),
                [0.07] * 3,
                [1] * 3,
            ),
        ]
    )
    np.savez(root / "survey.npz", allow_pickle=False, **data)
    # Omit one ceiling sample so the volumes have different row counts.
    _splat(root / "main.ply", rows[:-1])
    rows[:, 3] += 0.1
    _splat(root / "west.ply", rows)
    index(
        root,
        {
            "field_id": "test",
            "field": asdict(FIELD),
            "source_to_field": ALIGNMENT.model_dump(mode="json"),
            "grid_spacing": 1,
            "halfway": "center_line",
            "response": {"detail": "baked"},
            "appearances": {
                "day": {
                    "flux": 20,
                    "volumes": [
                        {"file": "west.ply", "plane": [1, 0, 0, 2]},
                        {"file": "main.ply"},
                    ],
                },
                "night": {"flux": 5, "volumes": [{"file": "main.ply"}]},
            },
        },
    )
