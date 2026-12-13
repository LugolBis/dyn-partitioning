from __future__ import annotations

import matplotlib.pyplot as plt
import numpy as np
from matplotlib.ticker import FuncFormatter, NullFormatter, PercentFormatter

from bi.constants import COL, MIN_IDEAL_LOAD
from bi.helpers import human_axis, merged_legend, pos, scatter_median
from bi.load import rolling_ratio


def fig_overview(df, w):
    """Ingestion, fréquence de déclenchement et charge maximale dans le temps."""
    fig, axes = plt.subplots(
        3, 1, figsize=(12, 10), sharex=True, constrained_layout=True
    )
    x = df["round"]

    ax = axes[0]
    ax.fill_between(x, df["rows"], step="mid", color=COL["rows"], alpha=0.15, lw=0)
    ax.plot(
        x,
        df["rows"].rolling(w, center=True, min_periods=1).mean(),
        color=COL["rows"],
        label=f"lignes ingérées / round (moy. glissante {w})",
    )
    ax.set_ylabel("lignes / round")
    human_axis(ax)
    ax2 = ax.twinx()
    ax2.plot(
        x,
        df["total_objects"],
        color=COL["total"],
        ls="--",
        label="objets stockés (total)",
    )
    ax2.set_ylabel("objets stockés")
    human_axis(ax2)
    ax2.grid(False)
    merged_legend(ax, ax2, loc="upper left")
    ax.set_title("Charge d'ingestion")

    ax = axes[1]
    rate = df["triggered"].astype(float).rolling(w, center=True, min_periods=1).mean()
    ax.plot(x, rate, color=COL["trig"])
    ax.set_ylim(0, 1.02)
    ax.yaxis.set_major_formatter(PercentFormatter(1))
    ax.set_ylabel("rounds avec migration")
    ax.set_title(f"Fréquence de déclenchement (fenêtre glissante de {w} rounds)")

    ax = axes[2]
    ax.plot(
        x,
        df["max_load_before"],
        color=COL["before"],
        lw=0.8,
        alpha=0.8,
        label="charge max avant migration",
    )
    ax.plot(
        x,
        df["max_load_after"],
        color=COL["after"],
        lw=1.0,
        label="charge max après migration (fin de round)",
    )
    ax.plot(
        x,
        df["ideal_load"],
        color=COL["ideal"],
        ls="--",
        lw=1.2,
        label="charge idéale = ⌈total_objects / N⌉",
    )
    ax.set_ylabel("objets sur le node le plus chargé")
    ax.set_xlabel("round")
    human_axis(ax)
    ax.legend(loc="upper left")
    ax.set_title("Charge maximale d'un node")

    fig.suptitle(
        "Vue d'ensemble : ingestion, déclenchements et équilibrage", fontsize=14
    )
    return fig


def fig_cost_per_round(df, w):
    """Coût (objets relocalisés / hops) par migration, puis cumulé."""
    t = df[df["triggered"]]
    fig, axes = plt.subplots(
        2, 1, figsize=(12, 9), sharex=True, constrained_layout=True
    )

    ax = axes[0]
    scatter_median(
        ax,
        t["round"],
        t["objects_relocated"],
        COL["reloc"],
        "objets relocalisés (changent de node)",
        w,
        log=True,
    )
    scatter_median(
        ax,
        t["round"],
        t["objects_moved"],
        COL["hops"],
        "coût en hops (objects_moved)",
        w,
        log=True,
    )
    ax.set_yscale("log")
    human_axis(ax)
    ax.set_ylabel("par migration (échelle log)")
    ax.legend(loc="upper left")
    ax.set_title(
        f"Coût de chaque migration (points) et médiane glissante sur {w} migrations"
    )

    ax = axes[1]
    x = df["round"]
    ax.plot(
        x,
        pos(df["rows"].cumsum()),
        color=COL["total"],
        ls="--",
        label="lignes ingérées (cumul)",
    )
    ax.plot(
        x,
        pos(df["objects_relocated"].cumsum()),
        color=COL["reloc"],
        label="objets relocalisés (cumul)",
    )
    ax.plot(
        x, pos(df["objects_moved"].cumsum()), color=COL["hops"], label="hops (cumul)"
    )
    ax.set_yscale("log")
    human_axis(ax)
    ax.set_ylabel("cumul (échelle log)")
    ax.set_xlabel("round")
    ax.legend(loc="upper left")
    ax.set_title("Coût cumulé de la stratégie comparé au volume ingéré")

    fig.suptitle("Coût des migrations dans le temps", fontsize=14)
    return fig


