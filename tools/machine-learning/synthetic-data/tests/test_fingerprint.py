"""Keep offline authoring code outside the runtime import graph."""

import ast
from importlib.util import resolve_name
from pathlib import Path

from robocup_synth import PROJECT, population


def _imports(path: Path) -> set[str]:
    package = ".".join(path.parent.relative_to(PROJECT).parts)
    tree = ast.parse(path.read_text())
    for node in ast.walk(tree):
        if (
            isinstance(node, ast.If)
            and isinstance(node.test, ast.Name)
            and node.test.id == "TYPE_CHECKING"
        ):
            node.body.clear()
    imports = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            imports.update(alias.name for alias in node.names)
        elif isinstance(node, ast.ImportFrom):
            base = resolve_name("." * node.level + (node.module or ""), package)
            imports.add(base)
            imports.update(f"{base}.{alias.name}" for alias in node.names)
    return imports


def test_runtime_imports_are_stamped() -> None:
    sources = set(population.runtime_sources())
    # These entry points run in other processes or load by name.
    root = PROJECT / "robocup_synth"
    for entry in (
        "__main__",
        "worker",
        "backend",
        "blender/links",
    ):
        assert root / f"{entry}.py" in sources
    offline = {
        ".".join(path.relative_to(PROJECT).with_suffix("").parts).removesuffix(
            ".__init__"
        )
        for path in root.rglob("*.py")
        if path not in sources
    }
    assert {
        "robocup_synth.blender.compare",
        "robocup_synth.captures.fit",
        "robocup_synth.poses.build",
    } <= offline
    for path in sources:
        assert not _imports(path) & offline, path
