REQUIRED = [
    "round",
    "rows",
    "total_objects",
    "triggered",
    "migrations",
    "objects_moved",
    "objects_relocated",
    "max_load_before",
    "max_load_after",
]

# Les ratios "charge max / charge idéale" n'ont de sens que lorsqu'il y a
# nettement plus d'objets que de nodes ; en dessous, la charge idéale est ~1
# objet par node et les ratios explosent artificiellement.
MIN_IDEAL_LOAD = 50

COL = {
    "rows": "#4c72b0",
    "total": "#333333",
    "trig": "#8172b3",
    "before": "#c44e52",
    "after": "#55a868",
    "ideal": "#555555",
    "reloc": "#4c72b0",
    "hops": "#dd8452",
    "reb": "#c44e52",
    "ing": "#4c72b0",
}
