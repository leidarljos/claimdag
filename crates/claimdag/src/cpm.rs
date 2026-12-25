//! Critical Path Method (CPM) schedule analysis, topological wave planning,
//! work/span parallelism bounds (Brent's theorem), transitive reduction,
//! resource-conflict clustering, live-claim fencing, and K-worker LPT sharding.
//!
//! Powered by the zero-dependency `wavesched` scheduling engine.
//!
//! References:
//! - Kelley & Walker (1959), Critical-Path Planning and Scheduling
//! - Brent (1974), The Parallel Evaluation of General Arithmetic Expressions
//! - Aho, Garey & Ullman (1972), The Transitive Reduction of a Directed Graph

use std::collections::HashMap;

use wavesched::cpm::{analyze, CpmItem, CpmReport};
use wavesched::scope::ResourceScope;
use wavesched::{plan_waves, LiveHold, UnscopedPolicy, WaveConfig, WorkItem};

use crate::graph::{WorkGraph, WorkStatus};
use crate::id::WorkId;

/// CPM schedule metrics for one active (unfinished, unarchived) work node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSchedule {
    pub id: WorkId,
    pub summary: String,
    /// Earliest start time.
    pub es: u32,
    /// Earliest finish time (`es + weight`).
    pub ef: u32,
    /// Latest start time that does not delay the whole schedule.
    pub ls: u32,
    /// Latest finish time that does not delay the whole schedule.
    pub lf: u32,
    /// Total float (`ls - es`): how long the node can wait before the whole
    /// schedule slips.
    pub total_float: u32,
    /// Free float: maximum delay before slipping any immediate successor's `es`.
    pub free_float: u32,
    /// Whether this node sits on a critical path (`total_float == 0`).
    pub critical: bool,
    /// Zero-based topological execution wave index.
    pub wave: u32,
}

/// Complete CPM schedule report over all active (unfinished, unarchived) nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleReport {
    /// Total active work (`W`, sum of node weights).
    pub total_work: usize,
    /// Critical path length / span (`D`).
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
    /// Whether any dependency cycle was found. Cycle nodes are still listed
    /// and do not panic the schedule.
    pub has_cycle: bool,
    /// Nodes that participate in a dependency cycle, sorted by id.
    pub cycle_nodes: Vec<WorkId>,
}

/// One packed conflict-free worker shard inside a [`ClaimWave`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimShard {
    /// Zero-based shard index within the wave.
    pub index: usize,
    /// Ordered work node IDs assigned to this worker shard.
    pub items: Vec<WorkId>,
    /// Normalized, sorted, deduplicated resource scopes owned by this shard.
    pub scopes: Vec<String>,
    /// Sum of work weights across `items`.
    pub weight: u64,
    /// Whether this shard contains at least one CPM-critical node.
    pub critical: bool,
    /// Whether any node in this shard has no declared resource scopes.
    pub has_unscoped: bool,
}

/// One topological wave of conflict-free parallel shards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimWave {
    /// Zero-based wave index.
    pub index: usize,
    /// Conflict-free shards scheduled to execute concurrently in this wave.
    pub shards: Vec<ClaimShard>,
    /// Sum of shard weights across this wave.
    pub total_weight: u64,
    /// Maximum weight of any single shard in this wave.
    pub max_shard_weight: u64,
}

/// One active node fenced out of immediate dispatch by a live claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimWait {
    /// Blocked work node ID.
    pub item: WorkId,
    /// Blocking holder IDs, sorted and deduplicated.
    pub holders: Vec<WorkId>,
    /// Colliding resource scopes or blocking dependency IDs, sorted and deduplicated.
    pub shared: Vec<String>,
}

/// Complete conflict-clustered, K-worker LPT wave schedule over active nodes.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaimWavePlan {
    /// Number of workers that share each wave, at least one.
    pub workers: usize,
    /// Whether live `Claimed`/`Running` nodes were fenced into `waits`.
    pub fence_active: bool,
    /// Ordered execution waves of conflict-free shards.
    pub waves: Vec<ClaimWave>,
    /// Nodes waiting on live claims (by resource conflict or dependency).
    pub waits: Vec<ClaimWait>,
    /// Free nodes with no declared resource scopes.
    pub unscoped: Vec<WorkId>,
    /// CPM schedule report over the scheduled (free) nodes.
    pub cpm: ScheduleReport,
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

