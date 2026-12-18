//! Lecture des fichiers d'un run et résumé.

use std::{fs, fs::File, path::PathBuf, sync::Arc};

use arrow::{
    array::{ArrayRef, RecordBatch, UInt32Array, UInt64Array},
    datatypes::{DataType, Field, Schema},
};
use bi::{
    distribution::{Distribution, NodeLoad, RoundLoads, load_final},
    migrations::{Aggregate, RoundMigrations, aggregate_csv, aggregate_parquet, aggregate_run},
    rounds::load,
    summary::summary_text,
};
use parquet::{arrow::ArrowWriter, file::properties::WriterProperties};

fn write(name: &str, content: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&path, content).unwrap();
    path
}

/// Dossier vide propre au test `name`.
fn run_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Écrit `path` en Parquet : colonnes `u32` puis `u64`, un row group par élément de `groups`
/// (chaque élément donnant ses colonnes dans l'ordre de `columns`).
fn write_parquet(path: &PathBuf, columns: &[(&str, DataType)], groups: &[Vec<Vec<u64>>]) {
    let schema = Arc::new(Schema::new(
        columns
            .iter()
            .map(|(name, data_type)| Field::new(*name, data_type.clone(), false))
            .collect::<Vec<_>>(),
    ));
    let properties = WriterProperties::builder()
        .set_max_row_group_row_count(None)
        .build();
    let mut writer = ArrowWriter::try_new(
        File::create(path).unwrap(),
        schema.clone(),
        Some(properties),
    )
    .unwrap();
    for group in groups {
        let arrays: Vec<ArrayRef> = columns
            .iter()
            .zip(group)
            .map(|((_, data_type), values)| -> ArrayRef {
                match data_type {
                    DataType::UInt32 => Arc::new(UInt32Array::from_iter_values(
                        values.iter().map(|&v| v as u32),
                    )),
                    _ => Arc::new(UInt64Array::from(values.clone())),
                }
            })
            .collect();
        writer
            .write(&RecordBatch::try_new(schema.clone(), arrays).unwrap())
            .unwrap();
        writer.flush().unwrap();
    }
    writer.close().unwrap();
}

/// Les migrations du test CSV, en deux row groups dont le premier coupe le round 2.
fn write_migrations(path: &PathBuf) {
    let columns = [
        ("round", DataType::UInt32),
        ("from", DataType::UInt32),
        ("to", DataType::UInt32),
        ("cost", DataType::UInt64),
    ];
    write_parquet(
        path,
        &columns,
        &[
            vec![vec![0, 0, 2], vec![0, 1, 0], vec![1, 2, 1], vec![3, 2, 700]],
            vec![vec![2, 2], vec![1, 2], vec![2, 3], vec![0, 5]],
        ],
    );
}

fn expected_migrations() -> Aggregate {
    [(0, (2, 5)), (2, (3, 705))]
        .into_iter()
        .map(|(round, (migrations, cost))| (round, RoundMigrations { migrations, cost }))
        .collect()
}

const DISTRIBUTION_COLUMNS: [(&str, DataType); 3] = [
    ("round", DataType::UInt32),
    ("pnode_idx", DataType::UInt32),
    ("total_count", DataType::UInt64),
];

fn loads(counts: &[f64]) -> Vec<NodeLoad> {
    counts
        .iter()
        .enumerate()
        .map(|(i, &total_count)| NodeLoad {
            pnode_idx: i as u64,
            total_count,
        })
        .collect()
}

#[test]
fn migrations_do_not_depend_on_the_chunk_size() {
    // Un round réparti sur plusieurs blocs, des fins de ligne CRLF, pas de retour à la ligne final
    let path = write(
        "migrations.csv",
        "round,from,to,cost,key_lower,key_upper\r\n\
         0,0,1,3,1,2\r\n0,1,2,2,1,2\r\n2,0,1,700,1,2\r\n2,1,2,0,1,2\r\n2,2,3,5,1,2",
    );
    for chunk_lines in [1, 2, 3, 5, 1000] {
        assert_eq!(
            aggregate_csv(&path, chunk_lines).unwrap(),
            expected_migrations()
        );
    }
}

#[test]
fn parquet_migrations_give_the_same_totals() {
    let dir = run_dir("parquet_migrations");
    let path = dir.join("migrations.parquet");
    write_migrations(&path);
    assert_eq!(aggregate_parquet(&path).unwrap(), expected_migrations());
    assert_eq!(aggregate_run(&dir, 2).unwrap(), expected_migrations());

    // Sans Parquet, le CSV des anciens runs
    let old = run_dir("csv_migrations");
    fs::write(old.join("migrations.csv"), "round,cost\n0,2\n0,3\n2,705\n").unwrap();
    assert_eq!(aggregate_run(&old, 2).unwrap().len(), 2);

    let missing = dir.join("missing.parquet");
    write_parquet(&missing, &[("round", DataType::UInt32)], &[vec![vec![0]]]);
    let error = format!("{:#}", aggregate_parquet(&missing).unwrap_err());
    assert!(error.contains("colonne 'cost' manquante"), "{error}");
}

