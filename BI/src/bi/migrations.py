from __future__ import annotations

from collections.abc import Mapping, Sequence
from pathlib import Path

import matplotlib.pyplot as plt
import numpy as np
import pandas as pd
from matplotlib.cm import ScalarMappable
from matplotlib.colors import Normalize
from matplotlib.figure import Figure
from matplotlib.ticker import FuncFormatter

from bi.helpers import human

PathLike = str | Path
Strategies = Mapping[str, PathLike | pd.DataFrame] | Sequence[PathLike]

MIGRATION_COLUMNS = ["round", "cost"]
DEFAULT_CHUNKSIZE = 5_000_000


# Lecture et agrégation des fichiers de migrations


def aggregate_migrations(
    path: PathLike, chunksize: int = DEFAULT_CHUNKSIZE
) -> pd.DataFrame:
    """Agrège un CSV de migrations par round, en le lisant par blocs.

    Retourne un DataFrame indexé par ``round`` (uniquement les rounds présents dans le
    fichier) avec deux colonnes : ``migrations`` (nombre de lignes) et ``cost`` (somme
    de la colonne ``cost``).
    """
    path = Path(path)
    header = pd.read_csv(path, nrows=0).columns
    missing = [c for c in MIGRATION_COLUMNS if c not in header]
    if missing:
        raise ValueError(
            f"{path} : colonnes manquantes {missing} (trouvées : {list(header)})"
        )

    acc: pd.DataFrame | None = None
    reader = pd.read_csv(
        path,
        usecols=MIGRATION_COLUMNS,
        dtype={"round": np.int32, "cost": np.int64},
        chunksize=chunksize,
    )
    with reader:
        for chunk in reader:
            part = chunk.groupby("round")["cost"].agg(migrations="size", cost="sum")
            # un round peut s'étendre sur plusieurs blocs : on additionne les résultats partiels
            acc = part if acc is None else acc.add(part, fill_value=0)

    if acc is None:
        return pd.DataFrame(
            {"migrations": [], "cost": []},
            index=pd.Index([], name="round"),
            dtype="int64",
        )
    return acc.astype("int64").sort_index().rename_axis("round")


def _normalize_strategies(
    strategies: Strategies, chunksize: int
) -> dict[str, pd.DataFrame]:
    """Renvoie {nom: agrégat par round}, en lisant les fichiers qui ne sont pas déjà agrégés."""
    if isinstance(strategies, Mapping):
        items = list(strategies.items())
    else:
        paths = [Path(p) for p in strategies]
        labels = [p.stem for p in paths]
        if len(set(labels)) != len(
            labels
        ):  # mêmes noms de fichier dans des dossiers différents
            labels = [f"{p.parent.name}/{p.stem}" for p in paths]
        items = list(zip(labels, paths))

    if not items:
        raise ValueError("Aucune stratégie fournie.")

    frames: dict[str, pd.DataFrame] = {}
    for label, src in items:
        if isinstance(src, pd.DataFrame):
            frames[label] = src
        else:
            print(f"Lecture de {src} ({label})...")
            frames[label] = aggregate_migrations(src, chunksize)
    return frames


# Utilitaires de tracé


def _plot_per_round(
    strategies: Strategies,
    column: str,
    ylabel: str,
    title: str,
    window: int,
    log_y: bool,
    n_rounds: int | None,
    chunksize: int,
) -> Figure:
    frames = _normalize_strategies(strategies, chunksize)

    last_rounds = [int(df.index.max()) for df in frames.values() if len(df)]
    if not last_rounds and n_rounds is None:
        raise ValueError("Les fichiers ne contiennent aucune migration.")
    last = (n_rounds - 1) if n_rounds is not None else max(last_rounds)
    rounds = pd.RangeIndex(
        0, last + 1, name="round"
    )  # axe commun, rounds sans migration = 0

    fig, ax = plt.subplots(figsize=(12, 5.5), constrained_layout=True)
    for i, (label, df) in enumerate(frames.items()):
        color = f"C{i % 10}"
        s = df[column].reindex(rounds, fill_value=0).astype(float)
        if log_y:
            s = s.where(s > 0)  # 0 impossible en échelle log : trou dans la courbe
        if window > 1:
            ax.plot(rounds, s, color=color, alpha=0.2, lw=0.6)
            smooth = s.rolling(window, center=True, min_periods=1).mean()
            ax.plot(rounds, smooth, color=color, lw=1.8, label=label)
        else:
            ax.plot(rounds, s, color=color, lw=1.2, label=label)

    if log_y:
        ax.set_yscale("log")
    ax.yaxis.set_major_formatter(FuncFormatter(human))
    ax.set_xlim(0, max(last, 1))
    ax.set_xlabel("round")
    ax.set_ylabel(ylabel + (" (échelle log)" if log_y else ""))
    ax.set_title(
        title + (f" — moyenne glissante sur {window} rounds" if window > 1 else "")
    )
    ax.grid(alpha=0.3)
    ax.spines[["top", "right"]].set_visible(False)
    ax.legend(title="Stratégie", loc="upper left")
    return fig


# Nombre de migrations par round


