"""Read a calibrated venue once, before planning its camera pairs."""

import csv
from dataclasses import asdict, dataclass
from io import StringIO
from pathlib import Path
from typing import Annotated, Literal, Self

import numpy as np
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    PositiveFloat,
    model_validator,
)
from scipy.spatial.transform import Rotation

from ..assets import COLUMNS, Asset, Lookup
from ..fields import Field as Dimensions
from ..recipe import Name, load_yaml
from ..records import Point, Quaternion
from ..storage import digest, publish
from .ply import Splat, read_splat
from .survey import Survey, read_survey


class Record(BaseModel):
    model_config = ConfigDict(extra="forbid", allow_inf_nan=False, frozen=True)


class Similarity(Record):
    translation: Point
    rotation: Quaternion
    scale: PositiveFloat

    @model_validator(mode="after")
    def unit_rotation(self) -> Self:
        if not np.isclose(np.linalg.norm(self.rotation), 1):
            message = "Registration needs a unit quaternion"
            raise ValueError(message)
        return self

    def matrix(self) -> np.ndarray:
        rotation = Rotation.from_quat(self.rotation, scalar_first=True)
        matrix = np.eye(4)
        matrix[:3, :3] = self.scale * rotation.as_matrix()
        matrix[:3, 3] = self.translation
        return matrix


class Ignore(Record):
    class_name: Name
    center: Point
    radius: PositiveFloat

    def model_post_init(self, _context: object) -> None:
        from ..labels.training import CLASSES

        if self.class_name not in CLASSES:
            raise ValueError(self.class_name)


class Volume(Record):
    file: Annotated[str, Field(pattern=r"^[a-zA-Z0-9_-]+\.ply$")]
    plane: tuple[float, float, float, float] | None = None
    doubts: tuple[Name, ...] = ()


class Appearance(Record):
    volumes: tuple[Volume, ...] = Field(min_length=1)
    flux: PositiveFloat
    cloth_return: PositiveFloat | None = None
    shadow_return: PositiveFloat | None = None
    sharpen: PositiveFloat | None = None

    @model_validator(mode="after")
    def partition(self) -> Self:
        if self.volumes[-1].plane is not None or any(
            v.plane is None or not any(v.plane[:3]) for v in self.volumes[:-1]
        ):
            message = "Use nonzero planes followed by one default volume"
            raise ValueError(message)
        return self


class Tile(Record):
    pitch: PositiveFloat
    contrast: PositiveFloat


class Patch(Record):
    file: Annotated[str, Field(pattern=r"^[a-zA-Z0-9_-]+\.npz$")]
    pitch: PositiveFloat
    origin: tuple[float, float]
    center: tuple[float, float]
    half_size: tuple[PositiveFloat, PositiveFloat]


class Response(Record):
    detail: Literal["baked", "noise"] | Tile
    patches: tuple[Patch, ...] = ()
    gain: PositiveFloat | None = None
    skin_return: PositiveFloat = 1
    turf_direction_z: Annotated[float, Field(ge=-1, le=1)] | None = None
    tone: Literal["standard", "shoulder"] = "standard"


class Manifest(Record):
    field_id: Name
    field: Dimensions
    source_to_field: Similarity
    halfway: Name
    grid_spacing: PositiveFloat
    ignore: tuple[Ignore, ...] = ()
    ignore_crossings: dict[Name, str] = Field(default_factory=dict)
    response: Response
    appearances: dict[Name, Appearance] = Field(min_length=1)

    @model_validator(mode="after")
    def dimensions(self) -> Self:
        for name, value in asdict(self.field).items():
            if name in {"mark_shape", "mark_angle"}:
                continue
            if value < 0 or (
                not value and name not in {"corner_radius", "mark_stroke"}
            ):
                raise ValueError(name)
        return self

    def files(self) -> dict[str, str]:
        assets = {"survey.npz": "survey"}
        for appearance in self.appearances.values():
            for volume in appearance.volumes:
                assets[volume.file] = "splat"
        if isinstance(self.response.detail, Tile):
            assets["detail.npz"] = "detail"
        for patch in self.response.patches:
            if patch.file in {"survey.npz", "detail.npz"}:
                raise ValueError(patch.file)
            assets[patch.file] = "patch"
        return assets


