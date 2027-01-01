"""One independent draw per venue and ball palette."""

from itertools import pairwise
from pathlib import Path
from typing import Annotated, Literal, override

import yaml
from pydantic import ConfigDict, Field, StrictInt, TypeAdapter
from pydantic.dataclasses import dataclass

from .fields import FIELDS
from .records import Frame

FIELD_STRIDE = 100_000
type Name = Annotated[str, Field(pattern=r"^[a-zA-Z0-9_-]+$")]
type Probability = Annotated[float, Field(strict=True, ge=0, le=1)]
ON_FIELD_PEOPLE_RATE = 0.35
COMPANION_RATE = 0.55


@dataclass(frozen=True, config=ConfigDict(extra="forbid"))
class Captured:
    field_id: Name
    appearance: Name
    division: Literal["small", "medium", "large"]
    people: Probability = ON_FIELD_PEOPLE_RATE
    companion: Probability = COMPANION_RATE
    socks: Probability = 0.0
    dark_tops: Probability = 0.0


@dataclass(frozen=True, config=ConfigDict(extra="forbid"))
class Allocation:
    name: Name
    venue: Literal["stadium", "convention-hall"] | Captured
    seed: Annotated[
        StrictInt, Field(ge=0, lt=2**32 - len(FIELDS) * FIELD_STRIDE)
    ]
    per_field: Annotated[StrictInt, Field(ge=1, le=FIELD_STRIDE)]
    balls: Annotated[tuple[str, ...], Field(min_length=1)]

    def __post_init__(self) -> None:
        if not all(self.balls) or len(self.balls) != len(set(self.balls)):
            message = "Expected distinct nonempty ball IDs"
            raise ValueError(message)


def allocation_seed(frame: Frame) -> int:
    offset = list(FIELDS).index(frame.division)
    return frame.seed - frame.index - offset * FIELD_STRIDE


class _Loader(yaml.SafeLoader):
    @override
    def construct_mapping(
        self, node: yaml.MappingNode, deep: bool = False
    ) -> dict:
        row = super().construct_mapping(node, deep=deep)
        if len(row) != len(node.value):
            message = f"Duplicate YAML key at {node.start_mark}"
            raise ValueError(message)
        return row


def load_yaml(path: Path) -> object:
    return yaml.load(path.read_text(), Loader=_Loader)  # noqa: S506 - SafeLoader


def load_recipe(path: Path) -> tuple[Allocation, ...]:
    """Reject ambiguous IDs and intersecting frame seed ranges up front."""
    rows = load_yaml(path)
    allocations = TypeAdapter(tuple[Allocation, ...]).validate_python(rows)
    if not allocations or len({a.name for a in allocations}) != len(
        allocations
    ):
        message = "Expected distinct allocation names"
        raise ValueError(message)
    captures = [
        (a.venue.field_id, a.venue.appearance)
        for a in allocations
        if isinstance(a.venue, Captured)
    ]
    if len(set(captures)) != len(captures):
        message = "Expected one allocation per captured appearance"
        raise ValueError(message)
    spans = sorted(
        (start, start + a.per_field)
        for a in allocations
        for offset, division in enumerate(FIELDS)
        if not isinstance(a.venue, Captured) or a.venue.division == division
        for start in [a.seed + offset * FIELD_STRIDE]
    )
    if any(end > start for (_, end), (start, _) in pairwise(spans)):
        message = "Overlapping frame seeds"
        raise ValueError(message)
    return allocations
