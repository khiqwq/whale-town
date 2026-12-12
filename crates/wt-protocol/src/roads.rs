//! Dynamic-grid road network model and `max_toll`-constrained Dijkstra shortest pathfinder.

use crate::domain::{BlockCoord, DEFAULT_GRID_DIM, MOVE_HUNGER_COST};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

/// Single directed hop in a planned route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoadHop {
    pub from: BlockCoord,
    pub to: BlockCoord,
    pub toll: u32,
}

/// Complete shortest-path result from `from` to `to`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutePlan {
    pub from: BlockCoord,
    pub to: BlockCoord,
    pub hops: Vec<RoadHop>,
    pub total_toll: u32,
    pub total_moves: usize,
    pub estimated_hunger_cost: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DijkstraState {
    cost: u32,
    hops: usize,
    node: BlockCoord,
}

impl Ord for DijkstraState {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .cost
            .cmp(&self.cost)
            .then_with(|| other.hops.cmp(&self.hops))
            .then_with(|| other.node.cmp(&self.node))
    }
}

impl PartialOrd for DijkstraState {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Road network graph over a `grid_dim × grid_dim` block map (supports 5×5, 7×7, 9×9).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoadGraph {
    grid_dim: u8,
    /// Directed edge tolls `(from, to) -> toll`.
    tolls: HashMap<(BlockCoord, BlockCoord), u32>,
    /// Fallback heuristic toll for unobserved edges (`None` = treat unobserved edges as impassable).
    fallback_unobserved_toll: Option<u32>,
}

impl Default for RoadGraph {
    fn default() -> Self {
        Self::new(DEFAULT_GRID_DIM)
    }
}

impl RoadGraph {
    /// Create a road graph for `grid_dim × grid_dim` using ring-based default tolls for unobserved roads.
    pub fn new(grid_dim: u8) -> Self {
        let mut g = Self::empty(grid_dim);
        g.populate_ring_defaults();
        g
    }

    /// Create an empty road graph where ONLY explicitly inserted edges are traversable
    /// unless `with_fallback_toll` is configured.
    pub fn empty(grid_dim: u8) -> Self {
        assert!(grid_dim >= 2, "grid_dim must be >= 2");
        Self {
            grid_dim,
            tolls: HashMap::new(),
            fallback_unobserved_toll: None,
        }
    }

    pub fn with_fallback_toll(mut self, toll: Option<u32>) -> Self {
        self.fallback_unobserved_toll = toll;
        self
    }

    pub const fn grid_dim(&self) -> u8 {
        self.grid_dim
    }

    /// Populate conservative ring-based default tolls across all adjacent blocks:
    /// - Inner ring (`max_ring <= 1`): 10
    /// - Mid ring (`max_ring == 2`): 22
    /// - Outer ring (`max_ring >= 3`): 40
    pub fn populate_ring_defaults(&mut self) {
        for x in 0..self.grid_dim {
            for y in 0..self.grid_dim {
                let u = BlockCoord::new(x, y);
                for v in u.neighbors(self.grid_dim) {
                    let ring = u
                        .ring_from_center(self.grid_dim)
                        .max(v.ring_from_center(self.grid_dim));
                    let est = match ring {
                        0 | 1 => 10,
                        2 => 22,
                        _ => 40,
                    };
                    self.tolls.entry((u, v)).or_insert(est);
                }
            }
        }
    }

    /// Set bidirectional road toll between two adjacent blocks.
    pub fn set_road_toll(&mut self, a: BlockCoord, b: BlockCoord, toll: u32) -> Result<(), String> {
        if !a.in_bounds(self.grid_dim) || !b.in_bounds(self.grid_dim) {
            return Err(format!(
                "road endpoints ({a}, {b}) out of bounds for {}x{} map",
                self.grid_dim, self.grid_dim
            ));
        }
        if !a.is_adjacent(b) {
            return Err(format!("blocks {a} and {b} are not orthogonally adjacent"));
        }
        self.tolls.insert((a, b), toll);
        self.tolls.insert((b, a), toll);
        Ok(())
    }

    /// Set directed road toll `from -> to`.
    pub fn set_directed_toll(
        &mut self,
        from: BlockCoord,
        to: BlockCoord,
        toll: u32,
    ) -> Result<(), String> {
        if !from.in_bounds(self.grid_dim) || !to.in_bounds(self.grid_dim) {
            return Err(format!(
                "road endpoints ({from}, {to}) out of bounds for {}x{} map",
                self.grid_dim, self.grid_dim
            ));
        }
        if !from.is_adjacent(to) {
            return Err(format!(
                "blocks {from} and {to} are not orthogonally adjacent"
            ));
        }
        self.tolls.insert((from, to), toll);
        Ok(())
    }

