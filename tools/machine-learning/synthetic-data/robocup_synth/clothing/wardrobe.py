"""Assign four looks per person with tournament clothing colour shares."""

import json
from pathlib import Path

import numpy as np

OUTFITS = 4
PALETTE = json.loads(Path(__file__).with_name("wardrobe.json").read_text())
WORDS = ("TEAM", "HUMANOID", "ROBOTICS", "LAB", "SOCCER 25", "KICK", "LEAGUE")
STRAPS = ("1d3f8c", "b3262c", "202226", "2f7d4a", "d07a22", "5b2f86")


def wardrobe(cuts: dict[str, str]) -> dict[tuple[str, int], dict]:
    """Sample each category on an evenly spaced grid, then shuffle the picks."""
    rng = np.random.default_rng(20)

    def picks(category: str, count: int) -> list[dict]:
        rows = PALETTE[category]
        ends = np.cumsum([row["share"] for row in rows], dtype=float)
        grid = (np.arange(count) + rng.random()) / count * ends[-1]
        indices = np.searchsorted(ends, grid, side="right")
        return [rows[i] for i in rng.permutation(indices)]

    keys = [(name, i) for name in sorted(cuts) for i in range(OUTFITS)]
    long = [key for key in keys if cuts[key[0]] != "shorts"]
    shorts = [key for key in keys if cuts[key[0]] == "shorts"]
    bottoms = dict(zip(long, picks("trousers", len(long)), strict=True))
    bottoms.update(zip(shorts, picks("shorts", len(shorts)), strict=True))
    shoes = picks("shoes", len(keys))
    tops = picks("tops", len(keys))
    # Only long trousers can be worn without shoes.
    socked = {
        long[i] for i in rng.permutation(len(long))[: round(0.03 * len(keys))]
    }
    looks = {}
    for key, shoe, shirt in zip(keys, shoes, tops, strict=True):
        cut = cuts[key[0]]
        shade = bottoms[key]["group"]
        top = dict(shirt["look"], word=str(rng.choice(WORDS)))
        bottom = bottoms[key]["look"].copy()
        if cut == "jogger" and shade == "dark" and rng.random() < 0.5:
            bottom["stripe"] = str(rng.choice(["d8d8d4", "8f9297", "b3262c"]))
        color = str(
            rng.choice(["dfded9", "1c1d20", "8c8f93"], p=[0.5, 0.35, 0.15])
        )
        sock = {"color": color}
        if color == "dfded9" and rng.random() < 0.35:
            sock["band"] = str(rng.choice(["1d2f6a", "a8262c", "202226"]))
        family, style, colors = shoe["group"], shoe["style"], shoe["colors"]
        if key in socked:
            family, style = "socks", "sock"
            colors = {"upper": color, "sole": color}
        looks[key] = {
            "top": top,
            "bottom": bottom,
            "trousers": "shorts" if cut == "shorts" else shade,
            "shoe_style": style,
            "shoe_color": family,
            "shoe": {
                **dict.fromkeys(
                    ("panel", "mark", "laces", "tongue"), colors["upper"]
                ),
                "lining": {"light": "b9b8b3", "socks": color}.get(
                    family, "2a2b2e"
                ),
                "tread": "232427" if family == "dark" else colors["sole"],
                **colors,
                "dirt": float(rng.uniform(0.15, 0.8)),
            },
            "sock": sock,
            "strap": str(rng.choice(STRAPS)),
        }
    return looks