@dataclass(frozen=True)
class Selection:
    """One calibrated background for a batch, stored only in private scratch."""

    field_id: str
    appearance: str
    volume: Volume
    splat: Splat
    source_to_field: Similarity


@dataclass(frozen=True)
class Venue:
    manifest: Manifest
    assets: dict[str, Asset]
    splats: dict[str, Splat]
    survey: Survey

    def volume(self, appearance: str, camera: np.ndarray) -> Volume:
        """Resolve the same background for both projections of a scene."""
        if not self.survey.supports(camera):
            message = "Camera outside measured coverage"
            raise ValueError(message)
        volumes = self.manifest.appearances[appearance].volumes
        return next(
            v
            for v in volumes
            if v.plane is None or np.dot(v.plane, np.r_[camera, 1]) < 0
        )

    def select(self, appearance: str, position: Point) -> Selection:
        volume = self.volume(appearance, np.asarray(position))
        return Selection(
            self.manifest.field_id,
            appearance,
            volume,
            self.splats[volume.file],
            self.manifest.source_to_field,
        )

    def halfway_edges(self) -> np.ndarray:
        edges = self.survey.ribbons[self.manifest.halfway]
        return edges if edges[0, 0, 0] < edges[0, 1, 0] else edges[:, ::-1]


def write_manifest(root: Path, credit: str) -> None:
    """Index a calibrated directory for the same asset loader as the meshes."""
    venue = Manifest.model_validate(load_yaml(root / "venue.yaml"))
    rows = StringIO()
    writer = csv.writer(
        rows, delimiter="\t", quotechar=None, lineterminator="\n"
    )
    credit = " ".join(credit.split())
    writer.writerow(COLUMNS)
    for name, kind in {"venue.yaml": "capture", **venue.files()}.items():
        key = (
            venue.field_id if kind == "capture" else f"{venue.field_id}/{name}"
        )
        writer.writerow([key, kind, name, digest(root / name), credit, "{}"])
    with publish(root / "manifest.tsv") as output:
        output.write(rows.getvalue().encode())


def load_venue(lookup: Lookup, field_id: str) -> Venue:
    """Resolve local references only through the verified input catalog."""
    from .marks import check_crossings

    entry = lookup(field_id)
    if entry.kind != "capture":
        raise ValueError(field_id)
    manifest = Manifest.model_validate(load_yaml(entry.path))
    if manifest.field_id != field_id:
        raise ValueError(field_id)
    assets = {}
    splats = {}
    for name, kind in manifest.files().items():
        asset = lookup(f"{field_id}/{name}")
        if asset.kind != kind or asset.path != entry.path.parent / name:
            raise ValueError(name)
        assets[name] = asset
        if kind == "splat":
            splats[name] = read_splat(asset.path, asset.sha256)
            if (
                manifest.response.turf_direction_z is not None
                and "f_rest_44" not in splats[name].columns
            ):
                message = f"{name} needs degree-three harmonics for turf"
                raise ValueError(message)
    survey = read_survey(assets["survey.npz"].path, manifest.grid_spacing)
    check_crossings(survey.anchors, survey.ribbons, manifest.ignore_crossings)
    volumes = [v for a in manifest.appearances.values() for v in a.volumes]
    if {s for v in volumes for s in v.doubts} != survey.doubts.keys():
        message = "Unmatched doubtful stretches and volumes"
        raise ValueError(message)
    venue = Venue(manifest, assets, splats, survey)
    if manifest.halfway not in survey.ribbons or np.any(
        np.diff(venue.halfway_edges()[:, :, 1], axis=0) < 0
    ):
        message = "Halfway ribbon must run in increasing Y"
        raise ValueError(message)
    return venue
