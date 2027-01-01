"""Calibrate from the generated Gaussian rows alone, withholding checks."""

import json
from pathlib import Path

import numpy as np
import pytest
import yaml
from robocup_synth.assets import load_assets
from robocup_synth.captures.fit import doubtful_stretches, fit
from robocup_synth.captures.fit.registration import (
    CHECKS,
    CONTROL,
    POSTS,
    Draft,
    register,
    transform,
)
from robocup_synth.captures.venue import load_venue
from splat_fixture import ALIGNMENT, FIELD, PILLAR, height, write_pitch


def source(xyz: np.ndarray) -> list:
    return transform(np.linalg.inv(ALIGNMENT.matrix()), xyz).tolist()


def payload(path: Path) -> tuple:
    data = bytearray(path.read_bytes())
    rows = np.frombuffer(
        data, "<f4", offset=data.index(b"end_header\n") + 11
    ).reshape(-1, 14)
    return data, rows, transform(ALIGNMENT.matrix(), rows[:, :3]).T


@pytest.fixture
def draft(tmp_path: Path) -> dict:
    write_pitch(tmp_path)
    with np.load(tmp_path / "survey.npz") as s:
        points = dict(zip(s["anchor_ids"], s["anchor_xyz"], strict=True))
    for k in POSTS:
        points[k + "_top"] = points[k] + np.array(
            [0, 0, FIELD.goal_height + FIELD.post_diameter / 2]
        )
    x, y = PILLAR
    data = yaml.safe_load((tmp_path / "venue.yaml").read_text())
    span = "supports_1[0] [4.7, 1.0, 0.04] to [5.0, -1.0, 0.04] m"
    return {
        k: data[k] for k in ("field_id", "field", "response", "appearances")
    } | {
        "baseline": FIELD.length - FIELD.line_width,
        "width_check": FIELD.width - FIELD.line_width,
        "picks": {k: source(points[k]) for k in [*CONTROL, *POSTS]}
        | {"above": source(np.array([3, 0, 1]))},
        "elevations": {k: float(points[k][2]) for k in CONTROL},
        "checks": {k: source(points[k]) for k in CHECKS},
        "coverage": [[-4, -3], [4, -3], [4, 3], [-4, 3]],
        "heights": [0.2, 2],
        "blockers": {
            "pillar": [
                [[x + i, y + j] for i in [-0.1, 0.1] for j in [-0.1, 0.1]],
                2,
            ]
        },
        "confirm": {k: ["supports_1", span] for k in ("main.ply", "west.ply")},
        "rails": {
            "supports_1": [
                [0.02, [[4.7, 1, 0.04], [5, 1, 0.04], [5, -1, 0.04]]]
            ]
        },
    }


def run(tmp_path: Path, draft: dict) -> Path:
    obs = tmp_path / "draft.json"
    obs.write_text(json.dumps(draft))
    output = tmp_path / "venue"
    fit(tmp_path / "main.ply", obs, output, credit='Generated\nfor "testing"')
    return output


def test_survey_warnings(
    tmp_path: Path, draft: dict, capsys: pytest.CaptureFixture
) -> None:
    draft["response"]["detail"] = "baked"
    draft["lamps"] = [[0, 0, 1.3, 1, 1, 1, 1, flag] for flag in (0, 1)]
    output = run(tmp_path, draft)
    warnings = capsys.readouterr().err
    assert "response.detail: noise or a tile" in warnings
    assert "Shadow lamp 2" in warnings and "Shadow lamp 1" not in warnings
    assert "Shadow lamp 2" in (output / "fit.txt").read_text()


