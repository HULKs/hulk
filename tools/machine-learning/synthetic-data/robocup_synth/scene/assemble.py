"""One ordered set of RGB and raster instances for a condition."""

from collections.abc import Iterator
from dataclasses import astuple, replace
from pathlib import Path

import numpy as np
import trimesh
from scipy.spatial.transform import Rotation

from .. import gltf, staging
from ..assets import Asset
from ..captures.survey import Surface
from ..inputs import Inputs
from ..prepared import Instance, Layout, PreparedScene
from ..records import VIEWS, Part, Robot, Scene
from ..storage import builder_key, content_key, digest
from . import goals, stadium
from .hall.structure import pose
from .venue import GOAL_END, Venue, build

BUILDER = builder_key("scene/**/*.py", "staging.py", "gltf.py", "color.py")


def _triangles(path: Path) -> np.ndarray:
    """Bake only GLB node transforms, leaving instance motion to the worker."""
    mesh = trimesh.load_mesh(path, process=False, skip_materials=True)
    return np.asarray(mesh.triangles, dtype=np.float32)


class Draws:
    """Allocate a slot at first use. Never renumber inactive instances."""

    def __init__(
        self, scenes: tuple[Scene, ...], cache: Path, scratch: Path
    ) -> None:
        self.scenes = scenes
        self.condition = scenes[0].frame.condition
        self.cache = cache
        self.scratch = scratch
        self.staging = staging.Staging(cache / "textures")
        self.staged: dict[Path, Path] = {}
        self.rasters: dict[Path, int] = {}
        self.geometry: list[np.ndarray] = []
        self.poses: dict[Instance, np.ndarray] = {}
        self.active: dict[Instance, np.ndarray] = {}

    def add(
        self,
        part: Part,
        path: Path,
        matrix: np.ndarray,
        *,
        index: int | None = None,
        robot: bool = False,
        transient: bool = False,
    ) -> None:
        if path not in self.staged:
            folder = self.scratch if transient or robot else self.cache
            self.staged[path] = self.staging.mesh(
                path,
                folder / "staged",
                robot_seed=self.condition.seed if robot else None,
            )
        mesh = self.staged[path]
        if mesh not in self.rasters:
            self.rasters[mesh] = len(self.geometry)
            self.geometry.append(_triangles(path))
        slot = Instance(part, mesh, self.rasters[mesh])
        if slot not in self.poses:
            self.poses[slot] = np.tile(np.eye(4), (len(self.scenes), 1, 1))
            self.active[slot] = np.zeros(len(self.scenes), bool)
        rows = slice(None) if index is None else index
        if np.any(self.active[slot][rows]):
            raise ValueError(part)
        self.poses[slot][rows] = matrix
        self.active[slot][rows] = True

    def proxy(self, part: Part, surface: Surface) -> None:
        """Register a measured occluder whose colour is in the background."""
        slot = Instance(part, None, len(self.geometry))
        self.geometry.append(surface.vertices[surface.faces].astype(np.float32))
        self.poses[slot] = np.tile(np.eye(4), (len(self.scenes), 1, 1))
        self.active[slot] = np.ones(len(self.scenes), bool)

    def finish(
        self, venue: Venue, lighting: dict, *, appearance: str | None = None
    ) -> PreparedScene:
        selection = None
        if venue.capture:
            if appearance is None:
                message = "Missing measured appearance"
                raise ValueError(message)
            selections = {
                venue.capture.select(appearance, scene.camera.position)
                for scene in self.scenes
            }
            if len(selections) != 1:
                message = "A batch cannot cross capture volumes"
                raise ValueError(message)
            selection = selections.pop()
        layout = Layout(
            self.scenes, venue.field, tuple(self.poses), lighting, selection
        )
        return PreparedScene(
            layout,
            np.stack(list(self.poses.values()), axis=1),
            np.stack(list(self.active.values()), axis=1),
            tuple(self.geometry),
        )


def _structure(
    event: stadium.Event, venue: Venue
) -> Iterator[tuple[str, dict[str, gltf.Primitive] | gltf.Primitive]]:
    if venue.hall:
        yield from event.build(venue.hall, event.dress)
    else:
        plan = venue.layout["hall"]
        props = event.merge(
            (name, pose(x, y, yaw=yaw)) for name, x, y, yaw in plan["dressing"]
        )
        event.dress(props, plan)
        yield "surround/dressing", props
        yield "surround/floor_000", stadium.apron()


def _room(
    draws: Draws, venue: Venue, event: stadium.Event, identity: str
) -> None:
    """Skip construction entirely once the shell and dressing are cached."""
    plan = venue.layout["hall"]
    names = ["surround/dressing"]
    if venue.hall:
        names = ["hall/shell", "hall/dressing", "hall/lamps"]
        if plan["screens"]:
            names.append("hall/screens")
    names.append("surround/floor_000")
    root = draws.cache / "venues" / content_key(BUILDER, identity, plan)
    paths = {name: root / (name + ".glb") for name in names}
    if not all(path.exists() for path in paths.values()):
        for name, mesh in _structure(event, venue):
            if not paths[name].exists():
                gltf.write(
                    paths[name],
                    mesh.values() if isinstance(mesh, dict) else [mesh],
                )
    for name, path in paths.items():
        kind = "floor" if name.startswith("surround/floor") else "border_object"
        draws.add(Part(name, "", kind, name, None), path, np.eye(4))


