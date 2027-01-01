"""Physical scenes are independent of projection and worker assignment."""

from dataclasses import dataclass
from typing import Literal

type Point = tuple[float, float, float]
type Quaternion = tuple[float, float, float, float]  # WXYZ
type Split = Literal["train", "val", "test"]
SPLITS: tuple[Split, ...] = ("train", "val", "test")
ROBOTS = ("K1", "T1", "T2")
GOAL_KEYPOINTS = ("left_base", "left_top", "right_top", "right_base")
GOAL_FLIP = [3, 2, 1, 0]
ROBOT_KEYPOINTS = (
    "face",
    "neck",
    "right_shoulder",
    "right_elbow",
    "right_hand",
    "left_shoulder",
    "left_elbow",
    "left_hand",
    "right_hip",
    "right_knee",
    "right_ankle",
    "left_hip",
    "left_knee",
    "left_ankle",
    "right_heel",
    "right_toe",
    "left_heel",
    "left_toe",
)
ROBOT_FLIP = [0, 1, 5, 6, 7, 2, 3, 4, 11, 12, 13, 8, 9, 10, 16, 17, 14, 15]
# Output width, height and linear supersampling.
VIEWS = ((544, 448, 4), (1280, 1088, 2))


@dataclass(frozen=True)
class Condition:
    """A venue appearance shared by a batch of physical scenes."""

    venue: str
    seed: int
    severity: str
    turf_palette: str
    sky: str
    paint: str
    fade: float
    ball_wear: float

    @property
    def layout(self) -> int:
        return self.seed % 8


@dataclass(frozen=True)
class Frame:
    """Stable slot and scheduled play. Redraws keep the slot identity."""

    allocation: str
    division: str
    index: int
    seed: int
    split: Split
    condition: Condition
    mode: str
    template: str
    team_size: int
    direction: int
    opponent: str
    ball_asset: str | None
    target: str | None

    @property
    def name(self) -> str:
        return f"{self.allocation}--{self.division}_{self.index:06d}"

    @property
    def group(self) -> tuple[str, str, Split, Condition]:
        return self.allocation, self.division, self.split, self.condition

    @property
    def close_play(self) -> bool:
        return (
            self.team_size == 2 and self.mode == "positive" and not self.target
        )


@dataclass(frozen=True)
class CameraPose:
    """Optical centre and camera-to-world rotation at mid-exposure."""

    position: Point
    rotation: Quaternion
    sensor_seed: int
    motion_index: int


@dataclass(frozen=True)
class Robot:
    id: str
    model: str
    team: str
    role: str
    family: str
    pose_id: str
    episode: int | None
    position: Point
    rotation: Quaternion
    joints: tuple[float, ...]
    jersey: str


@dataclass(frozen=True)
class Person:
    id: str
    asset_id: str
    role: str
    position: Point
    yaw: float


@dataclass(frozen=True)
class Prop:
    id: str
    asset_id: str
    position: Point
    yaw: float


@dataclass(frozen=True)
class Ball:
    asset_id: str
    position: Point
    rotation: Quaternion
    radius: float
    velocity: Point


@dataclass(frozen=True)
class ShoePair:
    source_id: str
    source_seed: int
    person_id: str
    footwear: str
    foot_m: Point


@dataclass(frozen=True)
class FootView:
    robot_id: str
    accepted: bool
    link: str | None = None
    center_m: Point | None = None
    velocity_mps: Point | None = None


@dataclass(frozen=True)
class Scene:
    frame: Frame
    camera: CameraPose
    robots: tuple[Robot, ...]
    people: tuple[Person, ...]
    props: tuple[Prop, ...]
    ball: Ball | None
    observer: Robot | None
    neighbours: tuple[tuple[float, float], ...] = ()
    shoe_pair: ShoePair | None = None
    foot_view: FootView | None = None


@dataclass(frozen=True)
class Part:
    """Raw geometry name and link, then semantic type, owner and link."""

    name: str
    link: str
    kind: str
    owner: str | None
    owner_link: str | None