def test_recover(tmp_path: Path, draft: dict) -> None:
    output = run(tmp_path, draft)
    assets, _ = load_assets(output)
    venue = load_venue(assets.__getitem__, "test")
    np.testing.assert_allclose(
        venue.manifest.source_to_field.matrix(), ALIGNMENT.matrix(), atol=4e-5
    )
    survey = venue.survey
    xy = np.array([[0, 0], [1, 1], [-3, 1]])
    np.testing.assert_allclose(survey.height_at(xy), height(xy), atol=0.0001)
    assert len(survey.anchors) == 31
    assert len(survey.ribbons) == 23
    assert survey.supports(np.array([0, 0, 0.4]))
    assert not survey.supports(np.array([0, 0, 0.1]))
    assert not survey.supports(np.array([0, 0, 2.01]))
    line = survey.ribbons["center_line"]
    assert np.all(line[:, :, 2] > survey.height_at(line[:, :, :2]))
    assert np.ptp(survey.solids["crossbar_1"].vertices[:, 0]) == pytest.approx(
        FIELD.post_diameter, abs=0.001
    )
    assert not survey.supports(np.array([4.1, 0, 1]))
    np.testing.assert_allclose(survey.lamps[0, :3], [0, 0, 4], atol=0.0001)
    np.testing.assert_allclose(
        np.ptp(survey.solids["pillar"].vertices, axis=0),
        [0.2, 0.2, 2],
        atol=0.002,
    )
    assert "supports_1" in survey.solids
    assert 'Generated\nfor "testing"' in (output / "CREDITS.md").read_text()
    assert assets["test"].credit == 'Generated for "testing"'
    with np.load(tmp_path / "survey.npz") as original:
        for name, expected in zip(
            original["anchor_ids"], original["anchor_xyz"], strict=True
        ):
            np.testing.assert_allclose(
                survey.anchors[name][1], expected, atol=0.001
            )
            restored = transform(
                np.linalg.inv(venue.manifest.source_to_field.matrix()),
                survey.anchors[name][1],
            )
            np.testing.assert_allclose(restored, source(expected), atol=0.002)
    assert "Fit checks passed" in (tmp_path / "draft.fit.html").read_text()
    with pytest.raises(FileExistsError):
        run(tmp_path, draft)


@pytest.mark.parametrize(
    "name", ["ground", "markings", "nets", "ball", "center_0"]
)
def test_reserved_parts(tmp_path: Path, draft: dict, name: str) -> None:
    draft["blockers"][name] = draft["blockers"].pop("pillar")
    if name == "center_0":
        draft["hand"] = {"center_0": [0.05, [[-0.05, 0, 0], [0.05, 0, 0]]]}
    with pytest.raises(ValueError, match=name):
        run(tmp_path, draft)
    assert not (tmp_path / "venue").exists()


def test_directional_meter_needs_harmonics(tmp_path: Path, draft: dict) -> None:
    draft["response"]["turf_direction_z"] = -0.5
    with pytest.raises(ValueError, match="degree-three"):
        run(tmp_path, draft)
    assert not (tmp_path / "venue").exists()


def test_missing_goal(tmp_path: Path, draft: dict) -> None:
    draft["omit"] = ["post_-1_-1", "post_-1_1", "crossbar_-1"]
    for name in draft["omit"][:2]:
        del draft["checks"][name + "_top"]
    with pytest.raises(ValueError, match="Missing goal survey"):
        run(tmp_path, draft)


def test_orientation_and_scale(draft: dict) -> None:
    d = Draft.model_validate(draft)
    rng = np.random.default_rng(16)
    noisy = {k: p + rng.normal(0, 0.003, 3) for k, p in d.picks.items()}
    pose, _ = register(d.model_copy(update={"picks": noisy}), [])
    np.testing.assert_allclose(pose.matrix(), ALIGNMENT.matrix(), atol=0.003)
    for mapping, error in [
        ({k: [i, 0, 0] for i, k in enumerate(d.picks)}, "Collinear"),
        ({k: v for k, v in d.picks.items() if k != CONTROL[1]}, "Missing"),
        (dict(d.picks, above=source(np.array([2, 0, -1]))), "Reflected"),
        (d.picks | {CONTROL[0]: [1, 2, 3]}, "misplaced"),
        (
            d.picks
            | {k: d.picks[CONTROL[i ^ 2]] for i, k in enumerate(CONTROL[:4])},
            "swapped",
        ),
    ]:
        with pytest.raises(ValueError, match=error):
            register(d.model_copy(update={"picks": mapping}), [])
    with pytest.raises(ValueError, match="width"):
        register(d.model_copy(update={"width_check": 4}), [])


