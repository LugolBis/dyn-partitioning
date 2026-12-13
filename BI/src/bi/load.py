from __future__ import annotations

import sys
from pathlib import Path

import numpy as np
import pandas as pd

from bi.constants import REQUIRED


def load_data(path: Path, n_nodes: int | None) -> tuple[pd.DataFrame, int]:
    df = pd.read_csv(path)
    missing = [c for c in REQUIRED if c not in df.columns]
    if missing:
        sys.exit(f"Colonnes manquantes dans {path} : {', '.join(missing)}")

    df = df.sort_values("round").reset_index(drop=True)
    df["triggered"] = (
        df["triggered"].astype(str).str.strip().str.lower().isin(["true", "1"])
    )

    if n_nodes is None:
        # Au plus N-1 bornes distinctes peuvent bouger : on déduit N du max observé.
        n_nodes = int(df["migrations"].max()) + 1
    n_cuts = max(n_nodes - 1, 1)

    def ratio(num: pd.Series, den: pd.Series) -> pd.Series:
        return num / den.where(den > 0)

    df["ideal_load"] = np.ceil(df["total_objects"] / n_nodes).clip(lower=1)
    df["imb_before"] = df["max_load_before"] / df["ideal_load"]
    df["imb_after"] = df["max_load_after"] / df["ideal_load"]
    df["cuts_frac"] = df["migrations"] / n_cuts
    df["reloc_frac"] = ratio(df["objects_relocated"], df["total_objects"])
    df["hops_per_obj"] = ratio(df["objects_moved"], df["objects_relocated"])
    df["load_gain"] = df["max_load_before"] - df["max_load_after"]
    return df, n_nodes


def rolling_ratio(num: pd.Series, den: pd.Series, window: int) -> pd.Series:
    """Rapport des sommes glissantes (plus robuste que la moyenne des rapports)."""
    n = num.rolling(window, center=True, min_periods=1).sum()
    d = den.rolling(window, center=True, min_periods=1).sum()
    return n / d.where(d > 0)
