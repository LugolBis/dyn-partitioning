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

## Entrées

| Fichier du run | Utilisé pour |
| --- | --- |
| `rounds.csv` | `summary.txt` et les figures 01 à 06 |
| `node_distribution.csv` | `distribution_nodes.png` |
| `migrations.csv` | les graphiques partagés, `nb_migrations.png` et `cout_migrations.png` |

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
    └── distribution_nodes.png
```

## Code

| Module | Rôle |
| --- | --- |
| `cli` | options, choix des runs, enchaînement |
| `rounds`, `migrations` | lecture des CSV ; `migrations.csv` est lu par blocs analysés en parallèle |
| `stats`, `format` | statistiques glissantes, mise en forme des nombres |
| `summary` | texte de `summary.txt` |
| `figures` | contenu de chaque figure |
| `plot` | moteur de tracé : axes, graduations, légendes, rendu SVG puis PNG ou PDF |

La police DejaVu Sans (`assets/`, licence jointe) est embarquée dans l'exécutable : le rendu ne dépend
pas de la machine.
