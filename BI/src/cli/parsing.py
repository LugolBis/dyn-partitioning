from __future__ import annotations

import argparse
import os
import platform

if platform.machine() in ("aarch64", "arm64"):
    os.environ.setdefault("OPENBLAS_CORETYPE", "ARMV8")

from argparse import Namespace
from pathlib import Path

DEFAULT_CHUNKSIZE = 10_000


def parse_args() -> Namespace:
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

    p.add_argument(
        "--update",
        dest="update",
        default=None,
        type=Path,
        metavar="run",
        help="Un run <res-dir>/<stratégie>/run_* dont les figures sont à mettre à jour (les graphiques partagés l'utilisent à la place du dernier run de sa stratégie).",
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
        required=True,
        help="nombre de nodes N",
    )
    p.add_argument(
        "--rounds",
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
