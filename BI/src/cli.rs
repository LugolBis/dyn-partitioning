//! Ligne de commande : résumés et figures des runs de chaque stratégie.

use std::{
    collections::BTreeMap,
    fs,
    num::{NonZeroU32, NonZeroUsize},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context, Result, bail};
use clap::Parser;
use rayon::iter::{IntoParallelIterator, IntoParallelRefIterator, ParallelIterator};

use crate::{
    distribution::{self, Distribution, RoundLoads},
    figures::{self, MigrationPlot},
    migrations::aggregate_run,
    plot::{Canvas, ImageFormat},
    rounds::{Round, load},
    summary::summary_text,
};

/// Résume et trace les runs de dyn-partitioning.
///
/// Le dernier run (run_*) de chaque stratégie <res-dir>/<stratégie> est traité, puis les stratégies
/// sont comparées entre elles.
#[derive(Debug, Parser)]
#[command(name = "bi", version)]
struct Args {
    /// Dossier contenant les dossiers d'expérience (<stratégie>/run_*)
    #[arg(long, value_name = "DOSSIER")]
    res_dir: PathBuf,

    /// Run <res-dir>/<stratégie>/<run> dont les figures sont à mettre à jour (les graphiques
    /// partagés l'utilisent à la place du dernier run de sa stratégie)
    #[arg(long, value_name = "RUN")]
    update: Option<PathBuf>,

    /// Dossier de sortie
    #[arg(long, value_name = "DOSSIER", default_value = "figures")]
    out: PathBuf,

    /// Format des figures 01 à 06 (les autres sont toujours en PNG)
    #[arg(long, value_enum, default_value_t = ImageFormat::Png)]
    format: ImageFormat,

    /// Résolution des PNG
    #[arg(long, default_value = "150")]
    dpi: NonZeroU32,

    /// Ouvre aussi les figures dans la visionneuse du système
    #[arg(long)]
    show: bool,

    /// Nombre de nodes N
    #[arg(long, value_name = "N")]
    nodes: NonZeroUsize,

    /// Nombre total de rounds simulés [défaut : dernier round avec migration]
    #[arg(long, value_name = "N")]
    rounds: Option<NonZeroUsize>,

    /// Nombre de lignes de migrations.csv lues par bloc (anciens runs, sans migrations.parquet)
    #[arg(long, value_name = "LIGNES", default_value = "10000")]
    chunksize: NonZeroUsize,

    /// Trace aussi la distribution des nodes à la fin de chaque round (ou d'un round sur PAS, le
    /// dernier toujours compris), pour un time lapse : <out>/<stratégie>/distribution_rounds/
    #[arg(long, value_name = "PAS", num_args = 0..=1, default_missing_value = "1")]
    timelapse: Option<NonZeroUsize>,

    /// Taille des fenêtres glissantes, en rounds (1 = aucun lissage)
    #[arg(long, value_name = "ROUNDS", default_value = "100")]
    window: NonZeroUsize,

    /// Échelle logarithmique en ordonnée pour les graphiques partagés
    #[arg(long)]
    log_y: bool,
}

/// Dernier run de chaque stratégie, par nom de stratégie.
fn latest_runs(res_dir: &Path) -> Result<BTreeMap<String, PathBuf>> {
    let mut runs = BTreeMap::new();
    for strategy in sub_directories(res_dir)? {
        let latest = sub_directories(&strategy)?
            .into_iter()
            .filter(|run| name(run).starts_with("run_"))
            .max_by_key(|run| name(run));
        if let Some(run) = latest {
            runs.insert(name(&strategy), run);
        }
    }
    Ok(runs)
}

fn sub_directories(path: &Path) -> Result<Vec<PathBuf>> {
    let context = || format!("lecture du dossier {}", path.display());
    let mut out = Vec::new();
    for entry in fs::read_dir(path).with_context(context)? {
        let entry = entry.with_context(context)?.path();
        if entry.is_dir() {
            out.push(entry);
        }
    }
    Ok(out)
}

