//! Critical Path Method (CPM) schedule analysis, topological wave planning,
//! work/span parallelism bounds (Brent's theorem), and transitive reduction.
//!
//! References:
//! - Kelley & Walker (1959), Critical-Path Planning and Scheduling
//! - Brent (1974), The Parallel Evaluation of General Arithmetic Expressions
//! - Aho, Garey & Ullman (1972), The Transitive Reduction of a Directed Graph

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::graph::{WorkGraph, WorkNode};
use crate::id::WorkId;

/// CPM schedule metrics for one active (unfinished, unarchived) work node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSchedule {
    pub id: WorkId,
    pub summary: String,
    /// Earliest start time (unit-duration hops from roots).
    pub es: u32,
    /// Earliest finish time (`es + 1`).
    pub ef: u32,
    /// Latest start time without delaying the overall makespan.
    pub ls: u32,
    /// Latest finish time without delaying the overall makespan.
    pub lf: u32,
    /// Total float (`ls - es`): maximum delay before slipping the makespan.
    pub total_float: u32,
    /// Free float: maximum delay before slipping any immediate successor's `es`.
    pub free_float: u32,
    /// Whether this node sits on a critical path (`total_float == 0`).
    pub critical: bool,
    /// Topological execution wave index (equals `es`).
    pub wave: u32,
}

/// Complete CPM schedule report over all active (unfinished, unarchived) nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleReport {
    /// Total active work count (`W`).
    pub total_work: usize,
    /// Critical path length / span (`D`), in unit steps.
    pub makespan: u32,
    /// Average parallelism bound `W / D` (Brent's theorem lower bound on speedup).
    pub work_span_ratio: f64,
    /// Maximum concurrent width across all topological waves.
    pub max_parallelism: usize,
    /// Topological execution waves (`waves[w]` holds node IDs starting at wave `w`).
    pub waves: Vec<Vec<WorkId>>,
    /// One deterministic longest critical path (root to sink).
    pub critical_path: Vec<WorkId>,
    /// Per-node CPM schedule metrics sorted by `(wave, total_float, id)`.
    pub nodes: Vec<NodeSchedule>,
    /// Transitive-reduction redundant edges `(parent, child)` where `parent`
    /// already reaches `child` via a path of length >= 2.
    pub redundant_edges: Vec<(WorkId, WorkId)>,
}

/// Live lease diagnostic row for one currently claimed or running node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseStatus {
    pub id: WorkId,
    pub status: &'static str,
    pub holder: WorkId,
    pub cas_gen: u64,
    pub updated_unix: u64,
    pub elapsed_secs: u64,
    pub remaining_secs: u64,
    pub stale: bool,
    pub summary: String,
}

