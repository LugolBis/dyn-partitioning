from __future__ import annotations

import argparse
import os
import platform

from bi.migrations import (
    aggregate_migrations,
    plot_migration_cost_per_round,
    plot_migrations_per_round,
    plot_node_distribution,
)

if platform.machine() in ("aarch64", "arm64"):
    os.environ.setdefault("OPENBLAS_CORETYPE", "ARMV8")

from argparse import Namespace
from collections.abc import Sequence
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

DEFAULT_CHUNKSIZE = 10_000


def _parse_named_paths(paths: Sequence[Path]) -> dict[str, Path]:
    out: dict[str, Path] = {}

    for path in paths:
        strategy = str(path.parent.stem)

        out[strategy] = path

    return out


def _parse_args() -> Namespace:
    p = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )

    # Inputs :
    p.add_argument(
        "--res-dir",
        dest="root_folder",
        type=Path,
        metavar="folder",
        required=True,
        help="Un dossier contenant les dossiers d'expérience.",
    )

    # Outputs :
    p.add_argument(
        "--out",
        type=Path,
        default=Path("figures"),
        help="dossier de sortie (défaut : figures)",
    )
    p.add_argument("--format", choices=["png", "pdf", "svg"], default="png")
    p.add_argument("--dpi", type=int, default=150)
    p.add_argument(
        "--show", action="store_true", help="affiche aussi les figures à l'écran"
    )

    # Model / Simulation :
    p.add_argument(
        "--nodes",
        type=int,
        default=None,
        help="nombre de nodes N ; par défaut déduit de max(migrations) + 1",
    )
    p.add_argument(
        "--n-rounds",
        type=int,
        default=None,
        help="nombre total de rounds simulés",
    )
    p.add_argument("--chunksize", type=int, default=DEFAULT_CHUNKSIZE)

    # Process
    p.add_argument(
        "--window",
        type=int,
        default=100,
        help="moyenne glissante, en rounds (défaut : 1 = aucune)",
    )
    p.add_argument("--log-y", action="store_true")

    args = p.parse_args()

    return args


def main() -> None:
    args = _parse_args()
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

    root_folder: Path = args.root_folder
    folders = []
    for entry in os.listdir(root_folder):
        entry_path = root_folder / entry

        if entry_path.is_dir():
            sub_entries = []
            for sub_entry in os.listdir(entry_path):
                if sub_entry.startswith("run_") and (entry_path / sub_entry).is_dir():
                    sub_entries.append(sub_entry)
            sub_entries.sort()

            folders.append(entry_path / sub_entries[-1])

    strategies_path = _parse_named_paths(folders)

    for strategy, folder in strategies_path.items():
        out_folder = args.out / strategy

        rounds_path = folder / "rounds.csv"
        df, n_nodes = load_data(rounds_path, args.nodes)
        out_folder.mkdir(parents=True, exist_ok=True)

        text = summary_text(df, n_nodes, rounds_path)
        print(text, "\n")
        (out_folder / "summary.txt").write_text(text + "\n", encoding="utf-8")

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
            save(
                fn(df, args.window), out_folder, name, args.format, args.dpi, args.show
            )

        distribution_path = folder / "node_distribution.csv"
        plot_node_distribution(distribution_path).savefig(
            out_folder / "distribution_nodes.png", dpi=args.dpi, bbox_inches="tight"
        )
        print(f"  -> {distribution_path}")

    # Migrations comparisons
    agg = {
        name: aggregate_migrations(folder_path / "migrations.csv", args.chunksize)
        for name, folder_path in strategies_path.items()
    }

    common = {"window": args.window, "log_y": args.log_y, "n_rounds": args.n_rounds}
    for name, fn in (
        ("nb_migrations", plot_migrations_per_round),
        ("cout_migrations", plot_migration_cost_per_round),
    ):
        path = args.out / f"{name}.png"
        fn(agg, **common).savefig(path, dpi=args.dpi, bbox_inches="tight")
        print(f"  -> {path}")

    if args.show:
        plt.show()
