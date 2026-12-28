//! Interference graph with conservative coalescing and simplify-select coloring.

use crate::bitset::BitSet;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};

/// A register-to-register move between two graph nodes.
#[derive(Debug, Clone, Copy)]
pub(super) struct Move {
    /// Position in the instruction stream.
    pub(super) index: usize,
    pub(super) src: u32,
    pub(super) dst: u32,
    /// A 32-bit write whose zeroing of the upper half may be observable.
    pub(super) clears_upper: bool,
    /// The copy would otherwise keep two identical values live together.
    pub(super) live_source: bool,
}

/// Nodes `0..hard` are the hard registers, precolored with their own id. They
/// interfere with one another and are never spilled.
pub(super) struct Graph {
    hard: u32,
    neighbors: Vec<BitSet>,
    degree: Vec<u32>,
    spill_cost: Vec<f64>,
}

impl Graph {
    pub(super) fn new(hard: u32, spill_cost: Vec<f64>) -> Self {
        let mut graph = Self {
            hard,
            neighbors: vec![BitSet::default(); spill_cost.len()],
            degree: vec![0; spill_cost.len()],
            spill_cost,
        };
        for a in 0..hard {
            for b in (0..hard).filter(|&b| b != a) {
                graph.neighbors[a as usize].insert(b);
            }
            graph.degree[a as usize] = hard - 1;
        }
        graph
    }

    /// Makes `node` interfere with everything in `live` except itself and
    /// `exempt`.
    pub(super) fn add_edges(&mut self, node: u32, live: &BitSet, exempt: Option<u32>) {
        let mut own = std::mem::take(&mut self.neighbors[node as usize]);
        let mut added = 0;
        own.absorb(live, [Some(node), exempt], |other| {
            self.neighbors[other as usize].insert(node);
            self.degree[other as usize] += 1;
            added += 1;
        });
        self.neighbors[node as usize] = own;
        self.degree[node as usize] += added;
    }

    fn is_hard(&self, node: u32) -> bool {
        node < self.hard
    }

    fn interferes(&self, a: u32, b: u32) -> bool {
        self.neighbors[a as usize].contains(b)
    }

    /// Merges the operands of moves wherever that cannot make the graph harder
    /// to color. Returns the node each node was merged into, or None if no move
    /// could be coalesced.
    pub(super) fn coalesce(&mut self, moves: &[Move]) -> Option<Vec<u32>> {
        let mut parent: Vec<u32> = (0..self.neighbors.len() as u32).collect();
        let mut significant = BitSet::with_capacity(self.neighbors.len());
        for (node, &degree) in self.degree.iter().enumerate() {
            if degree >= self.hard {
                significant.insert(node as u32);
            }
        }

        let mut merged_any = false;
        for mov in self.moves_by_priority(moves) {
            let src = find(&mut parent, mov.src);
            let dst = find(&mut parent, mov.dst);
            if src == dst || self.interferes(src, dst) {
                continue;
            }
            let (from, into) = if self.is_hard(src) {
                (dst, src)
            } else {
                (src, dst)
            };
            // George's test against a hard register, Briggs' between pseudos.
            // Two hard registers always interfere, so `from` is a pseudo.
            let from_neighbors = &self.neighbors[from as usize];
            let into_neighbors = &self.neighbors[into as usize];
            let safe = if self.is_hard(into) {
                from_neighbors.all_in_or_outside(into_neighbors, &significant)
            } else {
                from_neighbors.count_union_within(into_neighbors, &significant) < self.hard
            };
            if safe {
                self.merge(from, into, &mut significant);
                parent[from as usize] = into;
                merged_any = true;
            }
        }

        merged_any.then(|| {
            (0..parent.len() as u32)
                .map(|node| find(&mut parent, node))
                .collect()
        })
    }

    /// After hard register moves, prefer copies that also reduce register
    /// pressure. Break ties using the weighted number of operand uses.
    fn moves_by_priority(&self, moves: &[Move]) -> Vec<Move> {
        let mut ordered: Vec<Move> = moves
            .iter()
            .copied()
            .filter(|mov| mov.src != mov.dst)
            .collect();
        let score = |mov: &Move| {
            (
                (
                    self.is_hard(mov.src) || self.is_hard(mov.dst),
                    mov.live_source,
                ),
                self.spill_cost[mov.src as usize] + self.spill_cost[mov.dst as usize],
            )
        };
        ordered.sort_by(|a, b| {
            let ((a_rank, a_cost), (b_rank, b_cost)) = (score(a), score(b));
            b_rank
                .cmp(&a_rank)
                .then(b_cost.total_cmp(&a_cost))
                .then(a.index.cmp(&b.index))
        });
        ordered
    }

