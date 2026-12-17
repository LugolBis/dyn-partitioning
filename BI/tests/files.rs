//! Lecture des fichiers d'un run et résumé.

use std::{fs, path::PathBuf};

use bi::{
    migrations::{Aggregate, RoundMigrations, aggregate},
    rounds::load,
    summary::summary_text,
};

fn write(name: &str, content: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    fs::write(&path, content).unwrap();
    path
}

#[test]
fn migrations_do_not_depend_on_the_chunk_size() {
    // Un round réparti sur plusieurs blocs, des fins de ligne CRLF, pas de retour à la ligne final
    let path = write(
        "migrations.csv",
        "round,from,to,cost,key_lower,key_upper\r\n\
         0,0,1,3,1,2\r\n0,1,2,2,1,2\r\n2,0,1,700,1,2\r\n2,1,2,0,1,2\r\n2,2,3,5,1,2",
    );
    let expected: Aggregate = [(0, (2, 5)), (2, (3, 705))]
        .into_iter()
        .map(|(round, (migrations, cost))| (round, RoundMigrations { migrations, cost }))
        .collect();
    for chunk_lines in [1, 2, 3, 5, 1000] {
        assert_eq!(aggregate(&path, chunk_lines).unwrap(), expected);
    }
}

#[test]
fn migration_errors_are_located() {
    let path = write("invalid.csv", "round,cost\n0,1\n1,2\n2,x\n");
    let error = format!("{:#}", aggregate(&path, 2).unwrap_err());
    assert!(error.ends_with("ligne 4 invalide : '2,x'"), "{error}");

    let path = write("missing.csv", "round,from\n0,1\n");
    let error = format!("{:#}", aggregate(&path, 2).unwrap_err());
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
