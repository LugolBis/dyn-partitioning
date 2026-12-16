from dataclasses import dataclass
from pathlib import Path
from typing import Any


@dataclass(frozen=True, eq=True, slots=True)
class PlotCfg:
    format: str
    dpi: int
    show: bool


@dataclass(frozen=True, eq=True, slots=True)
class StatsCfg:
    window: int
    log: Any


@dataclass(frozen=True, eq=True, slots=True)
class SimulationCfg:
    num_nodes: int
    rounds: int
    chunksize: int


@dataclass(frozen=True, eq=True, slots=True)
class StrategyCfg:
    out_folder: Path
    sim: SimulationCfg
    stats: StatsCfg
    plot: PlotCfg