    fn merge(&mut self, from: u32, into: u32, significant: &mut BitSet) {
        let moved = std::mem::take(&mut self.neighbors[from as usize]);
        self.degree[from as usize] = 0;
        significant.remove(from);
        moved.for_each(|node| {
            self.neighbors[node as usize].remove(from);
            if self.neighbors[into as usize].insert(node) {
                self.neighbors[node as usize].insert(into);
                self.degree[into as usize] += 1;
            } else {
                // `from` and `into` were both neighbors; now there is one.
                self.degree[node as usize] -= 1;
                if self.degree[node as usize] < self.hard {
                    significant.remove(node);
                }
            }
        });
        if self.degree[into as usize] >= self.hard {
            significant.insert(into);
        }
    }

    /// Color spilled live ranges into reusable stack slots. Unlike machine
    /// registers, slots have a type and an unbounded number of colors.
    /// Visit high-degree nodes first and break ties by original pseudo ID.
    pub(super) fn share_spills(
        &self,
        roots: &mut [u32],
        colors: &[Option<u32>],
        kind: impl Fn(u32) -> Option<crate::types::CType>,
    ) {
        let mut spilled: Vec<_> = (self.hard..roots.len() as u32)
            .filter(|&i| roots[i as usize] == i && colors[i as usize].is_none())
            .collect();
        if spilled.len() < 2 {
            return;
        }
        spilled.sort_unstable_by_key(|&i| (Reverse(self.degree[i as usize]), i));
        let mut slots = HashMap::<_, Vec<u32>>::new();
        let mut assigned = vec![None; roots.len()];
        // A stamp per slot avoids clearing a large set at every node.
        let mut forbidden = vec![u32::MAX; roots.len()];
        for node in spilled {
            let Some(ty) = kind(node) else { continue };
            self.neighbors[node as usize].for_each(|neighbor| {
                if let Some(slot) = assigned[neighbor as usize] {
                    forbidden[slot as usize] = node;
                }
            });
            let homes = slots.entry(ty).or_default();
            let home = homes
                .iter()
                .copied()
                .find(|&slot| forbidden[slot as usize] != node)
                .unwrap_or_else(|| {
                    homes.push(node);
                    node
                });
            assigned[node as usize] = Some(home);
        }
        for node in roots {
            if let Some(home) = assigned[*node as usize] {
                *node = home;
            }
        }
    }

    /// Colors `pseudos`, returning a color per node; None means spilled.
    pub(super) fn color(&self, pseudos: impl Iterator<Item = u32>) -> Vec<Option<u32>> {
        let node_count = self.neighbors.len();
        let mut degree = self.degree.clone();
        let mut remaining = vec![false; node_count];
        let mut remaining_count = 0;
        let mut low_degree = VecDeque::new();
        // Cheapest node to spill first, by cost per neighbor. Removing a
        // neighbor only ever raises that ratio, so entries are lower bounds
        // that are refreshed when popped.
        let mut spill_order = BinaryHeap::new();
        // Nonnegative floats sort like their bit patterns.
        let ratio = |node: u32, degree: u32| {
            (self.spill_cost[node as usize] / f64::from(degree.max(1))).to_bits()
        };
        for node in pseudos {
            remaining[node as usize] = true;
            remaining_count += 1;
            if degree[node as usize] < self.hard {
                low_degree.push_back(node);
            } else {
                spill_order.push(Reverse((ratio(node, degree[node as usize]), node)));
            }
        }

        // Simplify: remove nodes that are certain to be colorable, falling back
        // to an optimistic spill candidate when there are none.
        let mut stack = Vec::with_capacity(remaining_count);
        while stack.len() < remaining_count {
            let node = match low_degree.pop_front() {
                Some(node) => node,
                None => {
                    let Some(Reverse((bits, node))) = spill_order.pop() else {
                        break;
                    };
                    if !remaining[node as usize] {
                        continue;
                    }
                    let current = ratio(node, degree[node as usize]);
                    if current != bits {
                        spill_order.push(Reverse((current, node)));
                        continue;
                    }
                    node
                }
            };
            if !std::mem::replace(&mut remaining[node as usize], false) {
                continue;
            }
            stack.push(node);
            self.neighbors[node as usize].for_each(|neighbor| {
                if remaining[neighbor as usize] {
                    let degree = &mut degree[neighbor as usize];
                    *degree -= 1;
                    // Queue it once, as it crosses the threshold.
                    if *degree + 1 == self.hard {
                        low_degree.push_back(neighbor);
                    }
                }
            });
        }

        // Select: give each node the first color its neighbors left free.
        let mut colors: Vec<Option<u32>> = (0..node_count as u32)
            .map(|node| self.is_hard(node).then_some(node))
            .collect();
        while let Some(node) = stack.pop() {
            let mut used = 0u64;
            self.neighbors[node as usize].for_each(|neighbor| {
                if let Some(color) = colors[neighbor as usize] {
                    used |= 1 << color;
                }
            });
            let free = used.trailing_ones();
            colors[node as usize] = (free < self.hard).then_some(free);
        }
        colors
    }
}

