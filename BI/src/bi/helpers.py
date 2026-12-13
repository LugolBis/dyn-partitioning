from __future__ import annotations

from pathlib import Path

import matplotlib.pyplot as plt
import pandas as pd
from matplotlib.ticker import FuncFormatter, LogLocator, NullFormatter


def human(x: float, _pos=None) -> str:
    for div, suffix in ((1e12, "T"), (1e9, "G"), (1e6, "M"), (1e3, "k")):
        if abs(x) >= div:
            return f"{x / div:.3g}{suffix}"
    return f"{x:.3g}"


def human_axis(ax, axis: str = "y") -> None:
    a = ax.yaxis if axis == "y" else ax.xaxis
    if a.get_scale() == "log":
        a.set_major_locator(
            LogLocator(base=10, numticks=20)
        )  # une graduation par décade
    a.set_major_formatter(FuncFormatter(human))
    a.set_minor_formatter(NullFormatter())


def pos(s: pd.Series) -> pd.Series:
    """Masque les valeurs <= 0 (axes logarithmiques)."""
    return s.where(s > 0)


def scatter_median(ax, x, y, color, label, window, log=False) -> None:
    """Nuage de points translucide + médiane glissante (en nombre de points)."""
    if log:
        y = pos(y)
    ax.scatter(x, y, s=5, color=color, alpha=0.22, linewidths=0, rasterized=True)
    med = y.rolling(window, center=True, min_periods=max(3, window // 5)).median()
    ax.plot(x, med, color=color, lw=1.8, label=label)


def merged_legend(ax, *others, **kw) -> None:
    handles, labels = ax.get_legend_handles_labels()
    for o in others:
        h, l = o.get_legend_handles_labels()
        handles += h
        labels += l
    ax.legend(handles, labels, **kw)


def save(fig, out_dir: Path, name: str, fmt: str, dpi: int, keep_open: bool) -> None:
    path = out_dir / f"{name}.{fmt}"
    fig.savefig(path, dpi=dpi, bbox_inches="tight")
    print(f"  -> {path}")
    if not keep_open:
        plt.close(fig)