def plot_migrations_per_round(
    strategies: Strategies,
    *,
    window: int = 1,
    log_y: bool = False,
    n_rounds: int | None = None,
    chunksize: int = DEFAULT_CHUNKSIZE,
    title: str = "Nombre de migrations par round",
) -> Figure:
    """Une courbe par stratégie : nombre de migrations (lignes du CSV) à chaque round.

    strategies : {"nom": chemin_csv_ou_agrégat, ...} ou liste de chemins.
    window     : si > 1, ajoute une moyenne glissante (la courbe brute reste en fond).
    log_y      : échelle logarithmique en ordonnée (les rounds à 0 deviennent des trous).
    n_rounds   : nombre total de rounds simulés, pour prolonger l'axe des x au-delà de la
                 dernière migration. Par défaut : dernier round présent dans les fichiers.
    """
    return _plot_per_round(
        strategies,
        "migrations",
        "Migrations par round",
        title,
        window,
        log_y,
        n_rounds,
        chunksize,
    )


# Coût des migrations par round


def plot_migration_cost_per_round(
    strategies: Strategies,
    *,
    window: int = 1,
    log_y: bool = False,
    n_rounds: int | None = None,
    chunksize: int = DEFAULT_CHUNKSIZE,
    title: str = "Coût des migrations par round",
) -> Figure:
    """Une courbe par stratégie : somme de la colonne ``cost`` à chaque round.

    Mêmes paramètres que ``plot_migrations_per_round``.
    """
    return _plot_per_round(
        strategies,
        "cost",
        "Nombre d'objets migrés par round",
        title,
        window,
        log_y,
        n_rounds,
        chunksize,
    )


# Diagramme circulaire creux de la charge par node


def plot_node_distribution(
    source: PathLike | pd.DataFrame,
    *,
    hole: float = 0.35,
    cmap: str = "viridis",
    n_labels: int = 12,
    title: str = "Objets stockés par node physique",
) -> Figure:
    """Diagramme circulaire creux : un secteur par ``pnode_idx``, de même angle.

    Le bord extérieur de chaque secteur s'éloigne du centre proportionnellement à
    ``total_count`` : plus un node stocke d'objets, plus son secteur est épais. La couleur
    suit la même valeur. Un cercle pointillé marque la charge moyenne.

    source   : chemin du CSV (colonnes pnode_idx, total_count) ou DataFrame équivalent.
    hole     : taille du trou central, en fraction du rayon total (0 <= hole < 1).
    n_labels : nombre d'indices pnode_idx affichés autour du cercle.
    """
    if not 0 <= hole < 1:
        raise ValueError("hole doit être dans [0, 1[")
    df = (
        source
        if isinstance(source, pd.DataFrame)
        else pd.read_csv(source, usecols=["pnode_idx", "total_count"])
    )
    df = df.sort_values("pnode_idx").reset_index(drop=True)
    n = len(df)
    if n == 0:
        raise ValueError("Aucun node dans la distribution.")

    idx = df["pnode_idx"].to_numpy()
    counts = df["total_count"].to_numpy(dtype=float)
    mean, vmax = counts.mean(), counts.max()

    width = 2 * np.pi / n
    theta = (
        np.arange(n) + 0.5
    ) * width  # centre de chaque secteur ; le premier démarre en haut
    norm = Normalize(vmin=counts.min(), vmax=vmax)
    colors = plt.get_cmap(cmap)(norm(counts))

    fig = plt.figure(figsize=(8.5, 8), constrained_layout=True)
    ax = fig.add_subplot(projection="polar")
    ax.set_theta_zero_location("N")
    ax.set_theta_direction(-1)  # sens horaire

    ax.bar(
        theta, counts, width=width, bottom=0, color=colors, linewidth=0, rasterized=True
    )
    ax.plot(
        np.linspace(0, 2 * np.pi, 361),
        np.full(361, mean),
        color="k",
        ls="--",
        lw=1,
        label=f"charge moyenne ({mean:,.0f})".replace(",", " "),
    )

    # Trou central : on décale l'origine radiale pour que r = 0 ne soit pas au centre.
    rmax = vmax * 1.05
    ax.set_rlim(0, rmax)
    ax.set_rorigin(-hole * rmax / (1 - hole))

    step = max(
        1, -(-n // max(n_labels, 1))
    )  # arrondi par excès : jamais plus de n_labels étiquettes
    ax.set_xticks(theta[::step])
    ax.set_xticklabels([str(i) for i in idx[::step]])
    ax.set_rlabel_position(
        180 / max(n_labels, 1)
    )  # entre deux étiquettes d'angle, pour ne pas les recouvrir
    ax.yaxis.set_major_formatter(FuncFormatter(human))
    ax.tick_params(axis="y", labelsize=8, labelcolor="#555555")
    ax.grid(axis="x", visible=False)
    ax.grid(axis="y", alpha=0.3)
    ax.spines["polar"].set_visible(False)
    ax.spines["inner"].set_edgecolor("#999999")  # cercle de base (bord du trou)
    ax.spines["inner"].set_linewidth(0.8)

    total = int(counts.sum())
    ax.text(
        0.5,
        0.5,
        f"{n} nodes\n{total:,} objets\nmax / moyenne = {vmax / mean:.2f}".replace(
            ",", " "
        ),
        transform=ax.transAxes,
        ha="center",
        va="center",
        fontsize=11,
    )
    ax.set_title(f"{title}\n(angle = pnode_idx, épaisseur = total_count)", pad=18)
    ax.legend(loc="lower left", bbox_to_anchor=(-0.12, -0.08), frameon=False)

    sm = ScalarMappable(norm=norm, cmap=cmap)
    fig.colorbar(sm, ax=ax, shrink=0.7, pad=0.08, label="objets stockés (total_count)")
    return fig