impl WorkGraph {
    /// Compute full CPM schedule (`ES`, `EF`, `LS`, `LF`, total float, free
    /// float, critical path, topological waves, Brent `W/D` ratio, and
    /// Aho-Garey-Ullman transitive reduction redundant edges) over all active
    /// (non-terminal, non-archived) nodes.
    #[must_use]
    pub fn schedule_report(&self) -> ScheduleReport {
        let mut active: Vec<&WorkNode> = self
            .list()
            .into_iter()
            .filter(|n| !n.archived && !n.status.is_terminal())
            .collect();
        active.sort_by_key(|n| n.id);

        let n = active.len();
        if n == 0 {
            return ScheduleReport {
                total_work: 0,
                makespan: 0,
                work_span_ratio: 0.0,
                max_parallelism: 0,
                waves: Vec::new(),
                critical_path: Vec::new(),
                nodes: Vec::new(),
                redundant_edges: Vec::new(),
            };
        }

        let mut idx_of: HashMap<WorkId, usize> = HashMap::with_capacity(n);
        for (i, node) in active.iter().enumerate() {
            idx_of.insert(node.id, i);
        }

        // Build active-only DAG adjacency (parent -> child) and predecessors.
        let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut indeg: Vec<usize> = vec![0; n];
        for (child_idx, node) in active.iter().enumerate() {
            let mut seen_p: BTreeSet<usize> = BTreeSet::new();
            for dep in node.blocking() {
                if let Some(&p_idx) = idx_of.get(&dep) {
                    if p_idx != child_idx && seen_p.insert(p_idx) {
                        succs[p_idx].push(child_idx);
                        preds[child_idx].push(p_idx);
                        indeg[child_idx] += 1;
                    }
                }
            }
        }
        for list in &mut succs {
            list.sort_unstable();
        }
        for list in &mut preds {
            list.sort_unstable();
        }

        // Kahn topological sort.
        let mut queue: VecDeque<usize> = VecDeque::new();
        for (i, &deg) in indeg.iter().enumerate() {
            if deg == 0 {
                queue.push_back(i);
            }
        }
        let mut topo: Vec<usize> = Vec::with_capacity(n);
        while let Some(u) = queue.pop_front() {
            topo.push(u);
            for &v in &succs[u] {
                indeg[v] = indeg[v].saturating_sub(1);
                if indeg[v] == 0 {
                    queue.push_back(v);
                }
            }
        }
        // Defensive fallback if a corrupt file contained a cycle.
        if topo.len() < n {
            let in_topo: HashSet<usize> = topo.iter().copied().collect();
            for i in 0..n {
                if !in_topo.contains(&i) {
                    topo.push(i);
                }
            }
        }

        // Forward pass: ES and EF (unit duration = 1 per active node).
        let mut es = vec![0u32; n];
        let mut ef = vec![1u32; n];
        for &u in &topo {
            let start = preds[u].iter().map(|&p| ef[p]).max().unwrap_or(0);
            es[u] = start;
            ef[u] = start.saturating_add(1);
        }
        let makespan = ef.iter().copied().max().unwrap_or(0);

        // Backward pass: LF and LS.
        let mut lf = vec![makespan; n];
        let mut ls = vec![makespan.saturating_sub(1); n];
        for &u in topo.iter().rev() {
            let finish = succs[u].iter().map(|&v| ls[v]).min().unwrap_or(makespan);
            lf[u] = finish;
            ls[u] = finish.saturating_sub(1);
        }

        // Waves and max parallelism.
        let wave_count = makespan as usize;
        let mut waves: Vec<Vec<WorkId>> = vec![Vec::new(); wave_count];
        for (i, node) in active.iter().enumerate() {
            let w = (es[i] as usize).min(wave_count.saturating_sub(1));
            waves[w].push(node.id);
        }
        let max_parallelism = waves.iter().map(Vec::len).max().unwrap_or(0);

        // Reconstruct one deterministic critical path from a critical root to a critical sink.
        let mut critical_path = Vec::new();
        if let Some(mut cur) = (0..n).find(|&i| es[i] == 0 && ls[i] == 0) {
            let mut visited_cp = HashSet::new();
            while visited_cp.insert(cur) {
                critical_path.push(active[cur].id);
                let next = succs[cur]
                    .iter()
                    .copied()
                    .find(|&v| ls[v] == es[v] && es[v] == ef[cur]);
                match next {
                    Some(v) => cur = v,
                    None => break,
                }
            }
        }

        // Transitive reduction: an edge (u -> v) is redundant iff v is reachable
        // from u via some intermediate w != v (path length >= 2).
        let mut reachable: Vec<HashSet<usize>> = vec![HashSet::new(); n];
        for &u in topo.iter().rev() {
            let mut set = HashSet::new();
            for &v in &succs[u] {
                set.insert(v);
                set.extend(reachable[v].iter().copied());
            }
            reachable[u] = set;
        }
        let mut redundant_edges = Vec::new();
        for u in 0..n {
            for &v in &succs[u] {
                let indirect = succs[u]
                    .iter()
                    .any(|&w| w != v && reachable[w].contains(&v));
                if indirect {
                    redundant_edges.push((active[u].id, active[v].id));
                }
            }
        }

        let mut nodes: Vec<NodeSchedule> = (0..n)
            .map(|i| {
                let total_float = ls[i].saturating_sub(es[i]);
                let free_float = succs[i]
                    .iter()
                    .map(|&v| es[v].saturating_sub(ef[i]))
                    .min()
                    .unwrap_or_else(|| makespan.saturating_sub(ef[i]));
                NodeSchedule {
                    id: active[i].id,
                    summary: active[i].summary.clone(),
                    es: es[i],
                    ef: ef[i],
                    ls: ls[i],
                    lf: lf[i],
                    total_float,
                    free_float,
                    critical: total_float == 0,
                    wave: es[i],
                }
            })
            .collect();
        nodes.sort_by(|a, b| {
            a.wave
                .cmp(&b.wave)
                .then_with(|| a.total_float.cmp(&b.total_float))
                .then_with(|| a.id.cmp(&b.id))
        });

        let work_span_ratio = if makespan > 0 {
            n as f64 / f64::from(makespan)
        } else {
            0.0
        };

        ScheduleReport {
            total_work: n,
            makespan,
            work_span_ratio,
            max_parallelism,
            waves,
            critical_path,
            nodes,
            redundant_edges,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{WorkFields, WorkKind, WorkRole, WorkStatus};

    fn mk(g: &mut WorkGraph, summary: &str) -> WorkId {
        g.upsert(
            WorkId::ZERO,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: WorkId::ZERO,
                summary,
            },
        )
        .unwrap()
    }

    #[test]
    fn cpm_computes_exact_floats_waves_critical_path_and_redundant_edges() {
        let mut g = WorkGraph::default();
        // Critical chain: a -> b -> c (span 3)
        // Side branch: a -> d -> c? No, d has no successors (float 2), plus redundant edge a -> c.
        let a = mk(&mut g, "a");
        let b = mk(&mut g, "b");
        let c = mk(&mut g, "c");
        let d = mk(&mut g, "d");
        g.link_dep(a, b, WorkId::ZERO).unwrap();
        g.link_dep(b, c, WorkId::ZERO).unwrap();
        g.link_dep(a, c, WorkId::ZERO).unwrap(); // transitive-reduction redundant!
        g.link_dep(a, d, WorkId::ZERO).unwrap();

        let rep = g.schedule_report();
        assert_eq!(rep.total_work, 4);
        assert_eq!(rep.makespan, 3);
        assert_eq!(rep.max_parallelism, 2); // wave 1 has b and d
        assert!((rep.work_span_ratio - (4.0 / 3.0)).abs() < 1e-12);
        assert_eq!(rep.critical_path, vec![a, b, c]);
        assert_eq!(rep.redundant_edges, vec![(a, c)]);

        let d_sched = rep.nodes.iter().find(|n| n.id == d).unwrap();
        assert_eq!(d_sched.es, 1);
        assert_eq!(d_sched.ef, 2);
        assert_eq!(d_sched.ls, 2);
        assert_eq!(d_sched.lf, 3);
        assert_eq!(d_sched.total_float, 1);
        assert_eq!(d_sched.free_float, 1);
        assert!(!d_sched.critical);
    }
}
