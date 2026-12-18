# BI

Résume et trace les résultats des expériences de `dyn-partitioning`.

```bash
cargo run --release -p bi -- --res-dir results/wrap_around --nodes 8192 --out figures
```

`--res-dir` contient un dossier par stratégie, et chaque stratégie ses runs (`run_*`). Seul le dernier
run de chaque stratégie est traité, par ordre alphabétique. `--help` décrit toutes les options.

Pour refaire les figures d'un run précis, sans retraiter les autres stratégies :

```bash
cargo run --release -p bi -- --res-dir results/wrap_around --nodes 8192 --out figures --update results/wrap_around/succo_z3/run_20261216_095854
```

Pour suivre la distribution des nodes round par round (time lapse), ajouter `--timelapse` : une image
par round, ou `--timelapse 10` pour une image tous les 10 rounds (le dernier round est toujours tracé).
Un run complet compte environ 15 000 rounds : `--timelapse` seul produit autant d'images par stratégie.
La vidéo se monte ensuite avec ffmpeg (la commande exacte est affichée) :

```bash
ffmpeg -framerate 30 -pattern_type glob -i 'figures/succo_z3/distribution_rounds/round_*.png' \
  -vf 'scale=trunc(iw/2)*2:trunc(ih/2)*2' -pix_fmt yuv420p figures/succo_z3/distribution_timelapse.mp4
```

Les échelles de chaque image s'adaptent à son round : la distance entre le cercle de la charge moyenne
et le bord extérieur montre l'équilibre à ce round.

## Entrées

| Fichier du run | Utilisé pour |
| --- | --- |
| `rounds.csv` | `summary.txt` et les figures 01 à 06 |
| `node_distribution.parquet` | `distribution_nodes.png` (dernier round) et les images de `--timelapse` |
| `migrations.parquet` | les graphiques partagés, `nb_migrations.png` et `cout_migrations.png` |

`node_distribution.parquet` contient la charge de chaque node à la fin de chaque round
(`round, pnode_idx, node_id, total_count, min_key, max_key`). Il est partitionné par round : le row
group `r` contient le round `r` et lui seul, si bien qu'un round se lit sans décoder les autres.
`migrations.parquet` a les colonnes de l'ancien CSV (`round, from, to, cost, key_lower, key_upper`).

Les runs antérieurs au Parquet restent lisibles : à défaut de `.parquet`, la BI lit
`node_distribution.csv` (état final seulement, pas de time lapse) et `migrations.csv`.

## Sorties

```text
<out>/
├── nb_migrations.png             une courbe par stratégie
├── cout_migrations.png
└── <stratégie>/
    ├── summary.txt
    ├── 01_vue_ensemble           .png, .pdf ou .svg selon --format
    ├── 02_cout_par_migration
    ├── 03_amplification_ecriture
    ├── 04_ampleur_migrations
    ├── 05_benefice_vs_cout
    ├── 06_temps_rebalance        si rounds.csv contient rebalance_ms
    ├── distribution_nodes.png
    └── distribution_rounds/      avec --timelapse : round_00000.png, round_00001.png…
```

Les `round_*.png` d'un appel précédent sont effacés avant chaque time lapse.

## Code

| Module | Rôle |
| --- | --- |
| `cli` | options, choix des runs, enchaînement |
| `rounds`, `migrations`, `distribution` | lecture des fichiers d'un run ; les migrations sont agrégées en parallèle (un row group par tâche, ou des blocs de `migrations.csv`) |
| `columnar` | lecture des Parquet : un row group à la fois, colonnes utiles seulement |
| `stats`, `format` | statistiques glissantes, mise en forme des nombres |
| `summary` | texte de `summary.txt` |
| `figures` | contenu de chaque figure |
| `plot` | moteur de tracé : axes, graduations, légendes, rendu SVG puis PNG ou PDF |

La police DejaVu Sans (`assets/`, licence jointe) est embarquée dans l'exécutable : le rendu ne dépend
pas de la machine.