/// Dernier composant d'un chemin.
fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Vérifie que `run` est un dossier `<res_dir>/<stratégie>/<run>` ; renvoie sa stratégie et son
/// chemin absolu.
fn check_update(run: &Path, res_dir: &Path) -> Result<(String, PathBuf)> {
    let invalid = || {
        format!(
            "--update : {} n'est pas un dossier {}/<stratégie>/<run>",
            run.display(),
            res_dir.display()
        )
    };
    let root = res_dir.canonicalize().with_context(invalid)?;
    let run_dir = run.canonicalize().with_context(invalid)?;
    match run_dir.parent() {
        Some(strategy) if run_dir.is_dir() && strategy.parent() == Some(&root) => {
            Ok((name(strategy), run_dir))
        }
        _ => bail!(invalid()),
    }
}

/// Résumé et figures d'un run ; renvoie les chemins des figures.
fn process_run(strategy: &str, run: &Path, args: &Args) -> Result<Vec<PathBuf>> {
    let rounds_path = run.join("rounds.csv");
    let rounds = load(&rounds_path, args.nodes.get())?;
    let (last_round, nodes) = distribution::load_final(run)?;
    let out = args.out.join(strategy);
    fs::create_dir_all(&out).with_context(|| format!("création de {}", out.display()))?;

    let summary = summary_text(&rounds, args.nodes.get(), &rounds_path);
    println!("{summary}\n");
    let summary_path = out.join("summary.txt");
    fs::write(&summary_path, summary + "\n")
        .with_context(|| format!("écriture de {}", summary_path.display()))?;

    type Draw = fn(&[Round], usize) -> Option<Canvas>;
    let figures: [(&str, Draw); 6] = [
        ("01_vue_ensemble", |r, w| Some(figures::overview(r, w))),
        ("02_cout_par_migration", |r, w| {
            Some(figures::cost_per_round(r, w))
        }),
        ("03_amplification_ecriture", |r, w| {
            Some(figures::amplification(r, w))
        }),
        ("04_ampleur_migrations", |r, w| {
            Some(figures::magnitude(r, w))
        }),
        ("05_benefice_vs_cout", |r, w| Some(figures::benefit(r, w))),
        ("06_temps_rebalance", figures::time),
    ];
    let save_figure = |(name, draw): (&str, Draw)| -> Result<Option<PathBuf>> {
        let Some(canvas) = draw(&rounds, args.window.get()) else {
            return Ok(None);
        };
        let path = out.join(name).with_extension(args.format.extension());
        canvas.save(&path, args.format, args.dpi.get())?;
        Ok(Some(path))
    };
    let save_distribution = || -> Result<PathBuf> {
        let path = out.join("distribution_nodes.png");
        figures::node_distribution(&nodes, last_round).save(
            &path,
            ImageFormat::Png,
            args.dpi.get(),
        )?;
        Ok(path)
    };
    let (figures, distribution) = rayon::join(
        || {
            figures
                .into_par_iter()
                .map(save_figure)
                .collect::<Result<Vec<_>>>()
        },
        save_distribution,
    );

    let mut paths: Vec<PathBuf> = figures?.into_iter().flatten().collect();
    paths.push(distribution?);
    println!("Figures :");
    for path in &paths {
        println!("  -> {}", path.display());
    }

    if let Some(step) = args.timelapse {
        timelapse(strategy, run, &out, step.get(), args.dpi.get())?;
    }
    Ok(paths)
}