def test_marks_and_gaps(tmp_path: Path, draft: dict) -> None:
    # A measured triangle soup can have unwelded seams.
    with np.load(tmp_path / "survey.npz") as s:
        draft["ribbons"] = {
            "center_line": s["line.center_line"][[0, -1]].tolist()
        }
        faces = s["faces.crossbar_1"]
        soup = s["vertices.crossbar_1"][faces].reshape(-1, 3)
        draft["meshes"] = {
            "crossbar_1": [
                soup.tolist(),
                np.arange(len(soup)).reshape(-1, 3).tolist(),
            ]
        }
    draft.update(
        omit=["center"],
        hand={"sideline_1_0": [0.045, [[-4.5, 2.975, 0], [-2.7, 2.975, 0]]]},
        gaps={"sideline_1": [[0.2, 0.3], [0.6, 0.7]]},
        ignore=[{"class_name": "Ball", "center": [2, 1, 0.1], "radius": 0.13}],
    )
    assets, _ = load_assets(run(tmp_path, draft))
    v = load_venue(assets.__getitem__, "test")
    assert len(v.survey.solids["crossbar_1"].vertices) == 8
    assert len(v.survey.ribbons["center_line"]) == 2
    assert "center" not in v.survey.anchors
    assert "center_0" not in v.survey.ribbons
    assert v.manifest.ignore[0].radius == 0.13
    parts = [v.survey.ribbons[f"sideline_1_{i}"] for i in range(3)]
    assert "sideline_1_0" in (tmp_path / "venue" / "fit.txt").read_text()
    assert np.ptp(parts[0][0, :, 1]) == pytest.approx(0.045)
    assert parts[0][-1, 0, 0] + 0.85 < parts[1][0, 0, 0]
    assert parts[1][-1, 0, 0] + 0.85 < parts[2][0, 0, 0]


def test_doubts(
    tmp_path: Path, draft: dict, monkeypatch: pytest.MonkeyPatch
) -> None:
    from robocup_synth.captures import fit as tool

    points = [[1, 2.975, 0.033], [1.5, 2.975, 0.034]]
    draft["doubts"] = {"tape": points}
    arrays = {}
    monkeypatch.setattr(tool, "publish", lambda *a: arrays.update(a[3]))
    run(tmp_path, draft)
    np.testing.assert_array_equal(arrays["doubt.tape"], points)
    # A parallel trace within 25 mm can fall between consecutive stations.
    line = np.array(
        [[[0.9875, y, 0.033], [1.5125, y, 0.034]] for y in (2.974, 3.024)]
    ).swapaxes(0, 1)
    doubtful_stretches(Draft.model_validate(draft), {"line.edge": line})
    for endpoint in [points[0], [1.001, 2.975, 0.033], [1.5, 2.975, 1]]:
        points[1] = endpoint
        with pytest.raises(ValueError, match="sideline_1"):
            doubtful_stretches(Draft.model_validate(draft), arrays)


@pytest.mark.parametrize(
    ("key", "error"),
    [
        ("checks", "Withheld"),
        ("arm", "Missing arm"),
        ("planes", "coverage"),
        ("volume", "disagrees"),
        ("upright", "disagrees"),
        ("sideline", "disagrees"),
        ("pillar", "west.ply pillar"),
        ("center_gap", "Invalid gaps on center_0"),
        ("collision", "Reserved goal part"),
        ("coverage", "footprint"),
    ],
)
def test_refuse(tmp_path: Path, draft: dict, key: str, error: str) -> None:
    if key == "checks":
        draft[key][CHECKS[0]][0] += 0.06
    elif key == "arm":
        draft["omit"] = ["penalty_1_0"]
    elif key == "center_gap":
        draft["gaps"] = {"center_0": [[0.45, 0.55]]}
    elif key == "collision":
        draft["blockers"]["crossbar_1"] = draft["blockers"].pop("pillar")
    elif key == "planes":
        draft[key] = [[0, 0, 1, 1]]
    elif key in {"volume", "upright", "sideline", "pillar"}:
        ply = tmp_path / "west.ply"
        data, rows, (x, y, z) = payload(ply)
        if key == "pillar":
            rows[
                (abs(x - PILLAR[0]) < 0.01) & (abs(y - PILLAR[1]) < 0.01), 1
            ] += 0.6
        elif key == "upright":
            rows[(x > 4.4) & (z > 0.4), 1] += 0.1
        elif key == "sideline":
            rows[(x > 0.1) & (x < 0.4) & (y > 2.96), 0] -= 0.12
        else:
            rows[:, 2] += 0.08
        ply.write_bytes(data)
    else:
        draft[key] = []
    with pytest.raises(ValueError, match=error):
        run(tmp_path, draft)
    assert not (tmp_path / "venue").exists()
    assert error in (tmp_path / "draft.fit.html").read_text()


