use std::{env, fs, path::PathBuf};

use crate::{config, experiments};

const HELP_MSG: &str = "dyn-partitioning help message :\n\n\
dyn-partitioning [config_file_or_dir ...] [OPTIONS]\n\n\
Every config is run on the same segments: the parquet is read once and each round is consumed by \
one DynSmart per config, in parallel. The configs must therefore share `dataset`, `sfc`, `data` and \
`placement.rebalance_window`. A directory stands for all its *.yaml / *.yml files (sorted by name).\n\
Without argument the CONFIG environment variable is used (paths separated like PATH), then `config.yaml`.\n\n\
OPTIONS :\n\
\t--help, -help : display this message\n\
\t--mem-opti, -mem-opti : use more RAM to speed up ingestion (the whole dataset is loaded, sorted and read once, \
and each config holds its own copy of it).\n\n\
ENVIRONMENT :\n\
\tRAYON_NUM_THREADS : number of threads used (default: all the cores).";

/// Config files of a path: the file itself, or the yaml files of a directory (sorted by name).
fn config_files(path: PathBuf) -> Vec<PathBuf> {
    if !path.is_dir() {
        return vec![path];
    }

    let mut files: Vec<PathBuf> = fs::read_dir(&path)
        .unwrap_or_else(|err| {
            panic!(
                "Error : read the config directory '{}': {err}",
                path.display()
            )
        })
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|file| {
            file.is_file()
                && file
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml")
                    })
        })
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "Error : no *.yaml / *.yml file in '{}'",
        path.display()
    );
    files
}

pub fn main() {
    let args = env::args().skip(1).collect::<Vec<String>>();

    let memory_optimization = args.iter().any(|arg| arg.ends_with("-mem-opti"));
    let help = args.iter().any(|arg| arg.ends_with("-help"));

    if help {
        println!("{HELP_MSG}");
        return;
    }

    // Config paths: the arguments that are not options, else the CONFIG environment variable, and
    // finally "config.yaml"
    let mut cfg_paths: Vec<PathBuf> = args
        .iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(PathBuf::from)
        .collect();
    if cfg_paths.is_empty() {
        cfg_paths = env::var_os("CONFIG")
            .map(|paths| env::split_paths(&paths).collect())
            .unwrap_or_default();
    }
    if cfg_paths.is_empty() {
        cfg_paths.push(PathBuf::from("config.yaml"));
    }

    println!("CWD = {}", env::current_dir().unwrap().display());

    let cfgs: Vec<config::Config> = cfg_paths
        .into_iter()
        .flat_map(config_files)
        .map(|path| {
            println!("Using config: {}", path.display());
            let cfg = config::Config::from_yaml(path);
            if cfg.experiment.debug.unwrap_or(false) {
                println!(">>> [debug] YAML debug mode is ON");
            } else {
                println!(">>> [debug] YAML debug mode is OFF");
            }
            cfg
        })
        .collect();

    experiments::core::run_experiment(&cfgs, memory_optimization);
}