#[test]
fn node_distribution_is_read_round_by_round() {
    let dir = run_dir("parquet_distribution");
    let path = dir.join("node_distribution.parquet");
    // Lignes dans le désordre : chaque round est trié par pnode_idx à la lecture
    write_parquet(
        &path,
        &DISTRIBUTION_COLUMNS,
        &[
            vec![vec![0, 0, 0], vec![0, 1, 2], vec![0, 0, 0]],
            vec![vec![1, 1, 1], vec![2, 0, 1], vec![7, 1, 4]],
            vec![vec![2, 2, 2], vec![0, 1, 2], vec![3, 4, 5]],
        ],
    );

    let distribution = Distribution::open(&path).unwrap();
    assert_eq!(distribution.rounds(), 3);
    assert_eq!(
        distribution.round(1).unwrap(),
        RoundLoads {
            round: 1,
            nodes: loads(&[1.0, 4.0, 7.0])
        }
    );
    assert_eq!(
        load_final(&dir).unwrap(),
        (Some(2), loads(&[3.0, 4.0, 5.0]))
    );
    let error = format!("{:#}", distribution.round(3).unwrap_err());
    assert!(error.contains("row group 3 absent"), "{error}");

    // Sans Parquet, l'état final du CSV des anciens runs, sans numéro de round
    let old = run_dir("csv_distribution");
    fs::write(
        old.join("node_distribution.csv"),
        "pnode_idx,node_id,total_count,min_key,max_key\n1,9,4,,\n0,5,3,1,5\n",
    )
    .unwrap();
    assert_eq!(load_final(&old).unwrap(), (None, loads(&[3.0, 4.0])));
}

#[test]
fn a_row_group_holds_one_round() {
    let path = run_dir("mixed_rounds").join("node_distribution.parquet");
    write_parquet(
        &path,
        &DISTRIBUTION_COLUMNS,
        &[vec![vec![0, 1], vec![0, 1], vec![3, 4]]],
    );
    let error = format!(
        "{:#}",
        Distribution::open(&path).unwrap().round(0).unwrap_err()
    );
    assert!(
        error.contains("plusieurs rounds dans un même row group (0 et 1)"),
        "{error}"
    );
}

#[test]
fn migration_errors_are_located() {
    let path = write("invalid.csv", "round,cost\n0,1\n1,2\n2,x\n");
    let error = format!("{:#}", aggregate_csv(&path, 2).unwrap_err());
    assert!(error.ends_with("ligne 4 invalide : '2,x'"), "{error}");

    let path = write("missing.csv", "round,from\n0,1\n");
    let error = format!("{:#}", aggregate_csv(&path, 2).unwrap_err());
    assert!(error.contains("colonne 'cost' manquante"), "{error}");
}

/// Texte de référence : sortie de la première version (Python) sur les mêmes rounds.
#[test]
fn summary_is_unchanged() {
    let path = write(
        "rounds.csv",
        "round,rows,total_objects,ingest_ms,rebalance_ms,triggered,migrations,cuts_moved,objects_moved,objects_relocated,unresolved,max_load_before,max_load_after,std_before,std_after\n\
         2,900,910,1,3,True,3,3,700,600,1,500,240,0,0\n\
         0,10,10,0,1,true,2,2,5,4,0,8,4,0,0\n\
         1,0,10,0,0,false,0,0,0,0,0,4,4,0,0\n",
    );
    let rounds = load(&path, 4).unwrap();
    let summary = summary_text(&rounds, 4, "rounds.csv".as_ref());
    assert_eq!(
        summary,
        "\
Fichier                       : rounds.csv
Rounds                        : 3 (round 0 à 2)
Nodes N (déduit/forcé)        : 4  -> 3 bornes
Lignes ingérées / stockées    : 910 / 910
Rounds avec migration         : 2 (66.7% des rounds, 100.0% des rounds avec ingestion)
Bornes modifiées par migration: médiane 2 (83.3% des bornes)
Objets relocalisés (total)    : 604  = 1 x le jeu de données final
Coût total en hops            : 705  (moy. 1.17 hop / objet relocalisé)
Amplification d'écriture      : 1 objets relocalisés par ligne ingérée
Part du dataset relocalisée   : médiane 65.9% par migration (charge idéale ≥ 50)
Déséquilibre avant -> après   : médiane 2.193 -> 1.053 (charge max / idéale)
Coût par objet de charge max  : médiane 2 objets relocalisés pour 1 objet de charge max retiré
Temps de rééquilibrage total  : 0.0 h (ingestion : 0.00 h)
Contrôles de cohérence        : 1 rounds avec 'unresolved' > 0"
    );
}