def test_editor_resumes_source_picks(tmp_path: Path, draft: dict) -> None:
    from robocup_synth.captures.fit.editor import edit

    path = tmp_path / "draft.json"
    page = path.with_suffix(".fit.html")
    source = tmp_path / "main.ply"
    original = source.read_bytes()
    page.symlink_to(source)
    edit(tmp_path / "main.ply", path, "small")
    assert source.read_bytes() == original
    assert "Save draft" in page.read_text()
    draft["field"]["width"] = 4
    path.write_text(json.dumps(draft))
    edit(tmp_path / "main.ply", path, "small")
    html = page.read_text()
    assert "Metric plan ready" in html
    matrix = register(Draft.model_validate(draft), [])[0].matrix()
    assert json.dumps(np.linalg.inv(matrix).tolist()) in html
    assert '"width": 6.' in html
    assert json.dumps(draft["checks"]) in html
    assert "https://" not in html


def test_report_failure_prevents_publication(
    tmp_path: Path, draft: dict
) -> None:
    (tmp_path / "draft.fit.html").mkdir()
    with pytest.raises(OSError):
        run(tmp_path, draft)
    assert not (tmp_path / "venue").exists()


def test_one_post_refines_without_moving_the_field(
    tmp_path: Path, draft: dict
) -> None:
    for path in tmp_path.glob("*.ply"):
        data, rows, (x, y, z) = payload(path)
        upright = (x > 4.4) & (abs(y - 0.95) < 0.01) & (z > 0.08)
        rows[upright, 1] += 0.04
        path.write_bytes(data)
    draft["checks"]["post_1_1_top"][1] += 0.04
    assets, _ = load_assets(run(tmp_path, draft))
    v = load_venue(assets.__getitem__, "test")
    pos = v.survey.anchors
    assert pos["post_1_1"][1][0] - pos["post_1_-1"][1][0] == pytest.approx(
        0.02, abs=0.0001
    )
    assert pos["corner_1_1"][1][0] == pytest.approx(4.475, abs=0.0001)


def test_ignore_class(draft: dict) -> None:
    draft["ignore"] = [
        {"class_name": "ball", "center": [0, 0, 0], "radius": 0.1}
    ]
    with pytest.raises(ValueError, match="ball"):
        Draft.model_validate(draft)


def test_changed_input(
    tmp_path: Path, draft: dict, monkeypatch: pytest.MonkeyPatch
) -> None:
    from robocup_synth.captures import fit as tool

    def replace(*_args: object) -> None:
        (tmp_path / "west.ply").write_bytes(
            (tmp_path / "main.ply").read_bytes()
        )

    monkeypatch.setattr(tool, "page", replace)
    with pytest.raises(ValueError, match=r"west.ply"):
        run(tmp_path, draft)
    assert not (tmp_path / "venue").exists()


@pytest.mark.parametrize("name", ["halfway_1", "corner_1_1", "post_1_1"])
def test_pick_matches_axis(tmp_path: Path, draft: dict, name: str) -> None:
    draft["picks"][name][2 if name.startswith("post") else 1] += 0.17
    with pytest.raises(ValueError, match=name):
        run(tmp_path, draft)


def test_faint_volume(tmp_path: Path, draft: dict) -> None:
    path = tmp_path / "west.ply"
    data, rows, _ = payload(path)
    rows[:, 6] = -1  # Visible to the survey, too faint for metering.
    path.write_bytes(data)
    with pytest.raises(ValueError, match=r"west\.ply .*carpet"):
        run(tmp_path, draft)
    assert not (tmp_path / "venue").exists()


def test_unknown_pick(tmp_path: Path, draft: dict) -> None:
    draft["picks"]["post1__1"] = [0, 0, 0]
    with pytest.raises(ValueError, match=r"Unknown picks.*post1__1"):
        run(tmp_path, draft)


def test_unresolved_keeps_overlays(tmp_path: Path, draft: dict) -> None:
    for path in tmp_path.glob("*.ply"):
        data, rows, (x, y, z) = payload(path)
        rows[
            ((abs(y) > 2.9) & (abs(x) < 2)) | ((z > 0.8) & (abs(y) < 0.8)), 6
        ] = -10
        path.write_bytes(data)
    with pytest.raises(ValueError, match="unsupported"):
        run(tmp_path, draft)
    html = (tmp_path / "draft.fit.html").read_text()
    for part in ["sideline_-1", "sideline_1", "crossbar_1", "crossbar_-1"]:
        assert f"west.ply {part}" in html
    assert '"lines": [[[' in html
    assert not (tmp_path / "venue").exists()


