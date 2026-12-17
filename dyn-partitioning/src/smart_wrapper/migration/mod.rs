//! Hotspot migration of `DynSmart`.
//!
//! Every strategy only decides the new number of objects of each node (`counts`); the rest is shared:
//!  - `strategies`: `SuccessorOnly`, `Global`, `Neighbors` (counts only, no data is touched),
//!  - `waves`: `Waves` (same, flows only),
//!  - `apply`: counts -> contiguous regions -> data moves, new bounds and new loads,
//!  - `stats`: loads setter, log of the round, hotspot thresholds, report.
//!
//! The loads are not a field: `DynSmart::get_loads()` reads the last closed round of `meta`. A
//! rebalancing therefore works on a LOCAL copy of the loads and commits it once, at the end, with
//! `set_loads` (which closes the round again). Migrations are accounted hop by hop: an object that
//! crosses two cuts is counted at both.

mod apply;
pub mod core;
mod flows;
mod fragments;
mod statistics;
mod strategies;
mod waves;
