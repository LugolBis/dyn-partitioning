from __future__ import annotations

from pathlib import Path

import pandas as pd

from bi.constants import MIN_IDEAL_LOAD


def summary_text(df: pd.DataFrame, n_nodes: int, path: Path) -> str:
    t = df[df["triggered"]]
    steady = t[t["ideal_load"] >= MIN_IDEAL_LOAD]
    rows_total = int(df["rows"].sum())
    reloc = int(df["objects_relocated"].sum())
    hops = int(df["objects_moved"].sum())
    final_objs = int(df["total_objects"].iloc[-1])

    L = [
        f"Fichier                       : {path}",
        f"Rounds                        : {len(df):,} (round {df['round'].min()} à {df['round'].max()})",
        f"Nodes N (déduit/forcé)        : {n_nodes:,}  -> {n_nodes - 1:,} bornes",
        f"Lignes ingérées / stockées    : {rows_total:,} / {final_objs:,}",
        (
            f"Rounds avec migration         : {len(t):,} ({len(t) / len(df):.1%} des rounds, "
            f"{len(t) / max((df['rows'] > 0).sum(), 1):.1%} des rounds avec ingestion)"
        ),
        (
            f"Bornes modifiées par migration: médiane {t['migrations'].median():,.0f} "
            f"({t['cuts_frac'].median():.1%} des bornes)"
        ),
        f"Objets relocalisés (total)    : {reloc:,}  = {reloc / max(final_objs, 1):,.0f} x le jeu de données final",
        f"Coût total en hops            : {hops:,}  (moy. {hops / max(reloc, 1):.2f} hop / objet relocalisé)",
        f"Amplification d'écriture      : {reloc / max(rows_total, 1):,.0f} objets relocalisés par ligne ingérée",
    ]
    if len(steady):
        L += [
            (
                f"Part du dataset relocalisée   : médiane {steady['reloc_frac'].median():.1%} par migration "
                f"(charge idéale ≥ {MIN_IDEAL_LOAD})"
            ),
            (
                f"Déséquilibre avant -> après   : médiane {steady['imb_before'].median():.3f} -> "
                f"{steady['imb_after'].median():.3f} (charge max / idéale)"
            ),
            (
                f"Coût par objet de charge max  : médiane "
                f"{(steady['objects_relocated'] / steady['load_gain'].where(steady['load_gain'] > 0)).median():,.0f} "
                f"objets relocalisés pour 1 objet de charge max retiré"
            ),
        ]
    if "rebalance_ms" in df.columns:
        L.append(
            f"Temps de rééquilibrage total  : {df['rebalance_ms'].sum() / 3.6e6:,.1f} h "
            f"(ingestion : {df.get('ingest_ms', pd.Series([0])).sum() / 3.6e6:,.2f} h)"
        )

    warnings = []
    if not df["round"].is_unique:
        warnings.append("rounds dupliqués")
    if (t["migrations"] == 0).any():
        warnings.append("rounds déclenchés sans bornes modifiées")
    if (~df["triggered"] & (df["migrations"] > 0)).any():
        warnings.append("bornes modifiées dans des rounds non déclenchés")
    if "cuts_moved" in df.columns and (df["cuts_moved"] != df["migrations"]).any():
        warnings.append("cuts_moved != migrations")
    if "unresolved" in df.columns and (df["unresolved"] > 0).any():
        warnings.append(
            f"{int((df['unresolved'] > 0).sum())} rounds avec 'unresolved' > 0"
        )
    if (t["max_load_after"] > t["max_load_before"]).any():
        warnings.append("migration ayant augmenté la charge max")
    L.append(
        "Contrôles de cohérence        : " + ("; ".join(warnings) if warnings else "OK")
    )
    return "\n".join(L)
