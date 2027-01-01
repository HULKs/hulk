"""Generate paired images or publish and validate a finished dataset."""

import os
import shlex
import signal
import subprocess
import sys
from argparse import ArgumentParser
from pathlib import Path

import yaml


def _range(value: str) -> tuple[int, int | None]:
    start, stop = value.split(":")
    return int(start or 0), int(stop) if stop else None


def main() -> None:
    # Set native thread limits before NumPy or OpenCV is imported.
    for library in (
        "OMP",
        "OPENBLAS",
        "MKL",
        "NUMEXPR",
        "NUMBA",
        "RAYON",
        "TBB",
    ):
        os.environ[f"{library}_NUM_THREADS"] = "1"
    os.environ["OPENCV_FOR_THREADS_NUM"] = "1"
    from . import inputs, runner

    parser = ArgumentParser(prog="python -m robocup_synth", description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    for name, description in (
        ("smoke", "Render a pair per venue or captured appearance"),
        ("generate", "Start or resume a recipe"),
    ):
        render = commands.add_parser(name, help=description)
        inputs.add_inputs(render, smoke=name == "smoke")
        render.add_argument("--output", type=Path, required=True)
        render.add_argument(
            "--device",
            type=int,
            default=0,
            help="Visible PyTorch device index (default: 0)",
        )
        render.add_argument(
            "--range",
            type=_range,
            default=(0, None),
            metavar="START:STOP",
            help="Zero-based first pair of each batch (stop excluded)",
        )
        render.add_argument(
            "--planners",
            type=int,
            default=2,
            help="CPU preparation processes (default: 2)",
        )
    release = commands.add_parser("release", help="Export a complete run")
    inputs.add_inputs(release)
    release.add_argument("--source", type=Path, required=True)
    release.add_argument("--output", type=Path, required=True)
    release.add_argument(
        "--hardlink",
        action="store_true",
        help="Share image files with the run on the same filesystem",
    )
    check = commands.add_parser("validate", help="Verify a published dataset")
    check.add_argument("destination", type=Path)
    for command in (release, check):
        command.add_argument(
            "--workers",
            type=int,
            default=min(4, len(os.sched_getaffinity(0))),
            help="Parallel CPU processes (default: up to four)",
        )
    args = parser.parse_args()
    try:
        if args.command == "validate":
            from .labels import validate

            validate(args.destination, workers=args.workers)
            return
        resolved = inputs.resolve_inputs(args.recipe, args.asset_dir)
        if args.command == "release":
            from .labels import release as export

            with runner.locked(args.source):
                export(
                    args.source,
                    args.output,
                    resolved,
                    hardlink=args.hardlink,
                    workers=args.workers,
                )
            return
        start, stop = args.range
        runner.run(
            args.output.absolute(),
            resolved,
            backend="robocup_synth.backend",
            device=args.device,
            start=start,
            stop=stop,
            planners=args.planners,
            smoke=args.command == "smoke",
        )
    except KeyboardInterrupt:
        if args.command in ("generate", "smoke"):
            cmd = shlex.join(
                [sys.executable, "-m", "robocup_synth", *sys.argv[1:]]
            )
            parser.exit(130, f"Finished frames kept. Resume with {cmd}\n")
        parser.exit(130, "Interrupted\n")
    except yaml.YAMLError as error:
        parser.exit(1, " ".join(str(error).split()) + "\n")
    except (
        OSError,
        ValueError,
        RuntimeError,
        subprocess.SubprocessError,
    ) as error:
        parser.exit(1, f"{error}\n")


def _interrupt(signum: int, _frame: object) -> None:
    # Let a second interrupt terminate even while workers are shutting down.
    signal.signal(signum, signal.SIG_DFL)
    raise KeyboardInterrupt


if __name__ == "__main__":
    signal.signal(signal.SIGINT, _interrupt)
    main()
