"""Public recipe, field geometry and schedules before actor placement."""

from collections import Counter
from pathlib import Path

import pytest
from robocup_synth.fields import FIELDS
from robocup_synth.recipe import load_recipe
from robocup_synth.scene.schedule import (
    RARE_POSES,
    frames,
    pose_weights,
    rare_minimum,
    shoe_pairs,
)

RECIPE = Path(__file__).parents[1] / "recipes/paired.yaml"


def test_whole_population() -> None:
    allocations = load_recipe(RECIPE)
    slots = [
        frame for allocation in allocations for frame in frames(allocation)
    ]
    assert len(slots) == len({f.name for f in slots}) == 9000
    assert len({f.seed for f in slots}) == 9000
    assert Counter(f.split for f in slots) == {
        "train": 7200,
        "val": 900,
        "test": 900,
    }
    for venue in ("stadium", "convention-hall"):
        batch = [f for f in slots if f.condition.venue == venue]
        assert Counter(f.split for f in batch) == {
            "train": 3600,
            "val": 450,
            "test": 450,
        }
    assert max(Counter(f.condition for f in slots).values()) == 4
    assert all(0 <= f.condition.ball_wear <= 0.2 for f in slots)
    assert sum(f.condition.ball_wear == 0 for f in slots) == 3012
    assert slots[900].name == "stadium--medium_000000"
    assert slots[1800].seed == 610200000
    assert slots[0].split == "test" and slots[0].condition.seed == 2610000015
    assert sum(f.close_play for f in slots) == 1418
    assert Counter(f.target for f in slots if f.target) == {
        "goal_mouth": 564,
        "sideline": 558,
        "small_ball_near_feet": 750,
    }
    assert Counter(f.condition.paint for f in slots) == {
        "spray": 4314,
        "tape": 1824,
        "carpet_fibers": 1458,
        "carpet_print": 1404,
    }
    assert Counter(f.condition.severity for f in slots) == {
        "ordinary": 6178,
        "challenging": 1819,
        "harsh": 1003,
    }
    assert sum(f.ball_asset == "polyhaven_football" for f in slots) == 394
    assert all(f.mode == "positive" for f in slots if f.target)


@pytest.mark.parametrize(
    ("setting", "replacement"),
    [
        ("seed:", "extra: 1\n  seed:"),
        ("seed:", "seed: 5\n  seed:"),
        ("900", "true"),
        ("900", "100001"),
        ("name: stadium", "name: convention-hall"),
        ("[classic, dleom_football", "[classic, classic"),
        ("venue: stadium", "venue: hall"),
        ("610000000", "-1"),
        ("610000000", "611100005"),
    ],
)
def test_reject_ambiguous_allocations(
    tmp_path: Path, setting: str, replacement: str
) -> None:
    path = tmp_path / "recipe.yaml"
    path.write_text(RECIPE.read_text().replace(setting, replacement, 1))
    with pytest.raises(ValueError):
        load_recipe(path)


def test_paint_and_posts_keep_landmarks_fixed() -> None:
    assert [f.ball_radius for f in FIELDS.values()] == [0.075, 0.095, 0.11]
    for f in FIELDS.values():
        drawn = f.restroke(0.08).with_goal(0.09, 0.7)
        for key in (
            "length",
            "width",
            "penalty_area_length",
            "penalty_area_width",
            "goal_area_width",
            "goal_area_length",
            "center_diameter",
        ):
            assert getattr(drawn, key) - drawn.line_width == pytest.approx(
                getattr(f, key) - f.line_width
            )
        assert drawn.length / 2 - drawn.penalty_distance == pytest.approx(
            f.length / 2 - f.penalty_distance
        )
        assert drawn.length / 2 + drawn.border == pytest.approx(
            f.length / 2 + f.border
        )
        assert drawn.goal_width + drawn.post_diameter == pytest.approx(
            f.goal_width + f.post_diameter
        )
        assert drawn.goal_height + drawn.post_diameter / 2 == pytest.approx(
            f.goal_height + f.post_diameter / 2
        )


def test_role_and_split_reservations() -> None:
    assert pose_weights("substitute") == {"standing": 15, "lying": 3}
    assert pose_weights("kicker") == {"kicking": 100}
    assert set(RARE_POSES) <= pose_weights("player").keys()
    assert "random" not in pose_weights("goalkeeper")
    assert [rare_minimum(n) for n in (49, 50, 149, 150)] == [0, 1, 1, 2]
    assert [shoe_pairs(n) for n in (720, 90, 480, 60)] == [14, 2, 10, 1]