fn sat_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

fn schedule_from_cpm(rep: &CpmReport, summaries: &HashMap<WorkId, String>) -> ScheduleReport {
    let waves: Vec<Vec<WorkId>> = rep
        .waves
        .iter()
        .map(|wave| wave.iter().filter_map(|s| WorkId::from_hex(s)).collect())
        .collect();
    let critical_path: Vec<WorkId> = rep
        .critical_path
        .iter()
        .filter_map(|s| WorkId::from_hex(s))
        .collect();
    let redundant_edges: Vec<(WorkId, WorkId)> = rep
        .redundant_edges
        .iter()
        .filter_map(|(u, v)| Some((WorkId::from_hex(u)?, WorkId::from_hex(v)?)))
        .collect();
    let mut cycle_nodes: Vec<WorkId> = rep
        .cycle_nodes
        .iter()
        .filter_map(|id| WorkId::from_hex(id))
        .collect();
    cycle_nodes.sort_unstable();
    cycle_nodes.dedup();
    let mut nodes: Vec<NodeSchedule> = rep
        .nodes
        .iter()
        .filter_map(|n| {
            let id = WorkId::from_hex(&n.id)?;
            Some(NodeSchedule {
                id,
                summary: summaries.get(&id).cloned().unwrap_or_default(),
                es: sat_u32(n.es),
                ef: sat_u32(n.ef),
                ls: sat_u32(n.ls),
                lf: sat_u32(n.lf),
                total_float: sat_u32(n.total_float),
                free_float: sat_u32(n.free_float),
                critical: n.critical,
                wave: sat_u32(n.wave as u64),
            })
        })
        .collect();
    nodes.sort_by(|a, b| {
        a.wave
            .cmp(&b.wave)
            .then_with(|| a.total_float.cmp(&b.total_float))
            .then_with(|| a.id.cmp(&b.id))
    });

    ScheduleReport {
        total_work: usize::try_from(rep.total_work).unwrap_or(usize::MAX),
        makespan: sat_u32(rep.makespan),
        work_span_ratio: rep.work_span_ratio,
        max_parallelism: rep.max_parallelism,
        waves,
        critical_path,
        nodes,
        redundant_edges,
        has_cycle: rep.has_cycle,
        cycle_nodes,
    }
}

struct Prepared {
    id: WorkId,
    summary: String,
    weight: u64,
    deps: Vec<String>,
    scopes: Vec<ResourceScope>,
    held: bool,
    holder: String,
}

fn prepare(graph: &WorkGraph) -> Vec<Prepared> {
    graph
        .active_nodes()
        .into_iter()
        .map(|node| Prepared {
            id: node.id,
            summary: node.summary.clone(),
            weight: node.weight.max(1),
            deps: node.blocking().map(WorkId::to_hex).collect(),
            scopes: node
                .resources
                .iter()
                .map(|raw| ResourceScope::parse(raw))
                .collect(),
            held: matches!(node.status, WorkStatus::Claimed | WorkStatus::Running),
            holder: node.assignee.to_hex(),
        })
        .collect()
}

fn report_of(active: &[Prepared]) -> ScheduleReport {
    let mut summaries = HashMap::with_capacity(active.len());
    let items: Vec<CpmItem> = active
        .iter()
        .map(|node| {
            summaries.insert(node.id, node.summary.clone());
            CpmItem {
                id: node.id.to_hex(),
                weight: node.weight,
                deps: node.deps.clone(),
            }
        })
        .collect();
    schedule_from_cpm(&analyze(&items), &summaries)
}

