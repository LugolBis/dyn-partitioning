use std::{env, path::PathBuf};

use dyn_partitioning::{config, experiments};

fn main() {
    // Read configuration path: prioritize the first CLI argument, then the CONFIG environment variable, and finally default to "config.yaml"
    let args = env::args().skip(1).collect::<Vec<String>>();

    let cfg_path = args
        .first()
        .cloned()
        .or_else(|| env::var("CONFIG").ok())
        .unwrap_or_else(|| "config.yaml".to_string());

    let memory_optimization = args.iter().find(|arg| arg.ends_with("-mem-opti")).is_some();
    let help = args.iter().find(|arg| arg.ends_with("-help")).is_some();

    println!("CWD = {}", std::env::current_dir().unwrap().display());
    println!("Using config: {}", cfg_path);

    let help_msg = "dyn-partitioning help message :\n\ndyn-partitioning config_file_path [OTPIONS]\n\nOPTIONS :\n\t--help, -help : display this message\n\t--mem-opti, -mem-opti : use more RAM to speed up ingestion.";

    if help {
        println!("{}", help_msg);
        return;
    }

    let cfg = config::Config::from_yaml(PathBuf::from(cfg_path));
    if cfg.experiment.debug.unwrap_or(false) {
        println!(">>> [debug] YAML debug mode is ON");
    } else {
        println!(">>> [debug] YAML debug mode is OFF");
    }

    experiments::core::run_experiment(&cfg, memory_optimization);
}
