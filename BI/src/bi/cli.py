from __future__ import annotations

import argparse
import os
import platform
from pathlib import Path

import matplotlib.pyplot as plt

from bi.figures import (
    fig_amplification,
    fig_benefit,
    fig_cost_per_round,
    fig_magnitude,
    fig_overview,
    fig_time,
)
from bi.helpers import save
from bi.load import load_data
from bi.summary import summary_text


def main() -> None:
    p = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    p.add_argument(
        "csv",
        nargs="?",
        default="rounds.csv",
        type=Path,
        help="CSV des rounds (défaut : rounds.csv)",
    )
    p.add_argument(
        "--out",
        type=Path,
        default=Path("figures"),
        help="dossier de sortie (défaut : figures)",
    )
    p.add_argument(
        "--nodes",
        type=int,
        default=None,
        help="nombre de nodes N ; par défaut déduit de max(migrations) + 1",
    )
    p.add_argument(
        "--window",
        type=int,
        default=100,
        help="fenêtre de lissage : en rounds pour les séries par round, en migrations "
        "pour les séries limitées aux rounds déclenchés (défaut : 100)",
    )
    p.add_argument("--format", choices=["png", "pdf", "svg"], default="png")
    p.add_argument("--dpi", type=int, default=150)
    p.add_argument(
        "--show", action="store_true", help="affiche aussi les figures à l'écran"
    )
    args = p.parse_args()

    if platform.machine() in ("aarch64", "arm64"):
        os.environ.setdefault("OPENBLAS_CORETYPE", "ARMV8")

    plt.rcParams.update(
        {
            "axes.grid": True,
            "grid.alpha": 0.3,
            "axes.spines.top": False,
            "axes.spines.right": False,
            "axes.titlesize": 11,
            "axes.labelsize": 10,
            "legend.fontsize": 9,
            "legend.framealpha": 0.9,
        }
    )

    df, n_nodes = load_data(args.csv, args.nodes)
    args.out.mkdir(parents=True, exist_ok=True)

    text = summary_text(df, n_nodes, args.csv)
    print(text, "\n")
    (args.out / "summary.txt").write_text(text + "\n", encoding="utf-8")

    figures = [
        ("01_vue_ensemble", fig_overview),
        ("02_cout_par_migration", fig_cost_per_round),
        ("03_amplification_ecriture", fig_amplification),
        ("04_ampleur_migrations", fig_magnitude),
        ("05_benefice_vs_cout", fig_benefit),
    ]
    if "rebalance_ms" in df.columns:
        figures.append(("06_temps_rebalance", fig_time))

    print("Figures :")
    for name, fn in figures:
        save(fn(df, args.window), args.out, name, args.format, args.dpi, args.show)

    if args.show:
        plt.show()