fn plan_of(active: Vec<Prepared>, workers: usize, fence_active: bool) -> ClaimWavePlan {
    let workers = workers.max(1);
    let mut summaries = HashMap::with_capacity(active.len());
    let mut items = Vec::with_capacity(active.len());
    let mut holds = Vec::new();
    for node in active {
        summaries.insert(node.id, node.summary.clone());
        if fence_active && node.held {
            holds.push(LiveHold {
                id: node.id.to_hex(),
                holder: node.holder,
                scopes: node.scopes,
            });
            continue;
        }
        items.push(WorkItem {
            id: node.id.to_hex(),
            title: node.summary,
            project: None,
            parent: None,
            priority: 0,
            weight: node.weight,
            deps: node.deps,
            scopes: node.scopes,
            inferred_scopes: false,
        });
    }
    let config = WaveConfig {
        workers,
        group_subtrees: false,
        unscoped: UnscopedPolicy::Warn,
    };
    let plan = plan_waves(&items, &holds, &config);
    map_plan(workers, fence_active, plan, &summaries)
}

fn map_plan(
    workers: usize,
    fence_active: bool,
    plan: wavesched::WavePlan,
    summaries: &HashMap<WorkId, String>,
) -> ClaimWavePlan {
    let waves: Vec<ClaimWave> = plan
        .waves
        .into_iter()
        .map(|w| ClaimWave {
            index: w.index,
            shards: w
                .shards
                .into_iter()
                .map(|s| ClaimShard {
                    index: s.index,
                    items: s
                        .items
                        .iter()
                        .filter_map(|id| WorkId::from_hex(id))
                        .collect(),
                    scopes: s.scopes,
                    weight: s.weight,
                    critical: s.critical,
                    has_unscoped: s.has_unscoped,
                })
                .collect(),
            total_weight: w.total_weight,
            max_shard_weight: w.max_shard_weight,
        })
        .collect();
    let waits: Vec<ClaimWait> = plan
        .waits
        .into_iter()
        .filter_map(|w| {
            let item = WorkId::from_hex(&w.item)?;
            let holders: Vec<WorkId> = w
                .holders
                .iter()
                .filter_map(|h| WorkId::from_hex(h))
                .collect();
            Some(ClaimWait {
                item,
                holders,
                shared: w.shared,
            })
        })
        .collect();
    let unscoped: Vec<WorkId> = plan
        .unscoped
        .iter()
        .filter_map(|id| WorkId::from_hex(id))
        .collect();
    let cpm = schedule_from_cpm(&plan.cpm, summaries);
    ClaimWavePlan {
        workers,
        fence_active,
        waves,
        waits,
        unscoped,
        cpm,
    }
}

impl WorkGraph {
    /// Compute full CPM schedule (`ES`, `EF`, `LS`, `LF`, total float, free
    /// float, critical path, topological waves, Brent `W/D` ratio, and
    /// Aho-Garey-Ullman transitive reduction redundant edges) over all active
    /// (non-terminal, non-archived) nodes using each node's `weight.max(1)`.
    #[must_use]
    pub fn schedule_report(&self) -> ScheduleReport {
        report_of(&prepare(self))
    }

    /// Schedule and, when `workers` is set, the K-worker wave plan, sharing
    /// one active-node pass. With fencing off, the plan's CPM is the schedule,
    /// so the graph is not analyzed twice.
    #[must_use]
    pub fn schedule_and_waves(
        &self,
        workers: Option<usize>,
        fence_active: bool,
    ) -> (ScheduleReport, Option<ClaimWavePlan>) {
        let active = prepare(self);
        match workers {
            None => (report_of(&active), None),
            Some(workers) if !fence_active => {
                let plan = plan_of(active, workers, false);
                let report = plan.cpm.clone();
                (report, Some(plan))
            }
            Some(workers) => {
                let report = report_of(&active);
                (report, Some(plan_of(active, workers, true)))
            }
        }
    }

