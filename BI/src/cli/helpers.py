from __future__ import annotations

import os
import platform

if platform.machine() in ("aarch64", "arm64"):
    os.environ.setdefault("OPENBLAS_CORETYPE", "ARMV8")

from collections.abc import Sequence
from pathlib import Path


def parse_named_paths(paths: Sequence[Path]) -> dict[str, Path]:
    out: dict[str, Path] = {}

    for path in paths:
        strategy = str(path.parent.stem)

        out[strategy] = path

    return out


def get_ordered_runs(entry_path: Path) -> list[str]:
    sub_entries = []
    for sub_entry in os.listdir(entry_path):
        if sub_entry.startswith("run_") and (entry_path / sub_entry).is_dir():
            sub_entries.append(sub_entry)

    return sorted(sub_entries)