def fig_amplification(df, w):
    """Amplification d'écriture : combien de fois chaque ligne ingérée est déplacée."""
    fig, ax = plt.subplots(figsize=(12, 5.5), constrained_layout=True)
    x = df["round"]

    for col, color, name in (
        ("objects_relocated", COL["reloc"], "objets relocalisés"),
        ("objects_moved", COL["hops"], "hops"),
    ):
        inst = rolling_ratio(df[col], df["rows"], w)
        cum = df[col].cumsum() / df["rows"].cumsum().where(df["rows"].cumsum() > 0)
        ax.plot(
            x,
            pos(inst),
            color=color,
            lw=1.4,
            label=f"{name} / ligne ingérée (fenêtre {w} rounds)",
        )
        ax.plot(
            x,
            pos(cum),
            color=color,
            lw=1.8,
            ls="--",
            label=f"{name} / ligne ingérée (cumulé)",
        )

    ax.axhline(
        1, color=COL["ideal"], lw=0.9, ls=":", label="1 déplacement par ligne ingérée"
    )
    ax.set_yscale("log")
    human_axis(ax)
    ax.set_xlabel("round")
    ax.set_ylabel("facteur d'amplification (échelle log)")
    ax.legend(loc="lower right", bbox_to_anchor=(1.0, 0.08))
    ax.set_title("Amplification d'écriture induite par les migrations")
    return fig


def fig_magnitude(df, w):
    """Ampleur d'une migration : part du jeu de données, part des bornes, hops, taille du lot."""
    t = df[df["triggered"]]
    fig, axes = plt.subplots(2, 2, figsize=(14, 9), constrained_layout=True)

    ax = axes[0, 0]
    scatter_median(
        ax, t["round"], t["reloc_frac"], COL["reloc"], "médiane glissante", w
    )
    ax.yaxis.set_major_formatter(PercentFormatter(1))
    ax.set_ylim(0, 1.05)
    ax.set_xlabel("round")
    ax.set_ylabel("objets relocalisés / total_objects")
    ax.set_title("Part du jeu de données relocalisée par migration")
    ax.legend(loc="upper right")

    ax = axes[0, 1]
    vals = t["cuts_frac"] * 100
    lo = 90.0
    ax.hist(
        vals[vals >= lo], bins=np.linspace(lo, 100, 41), color=COL["trig"], alpha=0.85
    )
    ax.axvline(
        vals.median(), color="k", ls="--", lw=1, label=f"médiane {vals.median():.1f} %"
    )
    below = int((vals < lo).sum())
    if below:
        ax.text(
            0.02,
            0.95,
            f"{below} migrations < {lo:.0f} % (hors graphique)",
            transform=ax.transAxes,
            va="top",
            fontsize=8,
        )
    ax.legend(loc="upper left", bbox_to_anchor=(0.0, 0.9))
    ax.set_xlabel("% des bornes modifiées  (migrations / (N−1))")
    ax.set_ylabel("nombre de migrations")
    ax.set_title("Part des bornes déplacées à chaque migration")

    ax = axes[1, 0]
    scatter_median(
        ax, t["round"], t["hops_per_obj"], COL["hops"], "médiane glissante", w, log=True
    )
    ax.set_yscale("log")
    human_axis(ax)
    ax.set_xlabel("round")
    ax.set_ylabel("hops par objet relocalisé (log)")
    ax.set_title("Distance moyenne parcourue par objet relocalisé")
    ax.legend(loc="upper right")

    ax = axes[1, 1]
    m = (t["rows"] > 0) & (t["objects_relocated"] > 0)
    sc = ax.scatter(
        t.loc[m, "rows"],
        t.loc[m, "objects_relocated"],
        c=t.loc[m, "round"],
        cmap="viridis",
        s=7,
        alpha=0.5,
        linewidths=0,
        rasterized=True,
    )
    lim = [t.loc[m, "rows"].min(), t.loc[m, "rows"].max()]
    ax.plot(
        lim,
        lim,
        color=COL["ideal"],
        ls="--",
        lw=1,
        label="y = x (1 déplacement par ligne)",
    )
    ax.set_xscale("log")
    ax.set_yscale("log")
    human_axis(ax, "x")
    human_axis(ax, "y")
    ax.set_xlabel("lignes ingérées pendant le round (log)")
    ax.set_ylabel("objets relocalisés (log)")
    ax.set_title("Coût d'une migration vs volume ingéré")
    ax.legend(loc="upper left")
    plt.colorbar(sc, ax=ax, label="round")

    fig.suptitle("Ampleur des migrations (rounds déclenchés uniquement)", fontsize=14)
    return fig


