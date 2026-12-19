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

## Histogramme des nodes et time lapse

`histogramme_nodes.png` montre la charge des nodes à la fin du dernier round : une barre par node, dans
l'ordre des `pnode_idx`, de hauteur `total_count` et de largeur le nombre de clés de son arc stocké,
`max_key − min_key + 1`. Les barres sont jointives, si bien que l'abscisse cumule les clés : un node
qui couvre une large zone du ring prend de la place, un node sur une zone dense n'est qu'un trait. Les
graduations nomment des `pnode_idx` au début de leur barre.

Le ring revient de `key_max` à 0. L'arc d'un node peut donc traverser la clé 0, et ses clés
stockées aussi : `max_key − min_key` se compte alors dans le sens du ring, `[min_key, key_max] ∪ [0, max_key]`.

Avec `--timelapse`, la BI monte en plus avec ffmpeg la vidéo de ces histogrammes, un par round
(`--timelapse 10` : un tous les 10 rounds, le dernier toujours compris), à `--fps` images par seconde
(30 par défaut, soit environ 8 min 30 pour 15 000 rounds). ffmpeg doit être installé. Les images sont
envoyées à ffmpeg au fil du rendu, sans être écrites sur le disque : il ne reste que la vidéo
(environ 16 Mo pour un run complet) et l'histogramme du dernier round. L'échelle des ordonnées
s'adapte à chaque round.

```bash
cargo run --release -p bi -- --res-dir results --nodes 8192 --out figures --timelapse
```

## Entrées

| Fichier du run | Utilisé pour |
| --- | --- |
| `rounds.csv` | `summary.txt` et les figures 01 à 06 |
| `node_distribution.parquet` | `distribution_nodes.png` et `histogramme_nodes.png` (dernier round), la vidéo de `--timelapse` |
| `migrations.parquet` | les graphiques partagés, `nb_migrations.png` et `cout_migrations.png` |

`node_distribution.parquet` contient la charge de chaque node à la fin de chaque round
(`round, pnode_idx, node_id, total_count, min_key, max_key`). Il est partitionné par round : le row
group `r` contient le round `r` et lui seul, si bien qu'un round se lit sans décoder les autres.
Le simulateur y écrit `min_key` / `max_key` dans le sens du ring (`min_key > max_key` quand ils
encadrent la clé 0), avec les métadonnées `key_max` et `key_order = ring`. `migrations.parquet` a les
colonnes de l'ancien CSV (`round, from, to, cost, key_lower, key_upper`).

Les fichiers plus anciens restent lisibles :

- **Parquet sans métadonnées** : `min_key` / `max_key` y sont les extrêmes numériques. Pour le node
  dont l'arc traverse la clé 0, `max_key − min_key` couvrirait presque tout le ring : la largeur de sa
  barre est l'arc qu'il possède, de la borne haute du node précédent à la sienne. Cet arc contient ses
  clés stockées, de peu plus large. `key_max` est lu dans le `params.txt` du run.
- **Sans `.parquet`** : la BI lit `node_distribution.csv` (état final seulement, pas de time lapse) et
  `migrations.csv`.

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
    ├── histogramme_nodes.png
    └── histogramme_timelapse.mp4 avec --timelapse
```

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
| `video` | encodage par ffmpeg des images envoyées par un tube |

La police DejaVu Sans (`assets/`, licence jointe) est embarquée dans l'exécutable : le rendu ne dépend
pas de la machine.
