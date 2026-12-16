from __future__ import annotations

import os
import platform
import sys

from bi.migrations import (
    aggregate_migrations,
    plot_migration_cost_per_round,
    plot_migrations_per_round,
    plot_node_distribution,
)

from cli.helpers import get_ordered_runs, parse_named_paths
from cli.parsing import parse_args

if platform.machine() in ("aarch64", "arm64"):
    os.environ.setdefault("OPENBLAS_CORETYPE", "ARMV8")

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

from cli.models import PlotCfg, SimulationCfg, StatsCfg, StrategyCfg


def _process_strategy(name: str, folder: Path, cfg: StrategyCfg) -> None:
    out_folder = cfg.out_folder / name

    rounds_path = folder / "rounds.csv"
    df, n_nodes = load_data(rounds_path, cfg.sim.num_nodes)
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
    for fig_name, fn in figures:
        save(
            fn(df, cfg.stats.window),
            out_folder,
            fig_name,
            cfg.plot.format,
            cfg.plot.dpi,
            cfg.plot.show,
        )

    distribution_path = folder / "node_distribution.csv"
    plot_node_distribution(distribution_path).savefig(
        out_folder / "distribution_nodes.png", dpi=cfg.plot.dpi, bbox_inches="tight"
    )
    print(f"  -> {distribution_path}")


def _run_all(strategies_path: dict[str, Path], cfg: StrategyCfg) -> None:
    for name, folder in strategies_path.items():
        _process_strategy(name, folder, cfg)


def _process_shared(strategies_path: dict[str, Path], cfg: StrategyCfg) -> None:
    # Migrations comparisons
    agg = {
        name: aggregate_migrations(folder_path / "migrations.csv", cfg.sim.chunksize)
        for name, folder_path in strategies_path.items()
    }

    common = {
        "window": cfg.stats.window,
        "log_y": cfg.stats.log,
        "n_rounds": cfg.sim.rounds,
    }
    for name, fn in (
        ("nb_migrations", plot_migrations_per_round),
        ("cout_migrations", plot_migration_cost_per_round),
    ):
        path = cfg.out_folder / f"{name}.png"
        fn(agg, **common).savefig(path, dpi=cfg.plot.dpi, bbox_inches="tight")  # ty: ignore[invalid-argument-type]
        print(f"  -> {path}")


def main() -> None:
    args = parse_args()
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
            sub_entries = get_ordered_runs(entry_path)
            if sub_entries:
                folders.append(entry_path / sub_entries[-1])

    strategies_path = parse_named_paths(folders)
    plot_cfg = PlotCfg(args.format, args.dpi, args.show)
    sim_cfg = SimulationCfg(args.nodes, args.rounds, args.chunksize)
    stats_cfg = StatsCfg(args.window, args.log_y)
    strategy_cfg = StrategyCfg(args.out, sim_cfg, stats_cfg, plot_cfg)

    if args.update is not None:
        run_dir: Path = args.update.resolve()
        if not run_dir.is_dir() or run_dir.parent.parent != root_folder.resolve():
            sys.exit(
                f"--update : {args.update} n'est pas un dossier "
                f"{root_folder}/<stratégie>/<run>"
            )

        # Le run demandé remplace le dernier run de sa stratégie
        updated_path = parse_named_paths([run_dir])
        strategies_path.update(updated_path)
    else:
        updated_path = strategies_path

    _run_all(updated_path, strategy_cfg)
    _process_shared(strategies_path, strategy_cfg)

    if args.show:
        plt.show()