def fig_benefit(df, w):
    """Bénéfice (équilibrage) rapporté au coût (objets relocalisés)."""
    t = df[df["triggered"]]
    ts = t[t["ideal_load"] >= MIN_IDEAL_LOAD]
    fig, axes = plt.subplots(1, 3, figsize=(19, 5.8), constrained_layout=True)

    ax = axes[0]
    sc = ax.scatter(
        ts["imb_before"],
        ts["reloc_frac"],
        c=ts["round"],
        cmap="viridis",
        s=8,
        alpha=0.55,
        linewidths=0,
        rasterized=True,
    )
    ax.set_xscale("log")
    ax.set_yscale("log")
    ax.xaxis.set_major_formatter(FuncFormatter(lambda v, _: f"{v:g}"))
    ax.xaxis.set_minor_formatter(
        FuncFormatter(lambda v, _: f"{v:g}" if v in (1.2, 1.5, 2, 3, 5) else "")
    )
    ax.yaxis.set_major_formatter(PercentFormatter(1, decimals=None))
    ax.yaxis.set_minor_formatter(NullFormatter())
    ax.set_xlabel("déséquilibre avant migration = charge max / charge idéale (log)")
    ax.set_ylabel("part du jeu de données relocalisée (log)")
    ax.set_title(f"Coût vs gravité du déséquilibre (charge idéale ≥ {MIN_IDEAL_LOAD})")
    plt.colorbar(sc, ax=ax, label="round")

    ax = axes[1]
    cost = t["objects_relocated"] / t["load_gain"].where(t["load_gain"] > 0)
    scatter_median(ax, t["round"], cost, COL["reloc"], "médiane glissante", w, log=True)
    ax.set_yscale("log")
    human_axis(ax)
    ax.set_xlabel("round")
    ax.set_ylabel("objets relocalisés par objet de charge max retiré (log)")
    ax.set_title("Coût par unité de réduction de la charge maximale")
    ax.legend(loc="upper left")

    ax = axes[2]
    v = df[(df["ideal_load"] >= MIN_IDEAL_LOAD) & (df["rows"] > 0)]
    hi = 1.5  # zone utile ; les valeurs au-delà sont comptées mais pas tracées
    bins = np.linspace(1.0, hi, 76)
    groups = (
        (
            v.loc[~v["triggered"], "imb_before"],
            "#999999",
            "sans migration (avant = après)",
        ),
        (v.loc[v["triggered"], "imb_before"], COL["before"], "avec migration : avant"),
        (v.loc[v["triggered"], "imb_after"], COL["after"], "avec migration : après"),
    )
    for vals, color, label in groups:
        ax.hist(vals, bins=bins, color=color, alpha=0.6, label=label, log=True)
    over = int((v.loc[v["triggered"], "imb_before"] > hi).sum())
    n_trig = int(v["triggered"].sum())
    if over:
        ax.text(
            0.98,
            0.62,
            f"{over} migrations sur {n_trig} ({over / n_trig:.0%}) partaient\n"
            f"d'un déséquilibre > {hi} (non tracées)",
            transform=ax.transAxes,
            ha="right",
            fontsize=8,
            color=COL["before"],
        )
    ax.set_xlim(1.0, hi)
    ax.set_xlabel("charge max / charge idéale")
    ax.set_ylabel("nombre de rounds (log)")
    ax.set_title("Déséquilibre avant / après migration")
    ax.legend(loc="upper right")

    fig.suptitle("Bénéfice d'équilibrage rapporté au coût de migration", fontsize=14)
    return fig


def fig_time(df, w):
    """Coût en temps de calcul/exécution de la migration."""
    fig, axes = plt.subplots(1, 2, figsize=(15, 5.8), constrained_layout=True)
    x = df["round"]

    ax = axes[0]
    ax.plot(
        x,
        pos(df["rebalance_ms"].rolling(w, center=True, min_periods=1).mean()),
        color=COL["reb"],
        label="rebalance_ms",
    )
    if "ingest_ms" in df.columns:
        ax.plot(
            x,
            pos(df["ingest_ms"].rolling(w, center=True, min_periods=1).mean()),
            color=COL["ing"],
            label="ingest_ms",
        )
    ax.set_yscale("log")
    human_axis(ax)
    ax.set_xlabel("round")
    ax.set_ylabel(f"ms par round (moyenne glissante {w}, log)")
    ax.set_title("Temps de rééquilibrage vs temps d'ingestion")
    ax.legend(loc="upper left")

    ax = axes[1]
    t = df[df["triggered"] & (df["rebalance_ms"] > 0) & (df["objects_relocated"] > 0)]
    sc = ax.scatter(
        t["objects_relocated"],
        t["rebalance_ms"],
        c=t["round"],
        cmap="viridis",
        s=8,
        alpha=0.5,
        linewidths=0,
        rasterized=True,
    )
    rho_rel = t["objects_relocated"].corr(t["rebalance_ms"], method="spearman")
    rho_tot = t["total_objects"].corr(t["rebalance_ms"], method="spearman")
    ax.text(
        0.03,
        0.96,
        f"Spearman avec rebalance_ms :\n  objets relocalisés : {rho_rel:.2f}\n  total_objects (taille du DHT) : {rho_tot:.2f}",
        transform=ax.transAxes,
        va="top",
        fontsize=9,
        bbox={"boxstyle": "round", "fc": "white", "ec": "#cccccc"},
    )
    ax.set_xscale("log")
    ax.set_yscale("log")
    human_axis(ax, "x")
    human_axis(ax, "y")
    ax.set_xlabel("objets relocalisés (log)")
    ax.set_ylabel("rebalance_ms (log)")
    ax.set_title("Durée d'une migration vs objets relocalisés")
    plt.colorbar(sc, ax=ax, label="round")

    fig.suptitle("Coût en temps des migrations", fontsize=14)
    return fig
