"""Generate an offline editor or validate and publish a private draft."""

import argparse
from pathlib import Path

import yaml

from ...fields import FIELDS
from . import fit
from .editor import edit


def main() -> None:
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("source", type=Path, help="Reference Gaussian PLY")
    cli.add_argument(
        "draft", type=Path, help="Private JSON or YAML observations"
    )
    cli.add_argument(
        "output", nargs="?", type=Path, help="Fresh venue directory"
    )
    cli.add_argument(
        "--division",
        choices=FIELDS,
        default="small",
        help="Starting dimensions for a new draft",
    )
    cli.add_argument("--credit", help="Rights and attribution for all inputs")
    args = cli.parse_args()
    try:
        if args.output is None:
            edit(args.source, args.draft, args.division)
        elif args.credit:
            fit(args.source, args.draft, args.output, credit=args.credit)
        else:
            cli.error("Supply --credit when publishing")
    except (ValueError, TypeError, OSError, yaml.YAMLError) as exc:
        cli.error(str(exc))
    print(args.draft.with_suffix(".fit.html").resolve().as_uri())


if __name__ == "__main__":
    main()
