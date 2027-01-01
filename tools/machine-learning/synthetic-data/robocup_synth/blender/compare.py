"""Compare a packed Blender master with the same pose and light in Nyx."""

import argparse
import json
from pathlib import Path
from tempfile import TemporaryDirectory

import cv2
import numpy as np
from PIL import Image, ImageDraw, ImageFont

from .. import MODELS, staging
from ..camera import Camera
from ..color import srgb
from ..fields import FIELDS
from ..prepared import Instance, Layout, PreparedScene
from ..records import Part
from ..render.nyx import Runtime
from . import _robot, export, run
from .reference import W


def compare(source: Path, folder: Path) -> Image.Image:
    sky = folder / "sky.hdr"
    light = np.full((256, 512, 3), 0.22, np.float32)
    light[:88], light[:43], light[155:] = 0.72, 2, 0.085
    cv2.imwrite(str(sky), light)
    model = folder / "model.glb"
    export(source, model)
    run("robocup_synth.blender.reference", source, folder)
    visible, world = json.loads((folder / "view.json").read_bytes())
    pose = np.eye(4)
    if source.parent.parent == MODELS / "robots":
        pose[1:3, 1:3] = [[0, -1], [1, 0]]
    else:
        doc, data = staging.read_glb(model)
        doc["scenes"][0]["nodes"] = [
            i for i, n in enumerate(doc["nodes"]) if n.get("name") in visible
        ]
        model = folder / "pose.glb"
        staging._write_glb(model, doc, data)
    mesh = staging.Staging(folder).mesh(model, folder)
    camera = Camera(
        W,
        W,
        0.005,
        200,
        np.diag([1, -1, -1, 1]) @ np.linalg.inv(world),
        np.array([[W * 1.4, 0, W / 2], [0, W * 1.4, W / 2], [0, 0, 1.0]]),
    )
    part = Instance(Part(source.stem, "", "robot", "", None), mesh, None)
    lighting = {
        "glow": {},
        "lights": [],
        "path": str(sky),
        "rotation": 0,
        "intensity": 1,
    }
    layout = Layout((), FIELDS["small"], (part,), lighting)
    scene = PreparedScene(layout, pose[None, None], np.ones((1, 1), bool), ())
    runtime = Runtime([camera])
    try:
        with runtime.load(scene, [camera]) as loaded:
            loaded.upload(0, [camera])
            nyx = loaded.render(0)
    finally:
        runtime.shutdown()
    rgba = np.load(folder / "cycles.npy")
    rgb = rgba[:, :, :3].clip(0)
    cycles = 255 * srgb(rgb / (1 + rgb))
    sheet = Image.new("RGB", (2 * W, W + 34), "#192532")
    for x, label, image in ((0, "Cycles", cycles), (W, "Nyx", nyx)):
        ImageDraw.Draw(sheet).text(
            (x + 10, 7),
            f"{label}   {source.stem}",
            font=ImageFont.load_default(size=17),
        )
        pixels = np.where(rgba[:, :, 3:] > 0.5, image, 122)
        sheet.paste(Image.fromarray(pixels.astype(np.uint8)), (x, 34))
    return sheet


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("asset")
    name = parser.parse_args().asset
    source = (
        _robot(name)
        if name.lower() in {"k1", "t1", "t2"}
        else next((MODELS / "robocup").glob(f"*/{name}.blend"))
    )
    with TemporaryDirectory() as tmp:
        compare(source, Path(tmp).resolve()).save(f"{name}.png")