@pytest.mark.parametrize(
    "case", ["sideways", "raised", "wide", "missing", "hand", "rail"]
)
def test_local_evidence(tmp_path: Path, draft: dict, case: str) -> None:
    key = "sideline_1"
    with np.load(tmp_path / "survey.npz") as s:
        stripe = s["line." + key]
    middle = abs(stripe[:, 0, 0] - 1) < 0.45
    if case == "sideways":
        stripe[middle, :, 1] -= 0.27
    elif case == "raised":
        stripe[middle, :, 2] += 0.35
    elif case == "wide":
        stripe[:, :, 1] = 2.975 + 10 * (stripe[:, :, 1] - 2.975)
    elif case == "rail":
        key = "rail"
        rail = [
            [4.475, y, 1.27 if abs(y) > 0.3 else 1.65]
            for y in (-0.95, -0.31, -0.3, 0.3, 0.31, 0.95)
        ]
        draft["rails"][key] = [[0.025, rail]]
    else:
        path = tmp_path / "west.ply"
        data, rows, (x, y, _) = payload(path)
        rows[(abs(y - 2.975) < 0.005) & (abs(x - 0.9) < 0.6), 6] = -10
        path.write_bytes(data)
    if case == "hand":
        draft["hand"] = {key: [0.05, stripe[[0, -1]].mean(1).tolist()]}
    elif case != "rail":
        draft["ribbons"] = {key: stripe.tolist()}
    with pytest.raises(ValueError, match=key) as error:
        run(tmp_path, draft)
    if case == "missing":
        span = (
            str(error.value).removeprefix("west.ply ").split(" unsupported")[0]
        )
        draft["confirm"]["west.ply"].append(span)
        assert run(tmp_path, draft).is_dir()
        return
    if case in {"rail", "hand"}:
        assert "west.ply" in str(error.value)
        assert " m" in str(error.value)
    assert not (tmp_path / "venue").exists()


def test_short_corner(tmp_path: Path, draft: dict) -> None:
    draft["field"]["goal_area_length"] -= 0.06
    assets, _ = load_assets(run(tmp_path, draft))
    s = load_venue(assets.__getitem__, "test").survey
    end = s.ribbons["goal_area_side_1_1"][-1].mean(0)
    assert np.linalg.norm(end - s.anchors["goal_area_front_1_1"][1]) < 0.005


def test_declared_broken_crossing(tmp_path: Path, draft: dict) -> None:
    draft["gaps"] = {"sideline_1": [[0.51, 0.65]]}
    draft["ignore_crossings"] = {"halfway_1": "XSpot"}
    with pytest.raises(ValueError, match=r"halfway_1.*LSpot"):
        run(tmp_path, draft)
    draft["ignore_crossings"]["halfway_1"] = "LSpot"
    assets, _ = load_assets(run(tmp_path, draft))
    venue = load_venue(assets.__getitem__, "test")
    assert venue.survey.anchors["halfway_1"][0] == "TSpot"
    assert venue.manifest.ignore_crossings == {"halfway_1": "LSpot"}


@pytest.mark.parametrize("name", ["circle_1", "halfway_1"])
def test_gap(tmp_path: Path, draft: dict, name: str) -> None:
    draft["gaps"] = (
        {"center_circle": [[0.24, 0.26]]}
        if name == "circle_1"
        else {"sideline_1": [[0.51, 0.65]]}
    )
    with pytest.raises(ValueError, match=name):
        run(tmp_path, draft)
    draft["omit"] = [name]
    draft["checks"].pop(name, None)
    assets, _ = load_assets(run(tmp_path, draft))
    anchors = load_venue(assets.__getitem__, "test").survey.anchors
    assert name not in anchors and "circle_-1" in anchors


@pytest.mark.parametrize(
    ("key", "value"),
    [
        ("hand", [0.05, []]),
        ("doubts", [[1, 2, 3]]),
        ("ribbons", []),
        ("rails", [[0.02, []]]),
    ],
)
def test_short_path(draft: dict, key: str, value: list) -> None:
    draft[key] = {"stroke": value}
    with pytest.raises(ValueError, match="at least 2"):
        Draft.model_validate(draft)
