"""Check release metadata without importing application code."""

import ast
import re
import sys
import tomllib
from pathlib import Path


def verify(root: Path, ref: str) -> str:
    version = tomllib.loads((root / "pyproject.toml").read_text())["project"]["version"]
    module = ast.parse((root / "reelvault/__init__.py").read_text())
    values = [
        ast.literal_eval(stmt.value)
        for stmt in module.body
        if isinstance(stmt, ast.Assign)
        and any(isinstance(t, ast.Name) and t.id == "__version__" for t in stmt.targets)
    ]
    if values != [version] or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("backend version mismatch")
    if ref == "refs/heads/main":
        return version
    tag = ref.removeprefix("refs/tags/v")
    if (
        not ref.startswith("refs/tags/v")
        or not re.fullmatch(
            re.escape(version) + r"(?:-[0-9A-Za-z]+(?:[.-][0-9A-Za-z]+)*)?", tag
        )
        or len(tag) > 128
    ):
        raise ValueError("select main for a dry run or a matching version tag")
    return tag


if __name__ == "__main__":
    print(verify(Path("backend"), sys.argv[1]))