def _props(
    draws: Draws, venue: Venue, event: stadium.Event, glow: dict
) -> None:
    plan = venue.layout["hall"]
    prints = {
        p["id"]: p["print"] for p in venue.layout["instances"] if "print" in p
    }
    for prop in venue.props:
        if prop.id.startswith("surround/dressing_"):
            continue  # These were batched by material.
        source = venue.lookup(prop.asset_id)
        path = source.path
        if prop.id in prints:
            design = prints[prop.id]
            if design[2] == "led":
                glow[prop.id] = [0.45] * 3
            sheet = venue.lookup("event_prints")
            key = content_key(
                BUILDER, source.sha256, sheet.sha256, sheet.measurements, design
            )
            path = draws.cache / "signs" / f"{key}.glb"
            if not path.exists():
                gltf.write(path, [event.sign(source.id, *design)])
        elif source.id == "table_2":
            stain = plan["bench_color"]
            key = content_key(BUILDER, source.sha256, stain)
            path = draws.cache / "tables" / f"{key}.glb"
            if not path.exists():
                table = event.module(source.id)
                gltf.write(
                    path,
                    [replace(table, material=event.stained(source.id, stain))],
                )
        draws.add(
            Part(prop.id, "", "border_object", prop.id, None),
            path,
            pose(*prop.position, prop.yaw),
        )


def _pitch_part(name: str, i: int, link: str = "") -> Part:
    if name in ("ground", "markings"):
        kind = "turf" if name == "ground" else "line_paint"
        owner, detail = "field", None
    elif name == "nets":
        kind, owner, detail = "goal_net", "nets", None
    elif name.startswith("post_"):
        kind, owner, detail = "goal_post", name, "post"
    else:
        detail, end = name.split("_")
        kind, owner = "goal_post", f"goal_{end}"
    if i >= 0:
        return Part(
            f"neighbour/{i}/{name}",
            link,
            kind,
            f"neighbour_{i}/{owner}",
            detail,
        )
    return Part(name, link, kind, owner, detail)


def _pitches(venue: Venue) -> Iterator[tuple[int, np.ndarray]]:
    yield -1, np.eye(4)
    for i, (x, y) in enumerate(venue.neighbours):
        yield i, pose(x, y, 0.0)


def _turf(draws: Draws, venue: Venue, lighting: dict) -> None:
    from ..render import turf
    from . import observer

    sunlit = any(
        lamp["type"] == "directional" and lamp["shadow"]
        for lamp in lighting["lights"]
    )
    args = venue.field, draws.condition, venue.lookup, draws.scratch
    surface, lines = turf.build(*args, sunlit=sunlit)
    for i, matrix in _pitches(venue):
        for name, path in (("ground", surface), ("markings", lines)):
            draws.add(_pitch_part(name, i), path, matrix, transient=True)
    patches = {}
    for index, scene in enumerate(draws.scenes):
        if scene.camera not in patches:
            views = tuple(
                observer.camera(scene.camera, w, h) for w, h, _ in VIEWS
            )
            patches[scene.camera] = turf.blades(*args, views, sunlit=sunlit)
        for key, path in sorted(patches[scene.camera].items()):
            name = "ground" if key == "turf" else "markings"
            draws.add(
                _pitch_part(name, -1, "blades"),
                path,
                np.eye(4),
                index=index,
                transient=True,
            )


def _net(scene: Scene) -> tuple[bool, bool]:
    seed = scene.shoe_pair.source_seed if scene.shoe_pair else scene.frame.seed
    return (
        bool(np.random.default_rng([seed, 301]).integers(2) == 0),
        bool(np.random.default_rng([seed, 302]).integers(2)),
    )


def _goals(draws: Draws, venue: Venue) -> None:
    seed = draws.condition.seed
    goal = goals.choose(seed)
    asset = venue.goal_asset
    source = gltf.parts(asset.path)
    key = content_key(BUILDER, asset.sha256, goal.paint, goal.dark)
    frames = {}
    for name, mesh in goals.frame_parts(source, goal).items():
        path = draws.cache / "goals" / key / f"{name}.glb"
        if not path.exists():
            gltf.write(path, mesh)
        frames[name] = path
    line = (venue.field.length - venue.field.line_width) / 2
    for i, pitch in _pitches(venue):
        for j, end in enumerate((-1, 1)):
            local = np.diag([end, end, 1.0, 1.0])
            local[0, 3] = end * line
            matrix = pitch @ local
            for name, path in frames.items():
                if name.startswith("post"):
                    label = f"post_{end}_{end if name == 'post_pos' else -end}"
                else:
                    label = f"{name}_{end}"
                draws.add(_pitch_part(label, i), path, matrix)
            drape = source["drape_" + goal.drapes[j]]
            for index, scene in enumerate(draws.scenes):
                square, white = _net(scene) if i < 0 else (True, False)
                net = goals.style(goal.design, seed, square=square, white=white)
                key = content_key(
                    BUILDER,
                    asset.sha256,
                    goal.drapes[j],
                    seed + j,
                    astuple(net),
                )
                path = draws.scratch / "nets" / f"{key}.glb"
                if not path.exists():
                    gltf.write(path, [goals.weave(drape, net, seed + j)])
                draws.add(
                    _pitch_part("nets", i),
                    path,
                    matrix,
                    index=index if i < 0 else None,
                    transient=True,
                )
                if i >= 0:
                    break


