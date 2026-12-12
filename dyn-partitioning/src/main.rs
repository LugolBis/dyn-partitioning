use std::{env, path::PathBuf};

use dyn_partitioning::{config, experiments};

fn main() {
    // Read configuration path: prioritize the first CLI argument, then the CONFIG environment variable, and finally default to "config.yaml"
    let cfg_path = env::args()
        .nth(1)
        .or_else(|| env::var("CONFIG").ok())
        .unwrap_or_else(|| "config.yaml".to_string());

    println!("CWD = {}", std::env::current_dir().unwrap().display());
    println!("Using config: {}", cfg_path);
    let cfg = config::Config::from_yaml(PathBuf::from(cfg_path));
    if cfg.experiment.debug.unwrap_or(false) {
        println!(">>> [debug] YAML debug mode is ON");
    } else {
        println!(">>> [debug] YAML debug mode is OFF");
    }

    experiments::core::run_experiment(&cfg);
}