/// Une image de la distribution des nodes par round retenu (un sur `step`, le dernier toujours
/// compris), dans `<out>/distribution_rounds/round_<round>.png`. Les images d'un appel précédent y
/// sont d'abord effacées : le dossier ne contient que la séquence produite.
fn timelapse(strategy: &str, run: &Path, out: &Path, step: usize, dpi: u32) -> Result<()> {
    let path = run.join(distribution::PARQUET_FILE);
    if !path.exists() {
        eprintln!(
            "Time lapse de {strategy} ignoré : pas de {} dans {} (run antérieur au stockage par round)",
            distribution::PARQUET_FILE,
            run.display()
        );
        return Ok(());
    }
    let distribution = Distribution::open(&path)?;
    let rounds = distribution.rounds();
    let mut indexes: Vec<usize> = (0..rounds).step_by(step).collect();
    if let Some(last) = rounds.checked_sub(1)
        && indexes.last() != Some(&last)
    {
        indexes.push(last);
    }

    let dir = out.join("distribution_rounds");
    clear_frames(&dir)?;
    fs::create_dir_all(&dir).with_context(|| format!("création de {}", dir.display()))?;
    let width = rounds.saturating_sub(1).to_string().len().max(5);
    let total = indexes.len();
    println!(
        "Time lapse : {total} images de {rounds} rounds -> {}",
        dir.display()
    );

    let done = AtomicUsize::new(0);
    indexes.par_iter().try_for_each(|&index| -> Result<()> {
        let RoundLoads { round, nodes } = distribution.round(index)?;
        let path = dir.join(format!("round_{round:0width$}.png"));
        figures::node_distribution(&nodes, Some(round)).save(&path, ImageFormat::Png, dpi)?;

        let done = done.fetch_add(1, Ordering::Relaxed) + 1;
        if done.is_multiple_of(total.div_ceil(10).max(1)) || done == total {
            println!("  {strategy} : {done}/{total} images");
        }
        Ok(())
    })?;
    println!(
        "  vidéo : ffmpeg -framerate 30 -pattern_type glob -i '{}/round_*.png' \
         -vf 'scale=trunc(iw/2)*2:trunc(ih/2)*2' -pix_fmt yuv420p {}",
        dir.display(),
        out.join("distribution_timelapse.mp4").display()
    );
    Ok(())
}

/// Efface les `round_*.png` de `dir`, s'il existe.
fn clear_frames(dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let context = || format!("nettoyage de {}", dir.display());
    for entry in fs::read_dir(dir).with_context(context)? {
        let path = entry.with_context(context)?.path();
        let file = name(&path);
        if path.is_file() && file.starts_with("round_") && file.ends_with(".png") {
            fs::remove_file(&path).with_context(context)?;
        }
    }
    Ok(())
}

/// Comparaison des migrations de toutes les stratégies ; renvoie les chemins des figures.
fn process_shared(runs: &BTreeMap<String, PathBuf>, args: &Args) -> Result<Vec<PathBuf>> {
    let strategies = runs
        .iter()
        .map(|(strategy, run)| {
            let rounds = aggregate_run(run, args.chunksize.get())?;
            Ok((strategy.clone(), rounds))
        })
        .collect::<Result<Vec<_>>>()?;

    let options = MigrationPlot {
        window: args.window.get(),
        log_y: args.log_y,
        n_rounds: args.rounds.map(NonZeroUsize::get),
    };
    let mut paths = Vec::new();
    for (name, canvas) in [
        (
            "nb_migrations.png",
            figures::migrations_per_round(&strategies, options)?,
        ),
        (
            "cout_migrations.png",
            figures::migration_cost_per_round(&strategies, options)?,
        ),
    ] {
        let path = args.out.join(name);
        canvas.save(&path, ImageFormat::Png, args.dpi.get())?;
        println!("  -> {}", path.display());
        paths.push(path);
    }
    Ok(paths)
}

pub fn main() -> Result<()> {
    let args = Args::parse();

    let mut runs = latest_runs(&args.res_dir)?;
    let to_process = match &args.update {
        Some(run) => {
            // Le run demandé remplace le dernier run de sa stratégie
            let (strategy, run) = check_update(run, &args.res_dir)?;
            runs.insert(strategy.clone(), run.clone());
            BTreeMap::from([(strategy, run)])
        }
        None => runs.clone(),
    };
    if runs.is_empty() {
        bail!(
            "aucun dossier <stratégie>/run_* dans {}",
            args.res_dir.display()
        );
    }

    let mut paths = Vec::new();
    for (strategy, run) in &to_process {
        paths.extend(process_run(strategy, run, &args)?);
    }
    paths.extend(process_shared(&runs, &args)?);

    if args.show {
        for path in &paths {
            open::that_detached(path)
                .with_context(|| format!("ouverture de {}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn arguments_are_consistent() {
        Args::command().debug_assert();
    }
}