def _shirt(draws: Draws, actor: Robot, cut: Asset) -> Path:
    from ..render.clothes import bib
    from . import observer

    color, design, number, *fold = actor.jersey.split("/")
    path = bib(cut, color, design, int(number), draws.cache)
    if not fold:
        return path
    key = content_key(BUILDER, digest(path), fold)
    target = draws.cache / "draped" / f"{key}.glb"
    if not target.exists():
        [part] = gltf.parts(path).values()
        gltf.write(target, [observer.drape(part, int(fold[0]))])
    return target


def _robot(
    draws: Draws, venue: Venue, index: int, actor: Robot, *, own: bool = False
) -> None:
    from . import observer, rig

    model = rig.model(actor.model, venue.lookup)
    matrices = model.transforms(actor)
    kind = "own_body" if own else "robot"
    owner = "observer" if own else actor.id
    for link, path in model.files.items():
        if own and link == "Head_1":
            continue
        shell = own and link == "Head_2"
        if shell:
            key = content_key(BUILDER, digest(path))
            path = draws.cache / "observer" / f"{key}.glb"
            if not path.exists():
                gltf.write(path, [observer.shell(model.meshes[link])])
        name = f"observer/{link}" if own else actor.id
        part = Part(name, link, kind, owner, model.owners[link])
        draws.add(part, path, matrices[link], index=index, robot=not shell)
    if actor.jersey:
        shirt = _shirt(draws, actor, venue.lookup(actor.model + "-bib"))
        name = "observer/jersey" if own else f"jersey/{actor.id}"
        part = Part(name, "jersey", kind, owner, model.root_link)
        draws.add(part, shirt, matrices[model.root_link], index=index)


def _actors(draws: Draws, venue: Venue) -> None:
    from ..render.clothes import ball, clothes

    library = (
        clothes(venue.lookup, draws.cache)
        if any(s.people for s in draws.scenes)
        else {}
    )
    for i, scene in enumerate(draws.scenes):
        for actor in scene.robots:
            _robot(draws, venue, i, actor)
        if scene.observer:
            _robot(draws, venue, i, scene.observer, own=True)
        for person in scene.people:
            name = f"people/{person.id}/{person.asset_id}"
            part = Part(name, "", "person", person.id, None)
            matrix = pose(*person.position, person.yaw)
            draws.add(part, library[person.asset_id].path, matrix, index=i)
        if item := scene.ball:
            path = ball(
                venue.lookup(item.asset_id), draws.condition, draws.scratch
            )
            matrix = np.eye(4)
            matrix[:3, 3] = item.position
            rotation = Rotation.from_quat(item.rotation, scalar_first=True)
            matrix[:3, :3] = rotation.as_matrix() * item.radius
            draws.add(
                Part("ball", "", "ball", "ball", None),
                path,
                matrix,
                index=i,
                transient=True,
            )


def assemble(
    scenes: tuple[Scene, ...],
    inputs: Inputs,
    cache: Path,
    *,
    scratch: Path | None = None,
) -> PreparedScene:
    """Build only used geometry. A batch can discard its own pile and cords."""
    from ..render.light import lights

    if not scenes or len({s.frame.group for s in scenes}) != 1:
        message = "Assembly requires one nonempty condition"
        raise ValueError(message)
    lookup = inputs.assets.__getitem__
    frame = scenes[0].frame
    venue = build(frame, lookup, inputs.captures.get(frame.allocation))
    for scene in scenes:
        if scene.props != venue.props or scene.neighbours != venue.neighbours:
            raise ValueError(scene.frame.name)
    draws = Draws(scenes, cache, scratch or cache)
    if venue.capture and venue.spec:
        survey, field = venue.capture.survey, venue.field
        ground = survey.ground(field.length, field.width, field.border)
        draws.proxy(_pitch_part("ground", -1), ground)
        draws.proxy(_pitch_part("markings", -1), survey.paint())
        for name, solid in survey.solids.items():
            part = (
                _pitch_part(name, -1)
                if name in GOAL_END
                else Part(name, "", "border_object", "environment", None)
            )
            draws.proxy(part, solid)
        _actors(draws, venue)
        return draws.finish(venue, {}, appearance=venue.spec.appearance)
    lighting = lights(draws.condition, venue.hall, lookup, cache)
    _turf(draws, venue, lighting)
    _goals(draws, venue)
    event = stadium.Event(lookup)
    _room(draws, venue, event, inputs.digest)
    _props(draws, venue, event, lighting["glow"])
    _actors(draws, venue)
    return draws.finish(venue, lighting)
