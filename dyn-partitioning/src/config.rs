use serde::Deserialize;
use std::io::Read;
use std::{fs::File, path::PathBuf};

use smartnode::config::{DatasetConfig, ExperimentConfig, NetworkConfig, OutputConfig, SfcConfig};

use crate::smart_wrapper::models::SmartStrategy;

#[derive(Debug, Deserialize)]
pub struct DataConfig {
    pub parquet_path: String,
    /// 0 or none means no limitation
    pub max_ingest: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct PlacementConfig {
    /// Strategy used to aggregate an rebalancing the key bounds
    pub strategy: SmartStrategy,
    pub low_ratio: f64,
    pub high_ratio: f64,
    pub rebalance_window: u64,
}

#[derive(Debug, Deserialize)]
pub struct Config {
    /// /!\ Required for Sfc
    pub dataset: DatasetConfig,
    pub sfc: SfcConfig,
    pub data: DataConfig,
    pub output: OutputConfig,
    pub network: NetworkConfig,
    pub experiment: ExperimentConfig,
    pub placement: PlacementConfig,
}

impl Config {
    pub fn from_yaml(path: PathBuf) -> Self {
        let mut file = File::open(path).expect("failed to open yaml config");
        let mut buffer = String::new();
        file.read_to_string(&mut buffer)
            .expect("failed to read config yaml");
        serde_yaml::from_str::<Config>(&buffer).expect("failed to parse config yaml")
    }
}