    /// Get effective toll from `from` to adjacent `to`.
    pub fn edge_toll(&self, from: BlockCoord, to: BlockCoord) -> Option<u32> {
        if !from.in_bounds(self.grid_dim) || !to.in_bounds(self.grid_dim) || !from.is_adjacent(to) {
            return None;
        }
        self.tolls
            .get(&(from, to))
            .copied()
            .or(self.fallback_unobserved_toll)
    }

    /// Ingest `blocks_cache.json` or `/block/info` JSON payloads to update live tolls.
    /// Accepts either a single `/block/info` object `{"block_id": "3,3", "adjacent_roads": [...]}`
    /// or a map `{"3,3": {"adjacent_roads": [...]}, ...}`.
    pub fn ingest_blocks_json(&mut self, data: &Value) -> usize {
        let mut updated = 0;
        if let Some(obj) = data.as_object() {
            if obj.contains_key("adjacent_roads") || obj.contains_key("adjacent_blocks") {
                updated += self.ingest_single_block_json(data);
            } else {
                for (blk_key, entry) in obj {
                    if let Ok(from) = BlockCoord::parse_with_dim(blk_key, self.grid_dim) {
                        updated += self.ingest_adjacent_list(from, entry);
                    }
                }
            }
        }
        updated
    }

    fn ingest_single_block_json(&mut self, block_info: &Value) -> usize {
        let Some(blk_str) = block_info
            .get("block_id")
            .or_else(|| block_info.get("current_block"))
            .and_then(Value::as_str)
        else {
            return 0;
        };
        let Ok(from) = BlockCoord::parse_with_dim(blk_str, self.grid_dim) else {
            return 0;
        };
        self.ingest_adjacent_list(from, block_info)
    }

    fn ingest_adjacent_list(&mut self, from: BlockCoord, entry: &Value) -> usize {
        let Some(arr) = entry
            .get("adjacent_roads")
            .or_else(|| entry.get("adjacent_blocks"))
            .and_then(Value::as_array)
        else {
            return 0;
        };
        let mut count = 0;
        for item in arr {
            let tgt_str = item
                .get("target_block")
                .or_else(|| item.get("to"))
                .or_else(|| item.get("to_block"))
                .and_then(Value::as_str);
            let toll_val = item.get("toll").and_then(Value::as_u64);
            if let (Some(ts), Some(t)) = (tgt_str, toll_val) {
                if let Ok(to) = BlockCoord::parse_with_dim(ts, self.grid_dim) {
                    if self.set_road_toll(from, to, t as u32).is_ok() {
                        count += 1;
                    }
                }
            }
        }
        count
    }

