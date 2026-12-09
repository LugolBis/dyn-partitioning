#[inline]
pub(crate) fn node_succ_idx(num_nodes: usize, node_idx: usize) -> usize {
    (node_idx + 1) % num_nodes
}
