"""Private batch scratch. Large arrays stay out of JSON and worker sockets."""

from dataclasses import dataclass
from dataclasses import field as data_field
from pathlib import Path

import numpy as np
from pydantic import TypeAdapter

from .captures.venue import Selection
from .fields import Field
from .plan import Batch
from .records import Part, Scene


@dataclass(frozen=True)
class Instance:
    """An ordered draw slot. Either the RGB mesh or its raster can be absent."""

    part: Part
    mesh: Path | None
    raster: int | None


@dataclass(frozen=True)
class Layout:
    """One condition's realized geometry and its ordered physical frames."""

    scenes: tuple[Scene, ...]
    field: Field
    instances: tuple[Instance, ...]
    lighting: dict = data_field(default_factory=dict)
    capture: Selection | None = None


_LAYOUT = TypeAdapter(Layout)


@dataclass(frozen=True)
class PreparedScene:
    """World poses and visibility indexed by frame and instance.

    Raster meshes are arrays of local triangles shared across instances.
    Native resources and scene graphs belong to the rendering process.
    """

    layout: Layout
    transforms: np.ndarray
    active: np.ndarray
    triangles: tuple[np.ndarray, ...]


def _check_layout(batch: Batch, layout: Layout) -> int:
    frames = tuple(scene.frame for scene in layout.scenes)
    if frames != batch.frames or not frames or not layout.instances:
        message = "Prepared scene does not match the assigned frames"
        raise ValueError(message)
    if len({frame.group for frame in frames}) != 1:
        message = "A batch must share one field, split and appearance"
        raise ValueError(message)
    if layout.capture and frames[0].split != "train":
        message = "Measured fields are restricted to training"
        raise ValueError(message)
    rasters = set()
    for item in layout.instances:
        if item.mesh is not None and not item.mesh.is_file():
            raise FileNotFoundError(item.mesh)
        if item.raster is not None:
            rasters.add(item.raster)
        elif item.mesh is None:
            message = f"Empty draw slot: {item.part.name}"
            raise ValueError(message)
    if rasters != set(range(len(rasters))):
        message = "Expected contiguous raster indices"
        raise ValueError(message)
    return len(rasters)


def _check_arrays(scene: PreparedScene) -> None:
    shape = len(scene.layout.scenes), len(scene.layout.instances)
    if (
        scene.transforms.shape != (*shape, 4, 4)
        or scene.transforms.dtype not in (np.float32, np.float64)
        or scene.active.shape != shape
        or scene.active.dtype != np.bool_
    ):
        message = "Expected a transform and activity flag per frame and slot"
        raise ValueError(message)
    for mesh in scene.triangles:
        if (
            mesh.dtype not in (np.float32, np.float64)
            or mesh.ndim != 3
            or mesh.shape[1:] != (3, 3)
            or not len(mesh)
        ):
            message = "Expected floating-point triangles"
            raise ValueError(message)


def write_prepared(batch: Batch, scene: PreparedScene) -> None:
    """Only acknowledge preparation once the layout and all arrays exist."""
    if _check_layout(batch, scene.layout) != len(scene.triangles):
        message = "Unexpected number of raster meshes"
        raise ValueError(message)
    _check_arrays(scene)
    root = batch.scratch
    for i, mesh in enumerate(scene.triangles):
        if not np.isfinite(mesh).all():
            message = f"Nonfinite raster geometry at index {i}"
            raise ValueError(message)
        np.save(root / f"{i}.npy", mesh, allow_pickle=False)
    if not np.isfinite(scene.transforms).all():
        message = "Nonfinite frame transforms"
        raise ValueError(message)
    np.save(root / "transforms.npy", scene.transforms, allow_pickle=False)
    np.save(root / "active.npy", scene.active, allow_pickle=False)
    (root / "layout.json").write_bytes(_LAYOUT.dump_json(scene.layout))


def read_prepared(batch: Batch) -> PreparedScene:
    """Map private scratch read-only for the lifetime of the batch."""
    root = batch.scratch
    layout = _LAYOUT.validate_json(
        (root / "layout.json").read_bytes(), strict=True
    )
    count = _check_layout(batch, layout)

    def array(name: str) -> np.ndarray:
        return np.load(root / f"{name}.npy", mmap_mode="r", allow_pickle=False)

    scene = PreparedScene(
        layout,
        array("transforms"),
        array("active"),
        tuple(array(str(i)) for i in range(count)),
    )
    _check_arrays(scene)
    return scene
