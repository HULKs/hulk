"""Commands use one input resolver and the same run lock for release."""

import shlex
import sys
from pathlib import Path
from unittest.mock import patch

import pytest
from robocup_synth import inputs, labels, runner
from robocup_synth.__main__ import main


def test_commands(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture,
) -> None:
    def command(*args: str) -> None:
        monkeypatch.setattr(sys, "argv", ["robocup_synth", *args])
        main()

    output = str(tmp_path)
    recipe = tmp_path / "broken.yaml"
    recipe.write_text("[a")
    with pytest.raises(SystemExit):
        command("generate", "--recipe", str(recipe), "--output", output)
    assert len(capsys.readouterr().err.splitlines()) == 1
    with (
        patch.object(inputs, "resolve_inputs") as resolve,
        patch.object(runner, "run") as run,
        patch.object(labels, "release", create=True) as release,
        patch.object(labels, "validate", create=True) as validate,
    ):
        command("smoke", "--output", output)
        resolve.assert_called_with(None, [])
        assert run.call_args.kwargs["smoke"]
        assert run.call_args.kwargs["device"] == 0
        assert run.call_args.kwargs["planners"] == 2
        command(
            "generate",
            "--output",
            output,
            "--device",
            "1",
            "--range",
            "4500:",
            "--planners",
            "3",
            "--recipe",
            "tiny",
            "--asset-dir",
            "a",
            "--asset-dir",
            "b",
        )
        resolve.assert_called_with(Path("tiny"), [Path("a"), Path("b")])
        assert not run.call_args.kwargs["smoke"]
        assert run.call_args.kwargs["device"] == 1
        assert run.call_args.kwargs["start"] == 4500
        assert run.call_args.kwargs["stop"] is None
        assert run.call_args.kwargs["planners"] == 3
        run.side_effect = KeyboardInterrupt
        with pytest.raises(SystemExit) as stopped:
            command("generate", "--output", "two words", "--asset-dir", "a")
        assert stopped.value.code == 130
        assert capsys.readouterr().err.splitlines() == [
            f"Finished frames kept. Resume with {shlex.quote(sys.executable)} "
            "-m robocup_synth generate --output 'two words' --asset-dir a"
        ]
        with runner.locked(tmp_path), pytest.raises(SystemExit):
            command("release", "--source", output, "--output", "new")
        release.assert_not_called()
        command(
            "release",
            "--source",
            output,
            "--output",
            "new",
            "--hardlink",
            "--workers",
            "3",
        )
        release.assert_called_once_with(
            tmp_path,
            Path("new"),
            resolve.return_value,
            hardlink=True,
            workers=3,
        )
        command("validate", "new", "--workers", "2")
        validate.assert_called_once_with(Path("new"), workers=2)
