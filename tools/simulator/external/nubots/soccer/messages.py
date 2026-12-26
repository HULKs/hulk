"""Generate Neutron C++ messages for the CPU role."""

import os
import subprocess
import sys
from pathlib import Path

root = Path(sys.argv[1])
scripts = root / "nuclear/cmake/Scripts"
builtin = root / "nuclear/message/proto"
shared = root / "shared"
os.environ["NEUTRON_BUILTIN_DIR"] = str(Path.cwd())
Path("python").mkdir(exist_ok=True)


def run(*args: str | Path) -> None:
    subprocess.run(args, check=True)  # noqa: S603 - fixed build tools, no shell


def protoc(*args: str | Path) -> None:
    run("protoc", "-I", builtin, *args)


protoc("--python_out=python", "--cpp_out=lite:.", *builtin.glob("*.proto"))
files = [f.relative_to(shared) for f in (shared / "message").rglob("*.proto")]
for f in files:
    f.parent.mkdir(parents=True, exist_ok=True)
    run(sys.executable, scripts / "repackage_message.py", shared / f, f)
protoc("-I.", "--cpp_out=lite:.", *files)
for f in files:
    protoc(
        "-I", shared, f"--descriptor_set_out={f.with_suffix('.pb')}", shared / f
    )
    run(sys.executable, scripts / "build_message_class.py", f.with_suffix(""))
