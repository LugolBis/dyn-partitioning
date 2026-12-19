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
use parquet::{
    arrow::ArrowWriter,
    file::{metadata::KeyValue, properties::WriterProperties},
};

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

/// Une ligne de `node_distribution` : round, pnode_idx, node_id, total_count, min_key, max_key.
type Node = (u32, u32, u64, u64, Option<u64>, Option<u64>);

/// Écrit `node_distribution.parquet`, un row group par élément de `groups`. Avec `key_max`, les
/// métadonnées du simulateur (`min_key` / `max_key` dans le sens du ring), sinon un fichier ancien.
fn write_distribution(path: &PathBuf, groups: &[Vec<Node>], key_max: Option<u64>) {
    let schema = Arc::new(Schema::new(vec![
        Field::new("round", DataType::UInt32, false),
        Field::new("pnode_idx", DataType::UInt32, false),
        Field::new("node_id", DataType::UInt64, false),
        Field::new("total_count", DataType::UInt64, false),
        Field::new("min_key", DataType::UInt64, true),
        Field::new("max_key", DataType::UInt64, true),
    ]));
    let metadata = key_max.map(|key_max| {
        vec![
            KeyValue::new("key_max".to_string(), key_max.to_string()),
            KeyValue::new("key_order".to_string(), "ring".to_string()),
        ]
    });
    let properties = WriterProperties::builder()
        .set_key_value_metadata(metadata)
        .build();
    let mut writer = ArrowWriter::try_new(
        File::create(path).unwrap(),
        schema.clone(),
        Some(properties),
    )
    .unwrap();
    for group in groups {
        let arrays: Vec<ArrayRef> = vec![
            Arc::new(UInt32Array::from_iter_values(group.iter().map(|n| n.0))),
            Arc::new(UInt32Array::from_iter_values(group.iter().map(|n| n.1))),
            Arc::new(UInt64Array::from_iter_values(group.iter().map(|n| n.2))),
            Arc::new(UInt64Array::from_iter_values(group.iter().map(|n| n.3))),
            Arc::new(UInt64Array::from_iter(group.iter().map(|n| n.4))),
            Arc::new(UInt64Array::from_iter(group.iter().map(|n| n.5))),
        ];
        writer
            .write(&RecordBatch::try_new(schema.clone(), arrays).unwrap())
            .unwrap();
        writer.flush().unwrap();
    }
    writer.close().unwrap();
}

/// Nodes 0, 1… de charges et de clés stockées données.
fn loads(nodes: &[(f64, u64)]) -> Vec<NodeLoad> {
    nodes
        .iter()
        .enumerate()
        .map(|(i, &(total_count, stored_keys))| NodeLoad {
            pnode_idx: i as u64,
            total_count,
            stored_keys,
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

/// Ring [0, 255] de 3 nodes ; au dernier round, le node 2 possède [200, 255] ∪ [0, 9].
#[test]
fn node_distribution_is_read_round_by_round() {
    let dir = run_dir("parquet_distribution");
    let path = dir.join("node_distribution.parquet");
    // Lignes dans le désordre : chaque round est trié par pnode_idx à la lecture
    let groups = [
        vec![
            (0, 0, 84, 0, None, None),
            (0, 2, 255, 2, Some(250), Some(251)),
            (0, 1, 169, 0, None, None),
        ],
        vec![
            (1, 2, 255, 7, Some(240), Some(255)),
            (1, 0, 84, 1, Some(80), Some(80)),
            (1, 1, 169, 4, Some(100), Some(149)),
        ],
        vec![
            (2, 0, 100, 3, Some(10), Some(99)),
            (2, 1, 199, 4, Some(100), Some(199)),
            (2, 2, 9, 5, Some(200), Some(3)),
        ],
    ];
    write_distribution(&path, &groups, Some(255));

    let distribution = Distribution::open(&path).unwrap();
    assert_eq!(distribution.rounds(), 3);
    assert_eq!(
        distribution.round(1).unwrap(),
        RoundLoads {
            round: 1,
            nodes: loads(&[(1.0, 1), (4.0, 50), (7.0, 16)])
        }
    );
    // L'arc stocké du node 2 passe par la clé 0 : 200..=255 puis 0..=3
    assert_eq!(
        load_final(&dir).unwrap(),
        (Some(2), loads(&[(3.0, 90), (4.0, 100), (5.0, 56 + 4)]))
    );
    let error = format!("{:#}", distribution.round(3).unwrap_err());
    assert!(error.contains("row group 3 absent"), "{error}");
}

/// Fichiers écrits avant les métadonnées : `min_key` / `max_key` sont les extrêmes numériques et
/// `key_max` vient de `params.txt`.
#[test]
fn older_files_take_the_owned_arc_of_the_node_across_key_0() {
    let dir = run_dir("old_parquet_distribution");
    fs::write(
        dir.join("params.txt"),
        "num_nodes=3\nderived_bits: lx=3 ly=3 lt=2 ring_m=8\n",
    )
    .unwrap();
    let path = dir.join("node_distribution.parquet");
    write_distribution(
        &path,
        &[vec![
            (0, 0, 100, 3, Some(10), Some(99)),
            (0, 1, 199, 4, Some(100), Some(199)),
            (0, 2, 9, 5, Some(3), Some(250)),
        ]],
        None,
    );
    // Le node 2 a des clés des deux côtés de 0 : son arc va de 199 (borne du node 1) à 9
    assert_eq!(
        load_final(&dir).unwrap(),
        (Some(0), loads(&[(3.0, 90), (4.0, 100), (5.0, 57 + 10)]))
    );

    // Sans Parquet, l'état final du CSV des anciens runs, sans numéro de round
    let old = run_dir("csv_distribution");
    fs::write(
        old.join("node_distribution.csv"),
        "pnode_idx,node_id,total_count,min_key,max_key\n1,9,4,,\n0,5,3,1,5\n",
    )
    .unwrap();
    assert_eq!(
        load_final(&old).unwrap(),
        (None, loads(&[(3.0, 5), (4.0, 0)]))
    );
}

#[test]
fn a_row_group_holds_one_round() {
    let path = run_dir("mixed_rounds").join("node_distribution.parquet");
    write_distribution(
        &path,
        &[vec![
            (0, 0, 10, 3, Some(1), Some(2)),
            (1, 1, 20, 4, Some(11), Some(12)),
        ]],
        Some(255),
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
fn the_histogram_of_a_round_is_drawn() {
    let nodes = loads(&[(3.0, 90), (0.0, 0), (5.0, 60)]);
    let png = bi::figures::node_histogram(&nodes, Some(7))
        .encode(bi::plot::ImageFormat::Png, 72)
        .unwrap();
    assert!(png.starts_with(b"\x89PNG"));
    let pixels = bi::figures::node_histogram(&nodes, None)
        .rasterize(72)
        .unwrap();
    assert_eq!((pixels.width(), pixels.height()), (11 * 72, 6 * 72));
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
