//! Les figures : une fonction par figure, qui renvoie un dessin prêt à enregistrer.

mod distribution;
mod histogram;
mod migrations;
mod run;

pub use distribution::node_distribution;
pub use histogram::node_histogram;
pub use migrations::{MigrationPlot, migration_cost_per_round, migrations_per_round};
pub use run::{amplification, benefit, cost_per_round, magnitude, overview, time};

use crate::plot::Color;

const ROWS: Color = Color(0x4c, 0x72, 0xb0);
const TOTAL: Color = Color::gray(0x33);
const TRIGGERED: Color = Color(0x81, 0x72, 0xb3);
const BEFORE: Color = Color(0xc4, 0x4e, 0x52);
const AFTER: Color = Color(0x55, 0xa8, 0x68);
const IDEAL: Color = Color::gray(0x55);
const RELOCATED: Color = Color(0x4c, 0x72, 0xb0);
const HOPS: Color = Color(0xdd, 0x84, 0x52);
const REBALANCE: Color = Color(0xc4, 0x4e, 0x52);
const INGEST: Color = Color(0x4c, 0x72, 0xb0);
const NO_MIGRATION: Color = Color::gray(0x99);