    /// Compute a conflict-clustered, K-worker LPT wave schedule over active
    /// (non-terminal, non-archived) nodes via `wavesched::plan_waves`.
    ///
    /// When `fence_active` is `true`, currently `Claimed` and `Running` nodes
    /// are treated as live resource holds so conflicting or dependent active
    /// nodes are fenced into [`ClaimWavePlan::waits`].
    #[must_use]
    pub fn wave_plan(&self, workers: usize, fence_active: bool) -> ClaimWavePlan {
        plan_of(prepare(self), workers, fence_active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{WorkFields, WorkKind, WorkRole};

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

    fn mk_sched(g: &mut WorkGraph, summary: &str, weight: u64, resources: &[&str]) -> WorkId {
        g.upsert_with_schedule(
            WorkId::ZERO,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: WorkId::ZERO,
                summary,
            },
            Some(weight),
            Some(resources.iter().map(|r| (*r).to_string()).collect()),
        )
        .unwrap()
    }

    #[test]
    fn cpm_computes_exact_floats_waves_critical_path_and_redundant_edges() {
        let mut g = WorkGraph::default();
        // Critical chain: a -> b -> c (span 3)
        // Side branch: a -> d (float 1), plus redundant edge a -> c.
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

    #[test]
    fn weighted_cpm_computes_duration_span_and_floats() {
        let mut g = WorkGraph::default();
        let a = mk_sched(&mut g, "a", 10, &[]);
        let b = mk_sched(&mut g, "b", 2, &[]);
        let c = mk_sched(&mut g, "c", 1, &[]);
        let d = mk_sched(&mut g, "d", 3, &[]);
        let e = mk_sched(&mut g, "e", 1, &[]);
        g.link_dep(a, b, WorkId::ZERO).unwrap();
        g.link_dep(c, d, WorkId::ZERO).unwrap();
        g.link_dep(b, e, WorkId::ZERO).unwrap();
        g.link_dep(d, e, WorkId::ZERO).unwrap();

        let rep = g.schedule_report();
        assert_eq!(rep.total_work, 17);
        assert_eq!(rep.makespan, 13);
        assert!((rep.work_span_ratio - (17.0 / 13.0)).abs() < 1e-12);
        assert_eq!(rep.critical_path, vec![a, b, e]);

        let d_sched = rep.nodes.iter().find(|n| n.id == d).unwrap();
        assert_eq!(d_sched.es, 1);
        assert_eq!(d_sched.ef, 4);
        assert_eq!(d_sched.ls, 9);
        assert_eq!(d_sched.lf, 12);
        assert_eq!(d_sched.total_float, 8);
        assert_eq!(d_sched.free_float, 8);
        assert!(!d_sched.critical);
        assert_eq!(d_sched.wave, 1);
    }

    #[test]
    fn wave_plan_clusters_conflicts_fences_live_claims_and_lpt_shards() {
        let mut g = WorkGraph::default();
        let held = mk_sched(&mut g, "held", 4, &["crates/core/src/**"]);
        let blocked_res = mk_sched(&mut g, "blocked-res", 2, &["crates/core/src/lib.rs"]);
        let blocked_dep = mk_sched(&mut g, "blocked-dep", 3, &["crates/downstream/src/a.rs"]);
        let shared_a = mk_sched(&mut g, "shared-a", 5, &["crates/cli/src/main.rs"]);
        let shared_b = mk_sched(&mut g, "shared-b", 4, &["crates/cli/src/**"]);
        let indep_heavy = mk_sched(&mut g, "indep-heavy", 8, &["crates/mcp/src/server.rs"]);
        let indep_light = mk_sched(&mut g, "indep-light", 2, &["crates/tui/src/view.rs"]);
        let unscoped = mk_sched(&mut g, "unscoped", 1, &[]);

        g.link_dep(held, blocked_dep, WorkId::ZERO).unwrap();

        let seat = WorkId { hi: 7, lo: 7 };
        g.claim(held, seat, None).unwrap();

        // With live-claim fencing enabled, blocked_res (resource conflict) and
        // blocked_dep (dependency on held) wait on `seat`.
        let fenced = g.wave_plan(2, true);
        assert_eq!(fenced.workers, 2);
        assert!(fenced.fence_active);
        assert_eq!(fenced.unscoped, vec![unscoped]);

        let wait_ids: Vec<WorkId> = fenced.waits.iter().map(|w| w.item).collect();
        assert_eq!(wait_ids.len(), 2, "{:?}", fenced.waits);
        assert!(wait_ids.contains(&blocked_res));
        assert!(wait_ids.contains(&blocked_dep));
        for wait in &fenced.waits {
            assert_eq!(wait.holders, vec![seat]);
            assert!(!wait.shared.is_empty());
        }

        // Remaining free items in wave 0: {shared_a + shared_b = weight 9},
        // {indep_heavy = 8}, {indep_light = 2}, {unscoped = 1}.
        // LPT onto 2 workers packs {shared_a, shared_b} + {unscoped} = 10 and
        // {indep_heavy} + {indep_light} = 10, keeping shared_a and shared_b in
        // the same shard.
        assert_eq!(fenced.waves.len(), 1);
        let wave0 = &fenced.waves[0];
        assert_eq!(wave0.shards.len(), 2);
        assert_eq!(wave0.total_weight, 20);
        assert_eq!(wave0.max_shard_weight, 10);
        assert!(wave0
            .shards
            .iter()
            .any(|s| s.items.contains(&shared_a) && s.items.contains(&shared_b)));
        assert!(wave0
            .shards
            .iter()
            .any(|s| s.items.contains(&indep_heavy) && s.items.contains(&indep_light)));
        assert!(!wave0
            .shards
            .iter()
            .any(|s| s.items.contains(&blocked_res) || s.items.contains(&blocked_dep)));

        // Disabling live-claim fencing schedules everything with no waits.
        let unfenced = g.wave_plan(3, false);
        assert!(!unfenced.fence_active);
        assert!(unfenced.waits.is_empty());
        assert_eq!(unfenced.waves.len(), 2); // blocked_dep sits in wave 1 behind held
        assert!(unfenced.waves[0]
            .shards
            .iter()
            .any(|s| s.items.contains(&held) && s.items.contains(&blocked_res)));
        assert!(unfenced.waves[1]
            .shards
            .iter()
            .any(|s| s.items.contains(&blocked_dep)));
    }

    #[test]
    fn unfenced_wave_plan_reuses_the_schedule_report() {
        let mut g = WorkGraph::default();
        let a = mk(&mut g, "a");
        let b = mk_sched(&mut g, "b", 3, &["path:x"]);
        g.link_dep(a, b, WorkId::ZERO).unwrap();
        let report = g.schedule_report();
        let (via, plan) = g.schedule_and_waves(Some(0), false);
        let plan = plan.expect("wave plan");
        assert_eq!(plan.workers, 1);
        assert!(!report.has_cycle);
        assert!(report.cycle_nodes.is_empty());
        assert_eq!(via, report);
        assert_eq!(plan.cpm, report);
    }

    #[test]
    fn a_dependency_cycle_is_reported_and_does_not_panic() {
        use crate::graph::{EdgeKind, WorkKind, WorkNode, WorkRole};
        let dir = std::env::temp_dir().join(format!("claimdag-cycle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a_id = WorkId { hi: 1, lo: 1 };
        let b_id = WorkId { hi: 2, lo: 2 };
        let node = |id: WorkId, dep: WorkId| WorkNode {
            id,
            kind: WorkKind::Task,
            status: WorkStatus::Ready,
            role: WorkRole::Unset,
            assignee: WorkId::ZERO,
            parent: WorkId::ZERO,
            deps: vec![dep],
            dep_kinds: vec![EdgeKind::Hard],
            cas_gen: 1,
            created_unix: 1,
            updated_unix: 1,
            finished_unix: 0,
            summary: "cycle".into(),
            archived: false,
            weight: 2,
            resources: Vec::new(),
        };
        let a = node(a_id, b_id);
        let b = node(b_id, a_id);
        let bytes = crate::snap::encode_nodes_capnp(&[&a, &b]).unwrap();
        std::fs::write(dir.join(crate::snap::SNAP_BIN), bytes).unwrap();
        let g = WorkGraph::open_dir(&dir).unwrap();
        let rep = g.schedule_report();
        assert!(rep.has_cycle, "{rep:?}");
        assert_eq!(rep.cycle_nodes, vec![a_id, b_id]);
        let (same, plan) = g.schedule_and_waves(Some(2), true);
        assert!(same.has_cycle);
        assert!(plan.expect("plan").cpm.has_cycle);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