/// Union-find lookup with path halving.
fn find(parent: &mut [u32], mut node: u32) -> u32 {
    while parent[node as usize] != node {
        parent[node as usize] = parent[parent[node as usize] as usize];
        node = parent[node as usize];
    }
    node
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(nodes: &[u32]) -> BitSet {
        let mut set = BitSet::default();
        for &node in nodes {
            set.insert(node);
        }
        set
    }

    fn mov(index: usize, src: u32, dst: u32) -> Move {
        Move {
            index,
            src,
            dst,
            clears_upper: false,
            live_source: false,
        }
    }

    #[test]
    fn hard_register_moves_are_coalesced_first() {
        // Nodes: hard 0; pseudos 1..=5 with their use counts.
        let graph = Graph::new(1, vec![f64::INFINITY, 1.0, 1.0, 10.0, 2.0, 2.0]);
        let moves = [mov(0, 1, 2), mov(1, 3, 0), mov(2, 4, 5)];
        let order: Vec<usize> = graph
            .moves_by_priority(&moves)
            .iter()
            .map(|mov| mov.index)
            .collect();
        assert_eq!(order, vec![1, 2, 0]);
    }

    #[test]
    fn merging_keeps_degrees_in_step_with_the_edges() {
        let mut graph = Graph::new(2, vec![f64::INFINITY, f64::INFINITY, 1.0, 1.0, 1.0, 1.0]);
        graph.add_edges(2, &bits(&[2, 4]), None);
        graph.add_edges(3, &bits(&[3, 4, 5]), None);
        let roots = graph.coalesce(&[mov(0, 2, 3)]).expect("2 merges into 3");
        assert_eq!(roots, vec![0, 1, 3, 3, 4, 5]);
        for node in 0..6 {
            let mut count = 0;
            graph.neighbors[node].for_each(|other| {
                assert!(graph.interferes(other, node as u32));
                count += 1;
            });
            assert_eq!(count, graph.degree[node], "degree of node {node}");
        }
    }

    #[test]
    fn interfering_moves_are_not_coalesced() {
        let mut graph = Graph::new(2, vec![f64::INFINITY, f64::INFINITY, 1.0, 1.0]);
        graph.add_edges(2, &bits(&[3]), None);
        assert!(graph.coalesce(&[mov(0, 2, 3)]).is_none());
    }

    #[test]
    fn the_cheapest_node_spills_when_registers_run_out() {
        // Three mutually interfering pseudos, two registers.
        let mut graph = Graph::new(2, vec![f64::INFINITY, f64::INFINITY, 5.0, 1.0, 5.0]);
        graph.add_edges(2, &bits(&[3, 4]), None);
        graph.add_edges(3, &bits(&[4]), None);
        let colors = graph.color(2..5);
        assert_eq!(colors[3], None);
        assert!(colors[2].is_some() && colors[4].is_some());
        assert_ne!(colors[2], colors[4]);
    }

    #[test]
    fn spilled_values_can_share_only_compatible_noninterfering_slots() {
        use crate::types::CType;
        let mut g = Graph::new(1, vec![1.; 8]);
        g.add_edges(1, &[2, 3].into_iter().collect(), None);
        g.add_edges(2, &[3].into_iter().collect(), None);
        g.add_edges(4, &[2, 3].into_iter().collect(), None);
        let mut roots = [0, 1, 2, 3, 4, 5, 4, 7];
        let colors = [Some(0), None, None, None, None, None, None, Some(0)];
        g.share_spills(&mut roots, &colors, |n| {
            Some(if n == 5 { CType::Long } else { CType::Int })
        });
        assert_eq!(roots[0], 0);
        assert_eq!(roots[7], 7);
        assert_eq!(roots[1], roots[4]);
        assert_eq!(roots[6], roots[4]);
        assert_ne!(roots[1], roots[2]);
        assert_ne!(roots[1], roots[3]);
        assert_ne!(roots[2], roots[3]);
        assert_ne!(roots[5], roots[4]);
    }
}