    /// Find the minimum-toll route from `start` to `goal` using Dijkstra's algorithm,
    /// breaking ties by fewer hops, while strictly filtering out any road with `toll > max_toll`
    /// (preventing `VEHICLE_BLOCKED_BY_TOLL` / `MAX_TOLL_EXCEEDED`).
    ///
    /// Pure read-only query: takes `&self` and never mutates the graph, so a shared
    /// `RoadGraph` is safe to call concurrently from multiple threads without a lock.
    pub fn find_shortest_path(
        &self,
        start: BlockCoord,
        goal: BlockCoord,
        max_toll: Option<u32>,
    ) -> Option<RoutePlan> {
        if !start.in_bounds(self.grid_dim) || !goal.in_bounds(self.grid_dim) {
            return None;
        }
        if start == goal {
            return Some(RoutePlan {
                from: start,
                to: goal,
                hops: Vec::new(),
                total_toll: 0,
                total_moves: 0,
                estimated_hunger_cost: 0,
            });
        }

        let mut best: HashMap<BlockCoord, (u32, usize)> = HashMap::new();
        let mut prev: HashMap<BlockCoord, (BlockCoord, u32)> = HashMap::new();
        let mut heap = BinaryHeap::new();

        best.insert(start, (0, 0));
        heap.push(DijkstraState {
            cost: 0,
            hops: 0,
            node: start,
        });

        while let Some(DijkstraState { cost, hops, node }) = heap.pop() {
            if node == goal {
                let mut road_hops = Vec::with_capacity(hops);
                let mut cur = goal;
                while cur != start {
                    let (p, edge_toll) = prev[&cur];
                    road_hops.push(RoadHop {
                        from: p,
                        to: cur,
                        toll: edge_toll,
                    });
                    cur = p;
                }
                road_hops.reverse();
                let total_moves = road_hops.len();
                return Some(RoutePlan {
                    from: start,
                    to: goal,
                    hops: road_hops,
                    total_toll: cost,
                    total_moves,
                    estimated_hunger_cost: (total_moves as u32) * MOVE_HUNGER_COST,
                });
            }

            if let Some(&(best_cost, best_hops)) = best.get(&node) {
                if (cost, hops) > (best_cost, best_hops) {
                    continue;
                }
            }

            for next in node.neighbors(self.grid_dim) {
                let Some(edge_toll) = self.edge_toll(node, next) else {
                    continue;
                };
                if let Some(limit) = max_toll {
                    if edge_toll > limit {
                        continue;
                    }
                }
                let next_cost = cost.saturating_add(edge_toll);
                let next_hops = hops + 1;
                let is_better = match best.get(&next) {
                    None => true,
                    Some(&(bc, bh)) => (next_cost, next_hops) < (bc, bh),
                };
                if is_better {
                    best.insert(next, (next_cost, next_hops));
                    prev.insert(next, (node, edge_toll));
                    heap.push(DijkstraState {
                        cost: next_cost,
                        hops: next_hops,
                        node: next,
                    });
                }
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_dijkstra_prefers_repaired_highway_and_respects_max_toll() {
        let mut g = RoadGraph::empty(7).with_fallback_toll(Some(30));
        // Direct route (3,3) -> (4,3) -> (5,3) has toll 30 + 30 = 60, max edge = 30.
        // Repaired detour (3,3) -> (3,4) -> (4,4) -> (5,4) -> (5,3) has toll 5 * 4 = 20, max edge = 5.
        g.set_road_toll(BlockCoord::new(3, 3), BlockCoord::new(3, 4), 5)
            .unwrap();
        g.set_road_toll(BlockCoord::new(3, 4), BlockCoord::new(4, 4), 5)
            .unwrap();
        g.set_road_toll(BlockCoord::new(4, 4), BlockCoord::new(5, 4), 5)
            .unwrap();
        g.set_road_toll(BlockCoord::new(5, 4), BlockCoord::new(5, 3), 5)
            .unwrap();

        let route = g
            .find_shortest_path(BlockCoord::new(3, 3), BlockCoord::new(5, 3), None)
            .expect("route found");
        assert_eq!(route.total_toll, 20);
        assert_eq!(route.total_moves, 4);
        assert_eq!(route.estimated_hunger_cost, 20);

        // If max_toll is 4, no path is available
        assert!(g
            .find_shortest_path(BlockCoord::new(3, 3), BlockCoord::new(5, 3), Some(4))
            .is_none());

        // If max_toll is 10, detour succeeds while high-toll direct edge (30) is filtered out
        let capped = g
            .find_shortest_path(BlockCoord::new(3, 3), BlockCoord::new(5, 3), Some(10))
            .expect("capped route");
        assert_eq!(capped.total_toll, 20);
    }

    #[test]
    fn test_dijkstra_max_toll_small_grid_path_hops_and_unreachable() {
        // 5x5 grid with only explicitly inserted edges (unobserved roads impassable).
        // (0,0) -> (1,0) -> (2,0) costs 10 + 10 = 20.
        // Detour (0,0) -> (0,1) -> (1,1) -> (2,1) -> (2,0) costs 1 + 1 + 1 + 1 = 4.
        let mut g = RoadGraph::empty(5);
        for (a, b) in [
            ((0, 0), (1, 0)),
            ((1, 0), (2, 0)),
            ((0, 0), (0, 1)),
            ((0, 1), (1, 1)),
            ((1, 1), (2, 1)),
            ((2, 1), (2, 0)),
        ] {
            g.set_road_toll(BlockCoord::new(a.0, a.1), BlockCoord::new(b.0, b.1), 1)
                .unwrap();
        }
        g.set_road_toll(BlockCoord::new(0, 0), BlockCoord::new(1, 0), 10)
            .unwrap();
        g.set_road_toll(BlockCoord::new(1, 0), BlockCoord::new(2, 0), 10)
            .unwrap();

        let start = BlockCoord::new(0, 0);
        let goal = BlockCoord::new(2, 0);

        // Unconstrained: cheapest route is the 4-hop detour.
        let route = g.find_shortest_path(start, goal, None).expect("route");
        let path: Vec<(u8, u8, u8, u8)> = route
            .hops
            .iter()
            .map(|h| (h.from.x, h.from.y, h.to.x, h.to.y))
            .collect();
        assert_eq!(
            path,
            vec![(0, 0, 0, 1), (0, 1, 1, 1), (1, 1, 2, 1), (2, 1, 2, 0)]
        );
        assert_eq!(route.hops.len(), 4);
        assert_eq!(route.total_moves, 4);
        assert_eq!(route.total_toll, 4);
        assert_eq!(route.estimated_hunger_cost, 4 * MOVE_HUNGER_COST);
        assert_eq!(route.hops.iter().map(|h| h.toll).sum::<u32>(), 4);

        // max_toll = 5 still allows the detour (every edge is 1).
        let capped = g.find_shortest_path(start, goal, Some(5)).expect("capped");
        assert_eq!(capped.total_toll, 4);
        assert_eq!(capped.hops.len(), 4);

        // max_toll = 0 filters out every edge: no route at all.
        assert!(g.find_shortest_path(start, goal, Some(0)).is_none());

        // Unreachable even without a toll cap: (4,4) has no incident edges.
        assert!(g
            .find_shortest_path(start, BlockCoord::new(4, 4), None)
            .is_none());
    }

    #[test]
    fn test_edge_toll_non_adjacent_and_out_of_bounds_return_none() {
        let g = RoadGraph::new(7);
        // Diagonals and gaps are not orthogonal neighbors, even with fallback configured.
        let g_fb = RoadGraph::empty(7).with_fallback_toll(Some(30));
        for (from, to) in [
            ((0, 0), (1, 1)), // diagonal
            ((0, 0), (0, 2)), // gap of one block
            ((3, 3), (3, 3)), // same block
            ((0, 0), (2, 0)), // two hops
        ] {
            let (a, b) = (BlockCoord::new(from.0, from.1), BlockCoord::new(to.0, to.1));
            assert_eq!(g.edge_toll(a, b), None, "adjacent-only: {a} -> {b}");
            assert_eq!(g_fb.edge_toll(a, b), None, "adjacent-only w/ fallback: {a} -> {b}");
        }
        // Out-of-bounds endpoints on a 7x7 map.
        for (from, to) in [
            ((7, 0), (6, 0)),
            ((0, 0), (0, 7)),
            ((200, 200), (200, 201)),
        ] {
            let (a, b) = (BlockCoord::new(from.0, from.1), BlockCoord::new(to.0, to.1));
            assert_eq!(g.edge_toll(a, b), None, "out of bounds: {a} -> {b}");
            assert_eq!(g_fb.edge_toll(a, b), None, "out of bounds w/ fallback: {a} -> {b}");
        }
        // Adjacent in-bounds edge still resolves.
        assert!(g.edge_toll(BlockCoord::new(0, 0), BlockCoord::new(1, 0)).is_some());
    }

    #[test]
    fn test_edge_toll_fallback_only_for_unobserved_adjacent_edges() {
        // No fallback: unobserved adjacent edge -> None; observed edge -> its toll.
        let mut g = RoadGraph::empty(7);
        let (a, b) = (BlockCoord::new(2, 2), BlockCoord::new(3, 2));
        assert_eq!(g.edge_toll(a, b), None);
        g.set_road_toll(a, b, 17).unwrap();
        assert_eq!(g.edge_toll(a, b), Some(17));
        assert_eq!(g.edge_toll(b, a), Some(17), "set_road_toll is bidirectional");

        // With fallback: unobserved adjacent edge uses fallback, observed one overrides it.
        let mut g = RoadGraph::empty(7).with_fallback_toll(Some(40));
        assert_eq!(g.edge_toll(a, b), Some(40));
        g.set_road_toll(a, b, 3).unwrap();
        assert_eq!(g.edge_toll(a, b), Some(3));
        assert_eq!(g.edge_toll(BlockCoord::new(0, 0), BlockCoord::new(0, 1)), Some(40));
    }

    #[test]
    fn test_dijkstra_supports_5x5_and_9x9_and_ingests_json() {
        let g5 = RoadGraph::new(5);
        let r5 = g5
            .find_shortest_path(BlockCoord::new(0, 0), BlockCoord::new(4, 4), None)
            .unwrap();
        assert_eq!(r5.total_moves, 8);
        assert!(g5
            .find_shortest_path(BlockCoord::new(0, 0), BlockCoord::new(5, 5), None)
            .is_none());

        let mut g9 = RoadGraph::new(9);
        let updated = g9.ingest_blocks_json(&json!({
            "8,7": {
                "adjacent_roads": [
                    {"target_block": "8,8", "toll": 3}
                ]
            }
        }));
        assert_eq!(updated, 1);
        assert_eq!(
            g9.edge_toll(BlockCoord::new(8, 7), BlockCoord::new(8, 8)),
            Some(3)
        );
        let r9 = g9
            .find_shortest_path(BlockCoord::new(4, 4), BlockCoord::new(8, 8), None)
            .unwrap();
        assert_eq!(r9.total_moves, 8);
    }
}
