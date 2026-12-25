//! Claim/complete DAG. Host process is the sole mutator.
//!
//! Identity is [`WorkId`] (xxh3-128). Closed enums for kind/status/role.
//! One open text field: summary. Snapshot is unpacked Cap'n `work.bin`
//! (mmap).

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};

use xxhash_rust::xxh3::xxh3_64_with_seed;

use crate::id::{mint_work_id, WorkId};

/// Fast non-cryptographic hasher for internal 128-bit [`WorkId`] maps/sets.
/// Works equally well for production xxh3-128 IDs and sequential synthetic IDs.
#[derive(Default, Clone, Copy, Debug)]
struct WorkIdBuildHasher;

#[derive(Default)]
struct WorkIdHasher(u64);

impl Hasher for WorkIdHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        for chunk in bytes.chunks_exact(8) {
            let v = u64::from_ne_bytes(chunk.try_into().unwrap());
            h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        }
        let rem = bytes.chunks_exact(8).remainder();
        if !rem.is_empty() {
            let mut tail = 0u64;
            for &b in rem {
                tail = (tail << 8) | u64::from(b);
            }
            h = (h.rotate_left(5) ^ tail).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(K);
    }
}

impl BuildHasher for WorkIdBuildHasher {
    type Hasher = WorkIdHasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        WorkIdHasher(0)
    }
}

type IdMap<V> = HashMap<WorkId, V, WorkIdBuildHasher>;
type IdSet = HashSet<WorkId, WorkIdBuildHasher>;

/// How long a claim stands before anybody may take it back, in seconds. One
/// value for every seat, or one takes back what another still holds.
///
/// A sitting does not renew while its holder still runs, so this is how long
/// a gone holder may stay quiet before the next sitting hands the claim back.
/// On an Intel Xeon (family 6, model 207, 8 cores), at e0f79d7, five runs of
/// `ljos sitting ISSUE --verbose` (ljos 0.37.0, vissue 0.23.1, deedar 0.6.1,
/// this claimdag, `PACKSET_URL=off`, `LJOS_TRACKER_GIT=off`) put the longest
/// section at `== doctor`, 242.9 ms median (242.2 to 243.1), and the whole
/// sitting at 541 ms. One sitting on a graph of 4096 nodes took 162 ms to
/// list that graph and reclaim, still under the doctor. Fifteen minutes is many
/// of those sittings, so one that is still printing stays inside the lease.
/// A crashed holder gives the node back the same day, and gives back the one
/// claim its assignee is allowed. The measured step is under this, so the
/// value stays 900.
pub const DEFAULT_LEASE_SECS: u64 = 900;

/// Snapshot format written by this crate.
pub const FORMAT_V1: &str = "claimdag/v1";

/// Snapshot filename under the host state dir (unpacked Cap'n, mmap).
pub const SNAP_FILE: &str = crate::snap::SNAP_BIN;

/// How many nodes the graph holds before prune drops finished work. Every
/// call loads the whole snapshot, and a writing call saves it whole, so the
/// cost grows with the node count (measurements/node-cap.org, 8-core Xeon).
/// The budget is 10 ms for a writing call on a full graph, a tenth of the
/// 100 ms within which an answer still reads as immediate (Miller 1968,
/// Nielsen 1993), so a seat can chain ten calls in that time. 4096 is the
/// largest measured size inside it (7.1 ms; 8192 took 11.4 ms), and what
/// is left covers summaries up to 256 bytes (9.1 ms).
const MAX_WORK_NODES: usize = 4096;

/// Nothing outside this crate reads the ledger, and the command line, the
/// MCP server and the TUI each load a fresh graph for every call, so the
/// cap only bounds a program that keeps one graph for many calls. The
/// budget is the graph itself: room for two ops, a creation and a finish,
/// for every node a full graph holds is 512 KiB of 64-byte entries, under
/// the 768 KiB snapshot of that graph (measurements/node-cap.org).
const MAX_LEDGER: usize = 2 * MAX_WORK_NODES;

/// How many pruned nodes the graph answers for at least: one full graph's
/// worth, so a finished node is remembered until as many nodes again have
/// been dropped after it. measurements/node-cap.org has the cost.
const MAX_PRUNED: usize = MAX_WORK_NODES;

/// The file beside `work.bin` that names each pruned node and the status
/// it finished with, one `ID STATUS` line each, oldest first. It is not in
/// `work.bin`, so the snapshot keeps the bytes earlier releases wrote.
const PRUNED_FILE: &str = "pruned.log";

/// The file beside `work.bin` for scheduling fields that differ from the
/// default (`weight` and `resources`). It is absent when every node has the
/// defaults (`weight == 1` and empty `resources`), so `work.bin` has the
/// bytes earlier releases wrote.
pub const SCHEDULE_FILE: &str = "schedule.tsv";
const SCHEDULE_FORMAT_V1: &str = "claimdag-schedule/v1";

/// An id that is not in the snapshot.
///
/// `list --all` is the inventory of ids. The default list hides terminal and
/// archived nodes, so it cannot answer which ids are there.
fn unknown_id(verb: &str, id: WorkId) -> String {
    format!("{verb}: unknown id {}. claimdag list --all", id.to_hex())
}

/// Who asked, and who holds the node, for a warning on a call that still runs.
///
/// `updated_unix` is the lease clock: claim, renew and running all write it,
/// so it is the second this holder was last recorded.
fn mismatch_detail(verb: &str, node: &WorkNode, actor: WorkId) -> String {
    format!(
        "{verb} {} actor {} holder {} since {}",
        node.id.to_hex(),
        actor.to_hex(),
        node.assignee.to_hex(),
        node.updated_unix
    )
}

/// A claim of a node that is already claimed or running.
///
/// `updated_unix` is the lease clock, the second this holder was last
/// recorded. Release hands the claim back. With no holder, `--force` is the
/// logged way, as it is on release itself.
fn claim_held(node: &WorkNode) -> String {
    let id = node.id.to_hex();
    let status = node.status.as_str();
    if node.assignee.is_zero() {
        return format!(
            "claim: status {status}. node {id} has no holder. claimdag release {id} --force"
        );
    }
    let holder = node.assignee.to_hex();
    format!(
        "claim: status {status}. node {id} is held by {holder} since unix {}. claimdag release {id} --actor {holder}",
        node.updated_unix
    )
}

/// The generation the caller sent is not the one stored.
///
/// That stored generation is the fencing token a later claim has to repeat.
fn claim_gen_mismatch(node: &WorkNode) -> String {
    format!(
        "claim: gen mismatch. node {} is generation {}",
        node.id.to_hex(),
        node.cas_gen
    )
}

/// This assignee already holds a live claim, and one is the limit.
///
/// Each held id has to be released or completed before another claim. The
/// ids are sorted so the line does not depend on map order.
fn assignee_busy(assignee: WorkId, mut held: Vec<WorkId>) -> String {
    held.sort();
    let who = assignee.to_hex();
    let listed = held
        .iter()
        .map(|id| id.to_hex())
        .collect::<Vec<_>>()
        .join(" ");
    let commands = held
        .iter()
        .map(|id| {
            let hex = id.to_hex();
            format!("claimdag release {hex} --actor {who} or claimdag complete {hex} --actor {who}")
        })
        .collect::<Vec<_>>()
        .join(". ");
    format!("claim: assignee busy {listed}. {commands}")
}

/// Upsert does not reopen a finished node. `reopen` does.
fn upsert_terminal(node: &WorkNode) -> String {
    let id = node.id.to_hex();
    format!(
        "upsert: node is terminal. node {id} is {}. claimdag reopen {id}",
        node.status.as_str()
    )
}

/// The command that ends a live claim: complete it, or hand it back.
///
/// `completeWork` is not a command. With no holder, `--force` is the logged
/// way to act for nobody.
fn release_or_complete(node: &WorkNode) -> String {
    let id = node.id.to_hex();
    if node.assignee.is_zero() {
        return format!("claimdag complete {id} --force or claimdag release {id} --force");
    }
    let holder = node.assignee.to_hex();
    format!("claimdag complete {id} --actor {holder} or claimdag release {id} --actor {holder}")
}

/// Upsert does not end a live claim. Complete and release do.
fn upsert_claimed(node: &WorkNode) -> String {
    let id = node.id.to_hex();
    let next = release_or_complete(node);
    if node.assignee.is_zero() {
        return format!(
            "upsert: node is claimed. node {id} is {}. {next}",
            node.status.as_str()
        );
    }
    let holder = node.assignee.to_hex();
    format!(
        "upsert: node is claimed. node {id} is held by {holder} since unix {}. {next}",
        node.updated_unix
    )
}

/// Claim, complete and release own claimed, running and terminal.
///
/// Upsert does not, and there is no `claimWork` or `completeWork` command.
/// A live node is already held, so the way off it is complete or release.
fn upsert_lifecycle(node: &WorkNode, asked: WorkStatus) -> String {
    let id = node.id.to_hex();
    let command = if matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
        release_or_complete(node)
    } else {
        match asked {
            WorkStatus::Claimed | WorkStatus::Running => {
                format!("claimdag claim {id} --assignee")
            }
            WorkStatus::Done | WorkStatus::Failed | WorkStatus::Cancelled => {
                format!("claimdag complete {id} --status {}", asked.as_str())
            }
            WorkStatus::Todo | WorkStatus::Ready | WorkStatus::Blocked => {
                format!("claimdag claim {id} --assignee or claimdag complete {id}")
            }
        }
    };
    format!("upsert: status claim/run/terminal requires {command}")
}

/// An endpoint of a dependency edge is not in the graph.
///
/// `list --all` is the inventory of ids. The default list hides terminal
/// and archived nodes, so it cannot answer which id is missing.
fn missing_endpoint(verb: &str, role: &str, id: WorkId) -> String {
    format!(
        "{verb}: {role} missing. unknown id {}. claimdag list --all",
        id.to_hex()
    )
}

/// Archive applies to a finished node.
///
/// The id and its status are what `get` would have said. `list --all` is
/// the inventory when this was the wrong id. Complete is what makes the
/// node archivable.
fn archive_not_terminal(node: &WorkNode) -> String {
    let id = node.id.to_hex();
    let status = node.status.as_str();
    if node.assignee.is_zero() {
        return format!(
            "archive: not terminal. node {id} is {status}. claimdag complete {id} --force. claimdag list --all"
        );
    }
    let holder = node.assignee.to_hex();
    format!(
        "archive: not terminal. node {id} is {status} and held by {holder} since unix {}. claimdag complete {id} --actor {holder}. claimdag list --all",
        node.updated_unix
    )
}

/// Work node status (CAS claim/complete).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkStatus {
    Todo,
    Ready,
    Claimed,
    Running,
    Blocked,
    Done,
    Failed,
    Cancelled,
}

impl WorkStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::Ready => "ready",
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "todo" => Some(Self::Todo),
            "ready" => Some(Self::Ready),
            "claimed" => Some(Self::Claimed),
            "running" => Some(Self::Running),
            "blocked" => Some(Self::Blocked),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkRole {
    Unset,
    Explore,
    Architect,
    Implementor,
    Verifier,
    Orchestrator,
    General,
}

impl WorkRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unset => "unset",
            Self::Explore => "explore",
            Self::Architect => "architect",
            Self::Implementor => "implementor",
            Self::Verifier => "verifier",
            Self::Orchestrator => "orchestrator",
            Self::General => "general",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "unset" => Some(Self::Unset),
            "explore" => Some(Self::Explore),
            "architect" => Some(Self::Architect),
            "implementor" => Some(Self::Implementor),
            "verifier" => Some(Self::Verifier),
            "orchestrator" => Some(Self::Orchestrator),
            "general" => Some(Self::General),
            _ => None,
        }
    }
}

/// Affinity tier of a work node to a worker's role:
/// - 0: Exact match (`node_role == worker_role`), or both are `Unset` or `General`
/// - 1: Flexible match (one of the two is `Unset` or `General`)
/// - 2: Mismatched specialization (e.g. Explorer assigned to Verifier when alternatives exist)
#[must_use]
pub fn role_affinity_tier(node_role: WorkRole, worker_role: WorkRole) -> u8 {
    if worker_role == WorkRole::Unset || worker_role == WorkRole::General {
        if node_role == WorkRole::Unset || node_role == WorkRole::General {
            0
        } else {
            1
        }
    } else if node_role == worker_role {
        0
    } else if node_role == WorkRole::Unset || node_role == WorkRole::General {
        1
    } else {
        2
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkKind {
    Unset,
    Goal,
    Step,
    Task,
    Molecule,
}

impl WorkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unset => "unset",
            Self::Goal => "goal",
            Self::Step => "step",
            Self::Task => "task",
            Self::Molecule => "molecule",
        }
    }

    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "unset" => Some(Self::Unset),
            "goal" => Some(Self::Goal),
            "step" => Some(Self::Step),
            "task" => Some(Self::Task),
            "molecule" => Some(Self::Molecule),
            _ => None,
        }
    }
}

/// Why an edge orders two nodes.
///
/// `Hard`, `Needs`, `Pin` and `History` block: the child waits, and adding
/// one that would close a cycle is refused. `Advisory` is recorded and never
/// orders the nodes, so it never closes a cycle and never keeps a node out
/// of [`WorkGraph::ready_view`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    Hard,
    Needs,
    Pin,
    History,
    Advisory,
}

impl EdgeKind {
    /// Whether this edge makes the child wait.
    #[must_use]
    pub fn blocks(self) -> bool {
        !matches!(self, Self::Advisory)
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hard => "hard",
            Self::Needs => "needs",
            Self::Pin => "pin",
            Self::History => "history",
            Self::Advisory => "advisory",
        }
    }

    #[must_use]
    pub fn parse_str(s: &str) -> Option<Self> {
        match s {
            "hard" => Some(Self::Hard),
            "needs" => Some(Self::Needs),
            "pin" => Some(Self::Pin),
            "history" => Some(Self::History),
            "advisory" => Some(Self::Advisory),
            _ => None,
        }
    }
}

/// A call that could not be applied.
///
/// [`Fault::Cycle`] is the refusal for a blocking edge that would close a
/// cycle, and for a blocking cycle already stored. The command line exits
/// [`CYCLE_EXIT`] for it. Every other refusal is [`Fault::Msg`] and exits 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// `node` is on the cycle. For a refused link, it is the child that
    /// would have gained the edge.
    Cycle { node: WorkId },
    /// A refusal whose text is already the whole message.
    Msg(String),
}

/// Process status for [`Fault::Cycle`]. 1 is every other refusal, 2 is
/// arguments the command line could not read.
pub const CYCLE_EXIT: i32 = 3;

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cycle { node } => write!(f, "cycle involving {}", node.to_hex()),
            Self::Msg(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for Fault {}

#[derive(Debug, Clone)]
pub struct WorkNode {
    pub id: WorkId,
    pub kind: WorkKind,
    pub status: WorkStatus,
    pub role: WorkRole,
    pub assignee: WorkId,
    pub parent: WorkId,
    pub deps: Vec<WorkId>,
    /// Kind of each `deps` entry, in the same order. A missing slot is hard:
    /// a snapshot written before kinds has none.
    pub dep_kinds: Vec<EdgeKind>,
    pub cas_gen: u64,
    pub created_unix: u64,
    pub updated_unix: u64,
    pub finished_unix: u64,
    /// Sole open-content field (writer-owned length).
    pub summary: String,
    /// Kept out of the default list. Only legal on a terminal node.
    pub archived: bool,
    /// Estimated work weight / duration for weighted CPM and wave scheduling (default 1).
    pub weight: u64,
    /// Resource scopes touched by this node (e.g. `crates/foo`, `target:gpu`).
    pub resources: Vec<String>,
}

impl WorkNode {
    /// The kind of `deps[index]`. A slot that was not stored is hard.
    #[must_use]
    pub fn kind_at(&self, index: usize) -> EdgeKind {
        self.dep_kinds.get(index).copied().unwrap_or(EdgeKind::Hard)
    }

    /// Dependencies that order this node. Advisory edges are not among them.
    pub fn blocking(&self) -> impl Iterator<Item = WorkId> + '_ {
        self.deps
            .iter()
            .enumerate()
            .filter_map(|(i, id)| self.kind_at(i).blocks().then_some(*id))
    }
}

/// One operation, as the graph saw it in this process.
///
/// The ledger lives in memory only. `work.bin` does not store it, so a
/// command-line call starts with an empty ledger and its entries are gone
/// when it exits. It is the list of operations this process has applied.
#[derive(Debug, Clone)]
pub struct WorkLedgerEntry {
    pub seq: u64,
    pub ts_unix: u64,
    pub work_id: WorkId,
    pub actor: WorkId,
    /// Closed op tag (static str interned as &'static str in practice).
    pub op: &'static str,
}

/// The fields that [`WorkGraph::upsert`] sets on a node.
#[derive(Debug, Clone, Copy)]
pub struct WorkFields<'a> {
    /// What sort of work it is.
    pub kind: WorkKind,
    /// The status asked for. Readiness is still derived from the dependencies.
    pub status: WorkStatus,
    /// Who the work is for.
    pub role: WorkRole,
    /// The node this one hangs under, or zero.
    pub parent: WorkId,
    /// Who is asking, for the ledger.
    pub actor: WorkId,
    /// The one open text field.
    pub summary: &'a str,
}

#[derive(Debug, Default)]
pub struct WorkGraph {
    nodes: IdMap<WorkNode>,
    /// Reverse-dependency index: `parent -> [children]` for every edge
    /// `parent in child.deps` where `child` is currently in `nodes`.
    rev_deps: IdMap<Vec<WorkId>>,
    /// Active-claim occupancy index: `assignee -> [node ids]` for every node
    /// currently in `nodes` with status `Claimed` or `Running`.
    active_claims: IdMap<Vec<WorkId>>,
    ledger: VecDeque<WorkLedgerEntry>,
    next_seq: u64,
    mint_seq: u64,
    /// `pruned.log` in the directory the graph was loaded from.
    pruned_path: Option<PathBuf>,
    /// What that file holds, read on the first question about an id the
    /// graph does not hold, so a call that asks none never reads it.
    pruned_log: std::sync::OnceLock<String>,
    /// The finished nodes this graph dropped itself, oldest first.
    dropped: Vec<(WorkId, WorkStatus)>,
    /// Warnings from calls that ran. Not stored in `work.bin`.
    warnings: Vec<String>,
}

struct ReadyKey<'a> {
    depth: u32,
    updated_unix: u64,
    id: WorkId,
    node: &'a WorkNode,
}

struct HrrnKey<'a> {
    ratio: f64,
    depth: u32,
    updated_unix: u64,
    id: WorkId,
    node: &'a WorkNode,
}

struct BalancedKey<'a> {
    band: u32,
    tier: u8,
    depth: u32,
    disp: u64,
    updated_unix: u64,
    id: WorkId,
    node: &'a WorkNode,
}

/// Why a seat's work graph could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Absent {
    /// No directory at all: this seat has never had a graph here.
    NoDirectory(PathBuf),
    /// A path exists there, but it is not a directory.
    NotDirectory(PathBuf),
    /// A directory with no snapshot in it.
    NoSnapshot(PathBuf),
    /// A snapshot that could not be parsed, and the reason given.
    Unreadable(PathBuf, String),
}

impl std::fmt::Display for Absent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDirectory(dir) => write!(
                f,
                "no work graph at {}: the directory does not exist, so nothing has been claimed on this seat. \
                 Set CLAIMDAG_DIR, pass --dir, or run claimdag upsert --summary \"...\" to create it",
                dir.display()
            ),
            Self::NotDirectory(dir) => write!(
                f,
                "no work graph at {}: the path is not a directory. \
                 Set CLAIMDAG_DIR, pass --dir, or choose a directory for claimdag upsert --summary \"...\"",
                dir.display()
            ),
            Self::NoSnapshot(dir) => write!(
                f,
                "no work graph at {}: the directory holds no {}. \
                 Run claimdag upsert --summary \"...\" to create it",
                dir.display(),
                crate::snap::SNAP_BIN
            ),
            Self::Unreadable(dir, why) => write!(
                f,
                "the work graph at {} could not be read: {why}. No write saves over it: \
                 restore {} from a copy, or move it aside to start an empty graph",
                dir.display(),
                crate::snap::SNAP_BIN
            ),
        }
    }
}

impl std::error::Error for Absent {}

impl WorkGraph {
    pub fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// Mint a new work id (xxh3 family). Deterministic from seq + salt.
    pub fn mint_id(&mut self, kind: WorkKind, parent: WorkId, summary: &str) -> WorkId {
        self.mint_seq = self.mint_seq.saturating_add(1);
        let salt = Self::now().to_le_bytes();
        let role = match kind {
            WorkKind::Goal => "work-goal",
            WorkKind::Step => "work-step",
            WorkKind::Task => "work-task",
            WorkKind::Molecule => "work-molecule",
            WorkKind::Unset => "work",
        };
        mint_work_id(parent, WorkId::ZERO, role, summary, self.mint_seq, &salt)
    }

    pub fn get(&self, id: WorkId) -> Option<&WorkNode> {
        self.nodes.get(&id)
    }

    /// The status a node finished with before prune dropped it. `None` for a
    /// node the graph holds, never had, or pruned too long ago to remember.
    #[must_use]
    pub fn pruned(&self, id: WorkId) -> Option<WorkStatus> {
        if self.nodes.contains_key(&id) {
            return None;
        }
        if let Some((_, status)) = self.dropped.iter().rev().find(|(gone, _)| *gone == id) {
            return Some(*status);
        }
        let hex = id.to_hex();
        let log = self.pruned_log.get_or_init(|| {
            self.pruned_path
                .as_deref()
                .and_then(|path| std::fs::read_to_string(path).ok())
                .unwrap_or_default()
        });
        log.lines().rev().find_map(|line| {
            let (gone, status) = line.split_once(' ')?;
            (gone == hex)
                .then(|| WorkStatus::parse_str(status))?
                .filter(|s| s.is_terminal())
        })
    }

    pub fn list(&self) -> Vec<&WorkNode> {
        self.list_view(true, true)
    }

    /// Active nodes (not terminal, not archived), sorted by id.
    ///
    /// Scheduling walks this set. [`WorkGraph::list`] also sorts every
    /// finished node by timestamp, which a CPM pass would throw away.
    pub(crate) fn active_nodes(&self) -> Vec<&WorkNode> {
        let mut active: Vec<&WorkNode> = self
            .nodes
            .values()
            .filter(|n| !n.archived && !n.status.is_terminal())
            .collect();
        active.sort_unstable_by_key(|n| n.id);
        active
    }

    /// The live nodes, newest first. A flag adds the terminal nodes, and
    /// another the archived ones.
    pub fn list_view(&self, show_terminal: bool, show_archived: bool) -> Vec<&WorkNode> {
        let mut v: Vec<_> = self
            .nodes
            .values()
            .filter(|n| {
                if n.archived {
                    show_archived
                } else if n.status.is_terminal() {
                    show_terminal
                } else {
                    true
                }
            })
            .collect();
        v.sort_by(|a, b| b.updated_unix.cmp(&a.updated_unix).then(a.id.cmp(&b.id)));
        v
    }

    /// Record that a call ran which names a different holder, or nobody.
    fn note(&mut self, rule: &'static str, detail: String) {
        self.warnings.push(crate::label::line(rule, &detail));
    }

    /// Warnings recorded on this graph since it was loaded, oldest first.
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    fn push_ledger(&mut self, work_id: WorkId, actor: WorkId, op: &'static str) {
        self.next_seq = self.next_seq.saturating_add(1);
        self.ledger.push_back(WorkLedgerEntry {
            seq: self.next_seq,
            ts_unix: Self::now(),
            work_id,
            actor,
            op,
        });
        while self.ledger.len() > MAX_LEDGER {
            self.ledger.pop_front();
        }
    }

    fn remove_rev_dep(&mut self, parent: WorkId, child: WorkId) {
        let remove_key = if let Some(children) = self.rev_deps.get_mut(&parent) {
            if let Some(pos) = children.iter().position(|&c| c == child) {
                children.swap_remove(pos);
            }
            children.is_empty()
        } else {
            false
        };
        if remove_key {
            self.rev_deps.remove(&parent);
        }
    }

    fn add_active_claim(&mut self, assignee: WorkId, id: WorkId) {
        let held = self.active_claims.entry(assignee).or_default();
        if !held.contains(&id) {
            held.push(id);
        }
    }

    fn remove_active_claim(&mut self, assignee: WorkId, id: WorkId) {
        let remove_key = if let Some(held) = self.active_claims.get_mut(&assignee) {
            if let Some(pos) = held.iter().position(|&h| h == id) {
                held.swap_remove(pos);
            }
            held.is_empty()
        } else {
            false
        };
        if remove_key {
            self.active_claims.remove(&assignee);
        }
    }

    fn prune(&mut self) {
        if self.nodes.len() <= MAX_WORK_NODES {
            return;
        }
        let overflow = self.nodes.len() - MAX_WORK_NODES;
        let mut terminal: Vec<(WorkId, u8, u64)> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.status.is_terminal())
            .map(|(k, n)| {
                let archived_first = if n.archived { 0 } else { 1 };
                (*k, archived_first, n.finished_unix.max(n.updated_unix))
            })
            .collect();
        terminal.sort_by_key(|(_, arch, t)| (*arch, *t));
        for (id, _, _) in terminal.into_iter().take(overflow) {
            if let Some(gone) = self.nodes.remove(&id) {
                for dep in &gone.deps {
                    self.remove_rev_dep(*dep, id);
                }
                if matches!(gone.status, WorkStatus::Claimed | WorkStatus::Running) {
                    self.remove_active_claim(gone.assignee, id);
                }
                self.dropped.push((id, gone.status));
            }
        }
    }

    /// A parent edge that would close a cycle, and the command that does not.
    ///
    /// A zero parent does not clear a stored one, so the follow-up omits
    /// `--parent`: that is the write that leaves the chain as it is. Upsert
    /// also refuses a live claim and a terminal node, because the command
    /// line sends a status on every upsert, so those name release or reopen.
    fn parent_cycle(
        &self,
        id: WorkId,
        parent: WorkId,
        kind: WorkKind,
        status: WorkStatus,
    ) -> String {
        let id_hex = id.to_hex();
        let parent_hex = parent.to_hex();
        match self.nodes.get(&id) {
            Some(node)
                if matches!(node.status, WorkStatus::Claimed | WorkStatus::Running)
                    && !node.assignee.is_zero() =>
            {
                format!(
                    "upsert: parent cycle. node {id_hex} is held by {} since unix {} and would have parent {parent_hex}. claimdag release {id_hex} --actor {}",
                    node.assignee.to_hex(),
                    node.updated_unix,
                    node.assignee.to_hex()
                )
            }
            Some(node) if matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) => {
                format!(
                    "upsert: parent cycle. node {id_hex} would have parent {parent_hex}. claimdag release {id_hex} --force"
                )
            }
            Some(node) if node.status.is_terminal() => format!(
                "upsert: parent cycle. node {id_hex} would have parent {parent_hex}. claimdag reopen {id_hex}"
            ),
            Some(node) => format!(
                "upsert: parent cycle. node {id_hex} would have parent {parent_hex}. claimdag upsert --id {id_hex} --kind {} --status {}",
                node.kind.as_str(),
                node.status.as_str()
            ),
            None => format!(
                "upsert: parent cycle. node {id_hex} would have parent {parent_hex}. claimdag upsert --id {id_hex} --kind {} --status {}",
                kind.as_str(),
                status.as_str()
            ),
        }
    }

    /// Write `fields` on the node `id`, and make the node when the graph has
    /// none with that id. A zero `id` asks for a new one.
    pub fn upsert(&mut self, mut id: WorkId, fields: WorkFields<'_>) -> Result<WorkId, String> {
        let WorkFields {
            kind,
            status,
            role,
            parent,
            actor,
            summary,
        } = fields;
        if id.is_zero() {
            id = self.mint_id(kind, parent, summary);
        }
        // The parent chain is a forest: a parent edge is loop-checked as a
        // dependency edge is.
        if !parent.is_zero() && (parent == id || self.parent_reaches(parent, id)) {
            return Err(self.parent_cycle(id, parent, kind, status));
        }
        let now = Self::now();
        let entry = self.nodes.entry(id).or_insert_with(|| WorkNode {
            id,
            kind,
            status: WorkStatus::Todo,
            role,
            assignee: WorkId::ZERO,
            parent,
            deps: Vec::new(),
            dep_kinds: Vec::new(),
            // Start at 1 so wire expectedGen=0 means "ignore", not "assert gen 0".
            cas_gen: 1,
            created_unix: now,
            updated_unix: now,
            finished_unix: 0,
            summary: String::new(),
            archived: false,
            weight: 1,
            resources: Vec::new(),
        });
        if entry.status.is_terminal() {
            // Sticky terminal: reject reopen/status forge (client sees error).
            return Err(upsert_terminal(entry));
        }
        // A live claim is claim's to end, not upsert's. Demoting a Claimed node
        // to Todo leaves the assignee in place and lets a second agent claim
        // work the first is holding, with neither claim ever failing.
        let live = matches!(entry.status, WorkStatus::Claimed | WorkStatus::Running);
        if live && status != entry.status {
            return Err(upsert_claimed(entry));
        }
        // Lifecycle authority: claim/complete own moves into Claimed, Running
        // or a terminal status. Upsert writes metadata, and Todo, Ready or
        // Blocked when the node is not held. Repeating the status a held
        // node already has is not a new status: a summary or role edit has
        // to land while the holder still has the node.
        match status {
            WorkStatus::Todo | WorkStatus::Ready | WorkStatus::Blocked => {
                if !live {
                    entry.status = status;
                }
            }
            WorkStatus::Claimed | WorkStatus::Running if status == entry.status => {}
            WorkStatus::Claimed
            | WorkStatus::Running
            | WorkStatus::Done
            | WorkStatus::Failed
            | WorkStatus::Cancelled => {
                return Err(upsert_lifecycle(entry, status));
            }
        }
        if kind != WorkKind::Unset {
            entry.kind = kind;
        }
        if role != WorkRole::Unset {
            entry.role = role;
        }
        if !parent.is_zero() {
            entry.parent = parent;
        }
        if !summary.is_empty() {
            entry.summary = summary.to_string();
        }
        entry.updated_unix = now;
        let wid = entry.id;
        // Readiness is derived, never asserted: the dependencies decide.
        self.recompute_ready(wid);
        self.push_ledger(wid, actor, "upsert");
        self.prune();
        Ok(wid)
    }

    /// Create or update a node, optionally setting scheduling `weight` (>= 1)
    /// and/or `resources` scopes. Passing `None` leaves an existing node's
    /// stored value unchanged (and uses defaults `weight = 1`, `resources = []`
    /// for a new node).
    pub fn upsert_with_schedule(
        &mut self,
        id: WorkId,
        fields: WorkFields<'_>,
        weight: Option<u64>,
        resources: Option<Vec<String>>,
    ) -> Result<WorkId, String> {
        if weight == Some(0) {
            return Err("upsert: weight must be at least 1".into());
        }
        let wid = self.upsert(id, fields)?;
        if weight.is_some() || resources.is_some() {
            if let Some(node) = self.nodes.get_mut(&wid) {
                if let Some(w) = weight {
                    node.weight = w;
                }
                if let Some(res) = resources {
                    node.resources = normalize_resources(res);
                }
            }
        }
        Ok(wid)
    }

    /// Set the work weight / duration estimate for a non-terminal node.
    /// Weight must be at least 1.
    pub fn set_weight(&mut self, id: WorkId, weight: u64, actor: WorkId) -> Result<(), String> {
        if id.is_zero() {
            return Err("set-weight: zero id".into());
        }
        if weight == 0 {
            return Err("set-weight: weight must be at least 1".into());
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("set-weight", id))?;
        if node.status.is_terminal() {
            return Err(format!(
                "set-weight: node is terminal. node {} is {}. claimdag reopen {}",
                id.to_hex(),
                node.status.as_str(),
                id.to_hex()
            ));
        }
        node.weight = weight;
        node.updated_unix = Self::now();
        self.push_ledger(id, actor, "set-weight");
        Ok(())
    }

    /// Replace the resource scopes declared on a non-terminal node.
    pub fn set_resources(
        &mut self,
        id: WorkId,
        resources: Vec<String>,
        actor: WorkId,
    ) -> Result<(), String> {
        if id.is_zero() {
            return Err("set-resources: zero id".into());
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("set-resources", id))?;
        if node.status.is_terminal() {
            return Err(format!(
                "set-resources: node is terminal. node {} is {}. claimdag reopen {}",
                id.to_hex(),
                node.status.as_str(),
                id.to_hex()
            ));
        }
        node.resources = normalize_resources(resources);
        node.updated_unix = Self::now();
        self.push_ledger(id, actor, "set-resources");
        Ok(())
    }

    /// Record a hard edge: `parent` finishes before `child`.
    ///
    /// The call shape from before kinds. [`WorkGraph::link_edge`] takes the kind.
    pub fn link_dep(&mut self, parent: WorkId, child: WorkId, actor: WorkId) -> Result<(), String> {
        self.link_edge(parent, child, EdgeKind::Hard, actor)
            .map_err(|err| err.to_string())
    }

    /// Record an edge of `kind` from `parent` to `child`.
    ///
    /// A blocking kind that would close a cycle is [`Fault::Cycle`] and the
    /// graph is left as it was. An advisory edge is stored and does not
    /// order anything, so it is never a cycle.
    pub fn link_edge(
        &mut self,
        parent: WorkId,
        child: WorkId,
        kind: EdgeKind,
        actor: WorkId,
    ) -> Result<(), Fault> {
        if parent.is_zero() || child.is_zero() {
            return Err(Fault::Msg("link: zero id".into()));
        }
        if parent == child {
            return Err(Fault::Msg("link: self-dep".into()));
        }
        if !self.nodes.contains_key(&parent) {
            return Err(Fault::Msg(missing_endpoint("link", "parent", parent)));
        }
        if !self.nodes.contains_key(&child) {
            return Err(Fault::Msg(missing_endpoint("link", "child", child)));
        }
        // Checked before the write, including a repeat of an edge that is
        // already there: a blocking walk that already reaches the child is
        // the same refusal as a new edge would be.
        if kind.blocks() && self.would_cycle(parent, child) {
            return Err(Fault::Cycle { node: child });
        }
        let mut added_dep = false;
        {
            let node = self.nodes.get_mut(&child).expect("child present");
            if let Some(at) = node.deps.iter().position(|dep| *dep == parent) {
                if node.kind_at(at) != kind {
                    if at < node.dep_kinds.len() {
                        node.dep_kinds[at] = kind;
                    } else {
                        node.dep_kinds.resize(at, EdgeKind::Hard);
                        node.dep_kinds.push(kind);
                    }
                    node.updated_unix = Self::now();
                }
            } else {
                node.deps.push(parent);
                node.dep_kinds.resize(node.deps.len() - 1, EdgeKind::Hard);
                node.dep_kinds.push(kind);
                node.updated_unix = Self::now();
                added_dep = true;
            }
        }
        if added_dep {
            self.rev_deps.entry(parent).or_default().push(child);
        }
        self.recompute_ready(child);
        self.push_ledger(child, actor, "link");
        Ok(())
    }

    /// Drop an edge. A missing edge is Ok.
    pub fn unlink_dep(
        &mut self,
        parent: WorkId,
        child: WorkId,
        actor: WorkId,
    ) -> Result<(), String> {
        if parent.is_zero() || child.is_zero() {
            return Err("unlink: zero id".into());
        }
        let mut removed_dep = false;
        {
            let node = self
                .nodes
                .get_mut(&child)
                .ok_or_else(|| missing_endpoint("unlink", "child", child))?;
            if let Some(at) = node.deps.iter().position(|dep| *dep == parent) {
                node.deps.remove(at);
                if at < node.dep_kinds.len() {
                    node.dep_kinds.remove(at);
                }
                node.updated_unix = Self::now();
                removed_dep = !node.deps.contains(&parent);
            }
        }
        if removed_dep {
            self.remove_rev_dep(parent, child);
        }
        self.recompute_ready(child);
        self.push_ledger(child, actor, "unlink");
        Ok(())
    }

    fn would_cycle(&self, parent: WorkId, child: WorkId) -> bool {
        let mut stack = vec![parent];
        let mut seen = IdSet::default();
        while let Some(id) = stack.pop() {
            if id == child {
                return true;
            }
            if !seen.insert(id) {
                continue;
            }
            if let Some(n) = self.nodes.get(&id) {
                stack.extend(n.blocking());
            }
        }
        false
    }

    /// Whether walking up from `from` reaches `target`; bounded by a visited set.
    fn parent_reaches(&self, from: WorkId, target: WorkId) -> bool {
        let mut at = from;
        let mut seen = IdSet::default();
        while !at.is_zero() {
            if at == target {
                return true;
            }
            if !seen.insert(at) {
                return false;
            }
            let Some(node) = self.nodes.get(&at) else {
                return false;
            };
            at = node.parent;
        }
        false
    }

    /// Dense `0..N` CSR + iterative DFS critical-depth computation.
    /// Returns `(nodes_vec, depths)` indexed identically in `0..N`, avoiding
    /// per-node `Vec` allocations, SipHash lookups, and recursion.
    fn critical_depth_indexed(&self) -> (Vec<&WorkNode>, Vec<u32>) {
        let n = self.nodes.len();
        if n == 0 {
            return (Vec::new(), Vec::new());
        }
        let mut nodes_vec: Vec<&WorkNode> = Vec::with_capacity(n);
        let mut idx_map: IdMap<u32> = HashMap::with_capacity_and_hasher(n, WorkIdBuildHasher);
        for (i, (&id, node)) in self.nodes.iter().enumerate() {
            nodes_vec.push(node);
            idx_map.insert(id, i as u32);
        }

        // Pass 1: count outgoing reverse edges (dep -> unfinished child) per node.
        let mut out_deg = vec![0u32; n];
        let mut total_edges = 0usize;
        for node in &nodes_vec {
            if node.archived || node.status.is_terminal() {
                continue;
            }
            for dep in node.blocking() {
                if let Some(&p) = idx_map.get(&dep) {
                    out_deg[p as usize] += 1;
                    total_edges += 1;
                }
            }
        }

        // Prefix sum into CSR offsets.
        let mut offsets = vec![0u32; n + 1];
        for i in 0..n {
            offsets[i + 1] = offsets[i] + out_deg[i];
        }

        // Pass 2: scatter reverse edges into contiguous CSR array.
        let mut edges = vec![0u32; total_edges];
        let mut cursor = offsets[..n].to_vec();
        for (child_idx, node) in nodes_vec.iter().enumerate() {
            if node.archived || node.status.is_terminal() {
                continue;
            }
            for dep in node.blocking() {
                if let Some(&p) = idx_map.get(&dep) {
                    let pos = cursor[p as usize] as usize;
                    edges[pos] = child_idx as u32;
                    cursor[p as usize] = (pos + 1) as u32;
                }
            }
        }

        // Iterative post-order DFS with O(1) cycle guard (0=unvisited, 1=visiting, 2=done).
        let mut depths = vec![0u32; n];
        let mut state = vec![0u8; n];
        let mut stack: Vec<(u32, u32, u32)> = Vec::new();
        for root in 0..n {
            if state[root] != 0 {
                continue;
            }
            state[root] = 1;
            stack.push((root as u32, offsets[root], 0));
            while let Some((u, edge_pos, best)) = stack.last_mut() {
                let u_idx = *u as usize;
                let end = offsets[u_idx + 1];
                if *edge_pos < end {
                    let v = edges[*edge_pos as usize];
                    *edge_pos += 1;
                    match state[v as usize] {
                        2 => {
                            let cand = 1 + depths[v as usize];
                            if cand > *best {
                                *best = cand;
                            }
                        }
                        1 => {
                            // Cycle in a corrupt file returns 0 for the child, so 1 + 0 = 1.
                            if 1 > *best {
                                *best = 1;
                            }
                        }
                        _ => {
                            state[v as usize] = 1;
                            stack.push((v, offsets[v as usize], 0));
                        }
                    }
                } else {
                    let final_depth = *best;
                    let finished_u = u_idx;
                    stack.pop();
                    depths[finished_u] = final_depth;
                    state[finished_u] = 2;
                    if let Some(parent) = stack.last_mut() {
                        let cand = 1 + final_depth;
                        if cand > parent.2 {
                            parent.2 = cand;
                        }
                    }
                }
            }
        }

        (nodes_vec, depths)
    }

    /// The longest chain of unfinished work below each node, unit cost: the
    /// list-scheduling priority (Hu, doi:10.1287/opre.9.6.841; Graham,
    /// doi:10.1137/0117039). Finished and archived nodes count for nothing.
    #[must_use]
    pub fn critical_depth(&self) -> HashMap<WorkId, u32> {
        let (nodes_vec, depths) = self.critical_depth_indexed();
        let mut out = HashMap::with_capacity(nodes_vec.len());
        for (node, d) in nodes_vec.into_iter().zip(depths) {
            out.insert(node.id, d);
        }
        out
    }

    /// Critical depth (longest chain of unfinished, unarchived work waiting
    /// below `id`), the same number as
    /// `self.critical_depth().get(&id).copied().unwrap_or(0)`.
    ///
    /// One CSR pass over the whole graph. A per-node walk that re-scans each
    /// child's dependency list is quadratic on a dense graph, and a list of
    /// rows would pay it once per row.
    #[must_use]
    pub fn critical_depth_of(&self, id: WorkId) -> u32 {
        if !self.nodes.contains_key(&id) {
            return 0;
        }
        let (nodes_vec, depths) = self.critical_depth_indexed();
        nodes_vec
            .iter()
            .zip(depths)
            .find(|(node, _)| node.id == id)
            .map(|(_, depth)| depth)
            .unwrap_or(0)
    }

    fn ready_view_keyed(&self) -> Vec<ReadyKey<'_>> {
        let (nodes_vec, depths) = self.critical_depth_indexed();
        let mut keyed: Vec<ReadyKey<'_>> = Vec::new();
        for (node, depth) in nodes_vec.into_iter().zip(depths) {
            if !node.archived
                && matches!(node.status, WorkStatus::Ready | WorkStatus::Todo)
                && self.deps_satisfied(node)
            {
                keyed.push(ReadyKey {
                    depth,
                    updated_unix: node.updated_unix,
                    id: node.id,
                    node,
                });
            }
        }
        keyed.sort_unstable_by(|a, b| {
            b.depth
                .cmp(&a.depth)
                .then_with(|| b.updated_unix.cmp(&a.updated_unix))
                .then_with(|| a.id.cmp(&b.id))
        });
        keyed
    }

    /// The nodes a seat may take right now: unblocked and unfinished, the
    /// predicate `claim` enforces. Deepest chain first, then most recently
    /// touched, then id.
    #[must_use]
    pub fn ready_view(&self) -> Vec<&WorkNode> {
        self.ready_view_keyed()
            .into_iter()
            .map(|k| k.node)
            .collect()
    }

    /// Like [`WorkGraph::ready_view`], returning each ready node paired with
    /// its critical depth from the same single pass.
    #[must_use]
    pub fn ready_view_with_depths(&self) -> Vec<(&WorkNode, u32)> {
        self.ready_view_keyed()
            .into_iter()
            .map(|k| (k.node, k.depth))
            .collect()
    }

    fn ready_view_hrrn_keyed(&self, aging_secs: u64) -> Vec<HrrnKey<'_>> {
        let now = Self::now();
        let aging = aging_secs.max(1) as f64;
        let (nodes_vec, depths) = self.critical_depth_indexed();
        let mut keyed: Vec<HrrnKey<'_>> = Vec::new();
        for (node, depth) in nodes_vec.into_iter().zip(depths) {
            if !node.archived
                && matches!(node.status, WorkStatus::Ready | WorkStatus::Todo)
                && self.deps_satisfied(node)
            {
                let wait = now.saturating_sub(node.updated_unix) as f64;
                let ratio = (1.0 + wait / aging) * (1.0 + f64::from(depth));
                keyed.push(HrrnKey {
                    ratio,
                    depth,
                    updated_unix: node.updated_unix,
                    id: node.id,
                    node,
                });
            }
        }
        keyed.sort_unstable_by(|a, b| {
            b.ratio
                .total_cmp(&a.ratio)
                .then_with(|| b.depth.cmp(&a.depth))
                .then_with(|| a.updated_unix.cmp(&b.updated_unix))
                .then_with(|| a.id.cmp(&b.id))
        });
        keyed
    }

    /// Anti-starvation ready queue using Highest Response Ratio Next (HRRN):
    /// priority `score = (1.0 + wait_secs / aging_secs) * (1.0 + critical_depth)`.
    ///
    /// Preserves critical-path urgency when work is fresh while guaranteeing
    /// that long-waiting shallow nodes eventually overtake newly arriving deep
    /// chains and never starve.
    #[must_use]
    pub fn ready_view_hrrn(&self, aging_secs: u64) -> Vec<&WorkNode> {
        self.ready_view_hrrn_keyed(aging_secs)
            .into_iter()
            .map(|k| k.node)
            .collect()
    }

    /// Like [`WorkGraph::ready_view_hrrn`], returning each ready node paired
    /// with its critical depth from the same single pass.
    #[must_use]
    pub fn ready_view_hrrn_with_depths(&self, aging_secs: u64) -> Vec<(&WorkNode, u32)> {
        self.ready_view_hrrn_keyed(aging_secs)
            .into_iter()
            .map(|k| (k.node, k.depth))
            .collect()
    }

    fn ready_view_balanced_keyed(
        &self,
        role: WorkRole,
        assignee: WorkId,
        slack: usize,
    ) -> Vec<BalancedKey<'_>> {
        let (nodes_vec, depths) = self.critical_depth_indexed();
        let mut open: Vec<(u32, &WorkNode)> = Vec::new();
        let mut max_depth = 0u32;
        for (node, d) in nodes_vec.into_iter().zip(depths) {
            if !node.archived
                && matches!(node.status, WorkStatus::Ready | WorkStatus::Todo)
                && self.deps_satisfied(node)
            {
                if d > max_depth {
                    max_depth = d;
                }
                open.push((d, node));
            }
        }

        if open.is_empty() {
            return Vec::new();
        }

        let slack_u32 = u32::try_from(slack).unwrap_or(u32::MAX);
        let seed = if assignee.is_zero() {
            0x9e3779b97f4a7c15
        } else {
            assignee.hi ^ assignee.lo.rotate_left(17)
        };

        // Schwartzian transform: compute band, tier, and dispersion hash once per node.
        let mut keyed: Vec<BalancedKey<'_>> = open
            .into_iter()
            .map(|(depth, node)| {
                let d_slack = depth.saturating_add(slack_u32);
                let band = if d_slack >= max_depth {
                    0
                } else {
                    max_depth.saturating_sub(d_slack)
                };
                let tier = role_affinity_tier(node.role, role);
                let disp = xxh3_64_with_seed(&node.id.to_be_bytes(), seed);
                BalancedKey {
                    band,
                    tier,
                    depth,
                    disp,
                    updated_unix: node.updated_unix,
                    id: node.id,
                    node,
                }
            })
            .collect();

        keyed.sort_unstable_by(|a, b| {
            a.band
                .cmp(&b.band)
                .then_with(|| a.tier.cmp(&b.tier))
                .then_with(|| b.depth.cmp(&a.depth))
                .then_with(|| a.disp.cmp(&b.disp))
                .then_with(|| a.updated_unix.cmp(&b.updated_unix))
                .then_with(|| a.id.cmp(&b.id))
        });

        keyed
    }

    /// Ready nodes ordered by balanced suitability for `(role, assignee)`:
    /// 1. Critical depth slack bands: candidates within `slack` of the maximum
    ///    critical depth form Band 0, preserving critical-path progress.
    /// 2. Role affinity: exact match (tier 0) before general/unset (tier 1)
    ///    before mismatched specialization (tier 2).
    /// 3. Worker dispersion / Power-of-Two choices: pseudo-random hash ranking
    ///    seeded by worker identity so concurrent workers naturally inspect
    ///    distinct candidates without central lock contention.
    /// 4. Starvation prevention: older ready nodes (`updated_unix`) are prioritized.
    /// 5. Deterministic tie-break by node id.
    #[must_use]
    pub fn ready_view_balanced(
        &self,
        role: WorkRole,
        assignee: WorkId,
        slack: usize,
    ) -> Vec<&WorkNode> {
        self.ready_view_balanced_keyed(role, assignee, slack)
            .into_iter()
            .map(|k| k.node)
            .collect()
    }

    /// Like [`WorkGraph::ready_view_balanced`], returning each ready node
    /// paired with its critical depth from the same single pass.
    #[must_use]
    pub fn ready_view_balanced_with_depths(
        &self,
        role: WorkRole,
        assignee: WorkId,
        slack: usize,
    ) -> Vec<(&WorkNode, u32)> {
        self.ready_view_balanced_keyed(role, assignee, slack)
            .into_iter()
            .map(|k| (k.node, k.depth))
            .collect()
    }

    /// Pick the single best candidate ready node for `(role, assignee)` using
    /// Mitzenmacher's Power of Two Random Choices over the top critical-slack
    /// candidate pool.
    #[must_use]
    pub fn select_balanced_ready(
        &self,
        role: WorkRole,
        assignee: WorkId,
        slack: usize,
    ) -> Option<&WorkNode> {
        let (nodes_vec, depths) = self.critical_depth_indexed();
        let mut open: Vec<(u32, &WorkNode)> = Vec::new();
        let mut max_depth = 0u32;
        for (node, d) in nodes_vec.into_iter().zip(depths) {
            if !node.archived
                && matches!(node.status, WorkStatus::Ready | WorkStatus::Todo)
                && self.deps_satisfied(node)
            {
                if d > max_depth {
                    max_depth = d;
                }
                open.push((d, node));
            }
        }

        if open.is_empty() {
            return None;
        }

        let slack_u32 = u32::try_from(slack).unwrap_or(u32::MAX);

        let mut min_tier = u8::MAX;
        let mut band_0: Vec<(u32, u8, &WorkNode)> = Vec::new();
        for (d, n) in open {
            if d.saturating_add(slack_u32) >= max_depth {
                let tier = role_affinity_tier(n.role, role);
                if tier < min_tier {
                    min_tier = tier;
                }
                band_0.push((d, tier, n));
            }
        }

        if band_0.is_empty() {
            return None;
        }

        // Sorted because `nodes` is a HashMap, whose order differs in every
        // process: the probes below index into this list, and the same
        // worker on the same graph has to land on the same two nodes.
        let mut candidates: Vec<(u32, &WorkNode)> = band_0
            .into_iter()
            .filter(|&(_, tier, _)| tier == min_tier)
            .map(|(d, _, n)| (d, n))
            .collect();
        candidates.sort_unstable_by_key(|(_, n)| n.id);

        if candidates.len() == 1 {
            return Some(candidates[0].1);
        }

        let n = candidates.len();
        let ((d1, c1), (d2, c2)) = if assignee.is_zero() {
            (candidates[0], candidates[1])
        } else {
            let seed1 = assignee.hi ^ 0x9e3779b97f4a7c15;
            let seed2 = assignee.lo ^ 0x517cc1b727220a95;
            let h1 = xxh3_64_with_seed(&assignee.to_be_bytes(), seed1) as usize;
            let h2 = xxh3_64_with_seed(&assignee.to_be_bytes(), seed2) as usize;
            let idx1 = h1 % n;
            let mut idx2 = h2 % n;
            if idx2 == idx1 {
                idx2 = (idx1 + 1) % n;
            }
            (candidates[idx1], candidates[idx2])
        };

        let c1_is_better = d1
            .cmp(&d2)
            .then_with(|| c2.updated_unix.cmp(&c1.updated_unix))
            .then_with(|| c1.id.cmp(&c2.id))
            .is_gt();

        if c1_is_better {
            Some(c1)
        } else {
            Some(c2)
        }
    }

    fn deps_satisfied(&self, node: &WorkNode) -> bool {
        // Advisory edges are recorded and do not keep the node out of ready.
        node.blocking().all(|d| {
            self.nodes
                .get(&d)
                .map(|p| p.status == WorkStatus::Done)
                .unwrap_or(false)
        })
    }

    /// The dependencies in `deps` that are not done, as `HEX (status)`, in
    /// the order given. A dependency missing from the graph reads `missing`.
    fn unfinished_deps(&self, deps: &[WorkId]) -> Vec<String> {
        deps.iter()
            .filter_map(|d| match self.nodes.get(d) {
                Some(p) if p.status == WorkStatus::Done => None,
                Some(p) => Some(format!("{} ({})", d.to_hex(), p.status.as_str())),
                None => Some(format!("{} (missing)", d.to_hex())),
            })
            .collect()
    }

    fn recompute_ready(&mut self, id: WorkId) {
        let ready = {
            let Some(n) = self.nodes.get(&id) else {
                return;
            };
            matches!(
                n.status,
                WorkStatus::Todo | WorkStatus::Blocked | WorkStatus::Ready
            ) && self.deps_satisfied(n)
        };
        if let Some(n) = self.nodes.get_mut(&id) {
            if ready && matches!(n.status, WorkStatus::Todo | WorkStatus::Blocked) {
                n.status = WorkStatus::Ready;
                n.updated_unix = Self::now();
            } else if !ready && n.status == WorkStatus::Ready {
                n.status = WorkStatus::Todo;
                n.updated_unix = Self::now();
            }
        }
    }

    fn promote_dependents(&mut self, done_id: WorkId) {
        let Some(children) = self.rev_deps.get(&done_id).cloned() else {
            return;
        };
        for c in children {
            self.recompute_ready(c);
        }
    }

    pub fn claim(
        &mut self,
        id: WorkId,
        assignee: WorkId,
        expected_gen: Option<u64>,
    ) -> Result<u64, String> {
        if id.is_zero() {
            return Err("claim: zero id".into());
        }
        if assignee.is_zero() {
            return Err("claim: zero assignee".into());
        }
        if let Some(was) = self.pruned(id) {
            return Err(format!("claim: status {}, pruned", was.as_str()));
        }
        let deps: Vec<WorkId> = {
            let node = self.nodes.get(&id).ok_or_else(|| unknown_id("claim", id))?;
            if let Some(g) = expected_gen {
                if node.cas_gen != g {
                    return Err(claim_gen_mismatch(node));
                }
            }
            if matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
                return Err(claim_held(node));
            }
            if !matches!(node.status, WorkStatus::Ready | WorkStatus::Todo) {
                return Err(format!("claim: status {}", node.status.as_str()));
            }
            node.blocking().collect()
        };
        // The same predicate as `deps_satisfied`: done counts, anything else,
        // including a dependency no longer in the graph, does not.
        let open = self.unfinished_deps(&deps);
        if !open.is_empty() {
            return Err(format!("claim: deps unsatisfied {}", open.join(" ")));
        }
        // Occupancy is a graph predicate: one Claimed|Running node per assignee.
        // Same mutex as the gen bump (caller holds work.lock()). Skip `id`.
        if let Some(held) = self.active_claims.get(&assignee) {
            let busy: Vec<WorkId> = held.iter().copied().filter(|&h| h != id).collect();
            if !busy.is_empty() {
                return Err(assignee_busy(assignee, busy));
            }
        }
        let now = Self::now();
        let cas_gen = {
            let node = self.nodes.get_mut(&id).unwrap();
            node.status = WorkStatus::Claimed;
            node.assignee = assignee;
            node.cas_gen = node.cas_gen.saturating_add(1);
            node.updated_unix = now;
            node.cas_gen
        };
        self.add_active_claim(assignee, id);
        self.push_ledger(id, assignee, "claim");
        Ok(cas_gen)
    }

    /// Atomically find and claim the best ready work node for `assignee` matching
    /// `role` within critical path `slack`.
    ///
    /// Avoids CAS stampedes and two-phase check-then-act race conditions by
    /// combining candidate selection and state transition into one atomic step
    /// under the graph lock.
    pub fn claim_next(
        &mut self,
        assignee: WorkId,
        role: WorkRole,
        slack: usize,
    ) -> Result<(WorkId, u64), String> {
        if assignee.is_zero() {
            return Err("claim: zero assignee".into());
        }

        // Occupancy guard: one live claim per assignee
        if let Some(held) = self
            .active_claims
            .get(&assignee)
            .filter(|held| !held.is_empty())
        {
            return Err(assignee_busy(assignee, held.clone()));
        }

        let winner_id = {
            let candidate = self
                .select_balanced_ready(role, assignee, slack)
                .ok_or_else(|| "claim-next: no ready work".to_string())?;
            candidate.id
        };

        let now = Self::now();
        let cas_gen = {
            let node = self.nodes.get_mut(&winner_id).unwrap();
            node.status = WorkStatus::Claimed;
            node.assignee = assignee;
            node.cas_gen = node.cas_gen.saturating_add(1);
            node.updated_unix = now;
            node.cas_gen
        };
        self.add_active_claim(assignee, winner_id);
        self.push_ledger(winner_id, assignee, "claim");
        Ok((winner_id, cas_gen))
    }

    /// Return every claim quiet for longer than `lease_secs` to `Ready`,
    /// bumping the generation so a holder that wakes later is fenced.
    /// Returns the nodes handed back, oldest first.
    pub fn reclaim(&mut self, lease_secs: u64) -> Vec<WorkId> {
        let now = Self::now();
        let mut stale: Vec<(u64, WorkId)> = self
            .active_claims
            .values()
            .flatten()
            .filter_map(|id| self.nodes.get(id))
            .filter(|n| now.saturating_sub(n.updated_unix) >= lease_secs)
            .map(|n| (n.updated_unix, n.id))
            .collect();
        stale.sort_unstable();
        let mut handed = Vec::with_capacity(stale.len());
        for (_, id) in stale {
            let holder = {
                let Some(node) = self.nodes.get_mut(&id) else {
                    continue;
                };
                let holder = node.assignee;
                node.status = WorkStatus::Ready;
                node.assignee = WorkId::ZERO;
                node.cas_gen = node.cas_gen.saturating_add(1);
                node.updated_unix = now;
                holder
            };
            self.remove_active_claim(holder, id);
            // A dependency reopened while this claim was held is not done.
            // Ready is the status only when the deps still are.
            self.recompute_ready(id);
            // The ledger records the holder that lost it rather than a
            // reclaiming actor, because there is no actor: the lease ran out.
            self.push_ledger(id, holder, "reclaim");
            handed.push(id);
        }
        handed
    }

    /// Hand one claim back on purpose. The node returns to `ready`, the
    /// assignee clears, and the generation moves, exactly as a reclaim does:
    /// the holder chose to stop before the lease ran out. A zero actor still
    /// hands it back and records `no-actor`. A different actor still hands it
    /// back and records `not-assignee`.
    /// [`WorkGraph::release_forced`] is the explicit way to hand back a claim
    /// for nobody without that warning.
    ///
    /// A node prune dropped after it finished is held by nobody already, so
    /// releasing it succeeds, changes nothing, and answers generation 0;
    /// [`WorkGraph::pruned`] says which status it finished with.
    pub fn release(&mut self, id: WorkId, actor: WorkId) -> Result<u64, String> {
        let nobody = actor.is_zero();
        let (generation, holder) = self.release_as(id, actor, nobody)?;
        if nobody {
            self.note(
                "no-actor",
                format!("release {} holder {}", id.to_hex(), holder.to_hex()),
            );
        }
        Ok(generation)
    }

    /// Hand a claim back whoever holds it. The ledger records the op as
    /// `release-forced`. Returns the new generation and the holder it was
    /// taken from, so the caller can log both.
    pub fn release_forced(&mut self, id: WorkId) -> Result<(u64, WorkId), String> {
        self.release_as(id, WorkId::ZERO, true)
    }

    fn release_as(
        &mut self,
        id: WorkId,
        actor: WorkId,
        forced: bool,
    ) -> Result<(u64, WorkId), String> {
        if self.pruned(id).is_some() {
            return Ok((0, WorkId::ZERO));
        }
        let mismatch = {
            let node = self
                .nodes
                .get(&id)
                .ok_or_else(|| unknown_id("release", id))?;
            if !matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
                return Err(format!("release: status {}", node.status.as_str()));
            }
            (!forced && !node.assignee.is_zero() && node.assignee != actor)
                .then(|| mismatch_detail("release", node, actor))
        };
        if let Some(detail) = mismatch {
            self.note("not-assignee", detail);
        }
        let (generation, holder) = {
            let node = self
                .nodes
                .get_mut(&id)
                .ok_or_else(|| unknown_id("release", id))?;
            let holder = node.assignee;
            node.status = WorkStatus::Ready;
            node.assignee = WorkId::ZERO;
            node.cas_gen = node.cas_gen.saturating_add(1);
            node.updated_unix = Self::now();
            (node.cas_gen, holder)
        };
        self.remove_active_claim(holder, id);
        self.recompute_ready(id);
        let op = if forced { "release-forced" } else { "release" };
        self.push_ledger(id, holder, op);
        Ok((generation, holder))
    }

    /// Bring a terminal node back to `ready`, generation moved, so work on
    /// the same tracker id can be taken again: a new sitting on old work.
    /// The snapshot keeps no history of operations, so nothing on disk
    /// records the earlier completion; see [`WorkLedgerEntry`].
    pub fn reopen(&mut self, id: WorkId, actor: WorkId) -> Result<u64, String> {
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("reopen", id))?;
        if !node.status.is_terminal() {
            return Err(format!(
                "reopen: status {} is not terminal",
                node.status.as_str()
            ));
        }
        node.status = WorkStatus::Ready;
        node.assignee = WorkId::ZERO;
        node.archived = false;
        node.finished_unix = 0;
        node.cas_gen = node.cas_gen.saturating_add(1);
        node.updated_unix = Self::now();
        let generation = node.cas_gen;
        // The node is not done anymore. A child that became ready only
        // because it was must go back to todo, and this node itself is ready
        // only when its own deps are still done.
        self.recompute_ready(id);
        self.recompute_children(id);
        self.push_ledger(id, actor, "reopen");
        Ok(generation)
    }

    fn recompute_children(&mut self, id: WorkId) {
        let Some(children) = self.rev_deps.get(&id).cloned() else {
            return;
        };
        for child in children {
            self.recompute_ready(child);
        }
    }

    /// Move the lease forward. The generation stays: a renewal keeps the same
    /// owner.
    pub fn renew(&mut self, id: WorkId, actor: WorkId) -> Result<u64, String> {
        let mismatch = {
            let node = self.nodes.get(&id).ok_or_else(|| unknown_id("renew", id))?;
            if !matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
                return Err(format!("renew: status {}", node.status.as_str()));
            }
            // A zero actor is the command line's default and moves the lease
            // without a warning. A named actor who is not the holder still
            // moves it, and the warning names both.
            (!node.assignee.is_zero() && !actor.is_zero() && node.assignee != actor)
                .then(|| mismatch_detail("renew", node, actor))
        };
        if let Some(detail) = mismatch {
            self.note("not-assignee", detail);
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("renew", id))?;
        node.updated_unix = Self::now();
        Ok(node.cas_gen)
    }

    /// Strict Kleppmann-fenced lease heartbeat: refuses unless `actor` is
    /// non-zero, matches the current holder, `expected_gen` matches the stored
    /// `cas_gen`, and the node is `Claimed` or `Running`.
    ///
    /// Unlike [`Self::renew`], a stale or mismatched worker is strictly
    /// refused and cannot extend another holder's lease.
    pub fn heartbeat(
        &mut self,
        id: WorkId,
        actor: WorkId,
        expected_gen: u64,
    ) -> Result<u64, String> {
        if id.is_zero() {
            return Err("heartbeat: zero id".into());
        }
        if actor.is_zero() {
            return Err("heartbeat: actor is required".into());
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("heartbeat", id))?;
        if !matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
            return Err(format!("heartbeat: status {}", node.status.as_str()));
        }
        if node.assignee != actor {
            return Err(format!(
                "heartbeat: holder mismatch. node {} is held by {}, not {}",
                node.id.to_hex(),
                node.assignee.to_hex(),
                actor.to_hex()
            ));
        }
        if node.cas_gen != expected_gen {
            return Err(format!(
                "heartbeat: gen mismatch. node {} is generation {}, got {}",
                node.id.to_hex(),
                node.cas_gen,
                expected_gen
            ));
        }
        node.updated_unix = Self::now();
        let gen_val = node.cas_gen;
        self.push_ledger(id, actor, "heartbeat");
        Ok(gen_val)
    }

    /// Live lease diagnostics for every currently `Claimed` or `Running` node,
    /// sorted by elapsed quiet time descending (most urgent / stale first).
    #[must_use]
    pub fn lease_diagnostics(&self, lease_secs: u64) -> Vec<crate::cpm::LeaseStatus> {
        let now = Self::now();
        let mut rows: Vec<crate::cpm::LeaseStatus> = self
            .active_claims
            .values()
            .flatten()
            .filter_map(|id| self.nodes.get(id))
            .map(|n| {
                let elapsed_secs = now.saturating_sub(n.updated_unix);
                let remaining_secs = lease_secs.saturating_sub(elapsed_secs);
                let stale = elapsed_secs >= lease_secs;
                crate::cpm::LeaseStatus {
                    id: n.id,
                    status: n.status.as_str(),
                    holder: n.assignee,
                    cas_gen: n.cas_gen,
                    updated_unix: n.updated_unix,
                    elapsed_secs,
                    remaining_secs,
                    stale,
                    summary: n.summary.clone(),
                }
            })
            .collect();
        rows.sort_by(|a, b| {
            b.elapsed_secs
                .cmp(&a.elapsed_secs)
                .then_with(|| a.id.cmp(&b.id))
        });
        rows
    }

    pub fn set_running(&mut self, id: WorkId, actor: WorkId) -> Result<(), String> {
        let mismatch = {
            let node = self
                .nodes
                .get(&id)
                .ok_or_else(|| unknown_id("running", id))?;
            if !matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
                return Err(format!("running: status {}", node.status.as_str()));
            }
            // A zero actor is the command line's default. A named actor who
            // is not the holder still marks the node running, and the warning
            // names both, so the ledger's actor can be read against it.
            (!node.assignee.is_zero() && !actor.is_zero() && node.assignee != actor)
                .then(|| mismatch_detail("running", node, actor))
        };
        if let Some(detail) = mismatch {
            self.note("not-assignee", detail);
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("running", id))?;
        node.status = WorkStatus::Running;
        node.updated_unix = Self::now();
        self.push_ledger(id, actor, "running");
        Ok(())
    }

    /// Finish a node. `expected_gen` is the fencing token from the claim: the
    /// generation moves on every claim and reclaim, so a stale holder is
    /// refused. `None` skips the check. A zero actor still finishes the node
    /// and records `no-actor`. A different actor still finishes it and records
    /// `not-assignee`. [`WorkGraph::complete_forced`] is the
    /// explicit way to finish a node for nobody without that warning.
    ///
    /// A node prune dropped after it finished is as finished as it gets, so
    /// completing it again succeeds and changes nothing, as it does for a
    /// terminal node still in the graph; [`WorkGraph::pruned`] says which
    /// status it finished with.
    pub fn complete(
        &mut self,
        id: WorkId,
        status: WorkStatus,
        summary: &str,
        actor: WorkId,
        expected_gen: Option<u64>,
    ) -> Result<(), String> {
        let nobody = actor.is_zero();
        let holder = self.complete_as(id, status, summary, actor, expected_gen, nobody)?;
        if nobody {
            self.note(
                "no-actor",
                format!("complete {} holder {}", id.to_hex(), holder.to_hex()),
            );
        }
        Ok(())
    }

    /// Finish a node whoever holds it. Dependencies and `expected_gen` are
    /// still checked. The ledger records the op as `complete-forced`.
    /// Returns the holder the node had, so the caller can log it.
    pub fn complete_forced(
        &mut self,
        id: WorkId,
        status: WorkStatus,
        summary: &str,
        expected_gen: Option<u64>,
    ) -> Result<WorkId, String> {
        self.complete_as(id, status, summary, WorkId::ZERO, expected_gen, true)
    }

    fn complete_as(
        &mut self,
        id: WorkId,
        status: WorkStatus,
        summary: &str,
        actor: WorkId,
        expected_gen: Option<u64>,
        forced: bool,
    ) -> Result<WorkId, String> {
        if !status.is_terminal() {
            return Err(
                "complete: status not terminal; expected done, failed, or cancelled".into(),
            );
        }
        if id.is_zero() {
            return Err("complete: zero id".into());
        }
        if self.pruned(id).is_some() {
            return Ok(WorkId::ZERO);
        }
        let now = Self::now();
        let mut mismatch = {
            let node = self
                .nodes
                .get(&id)
                .ok_or_else(|| unknown_id("complete", id))?;
            if let Some(g) = expected_gen {
                if node.cas_gen != g {
                    return Err("complete: gen mismatch".into());
                }
            }
            (!forced && !node.assignee.is_zero() && node.assignee != actor)
                .then(|| mismatch_detail("complete", node, actor))
        };
        // The node borrow ends with this block, so the warning and the
        // dependency walk can use the graph afterwards.
        let (holder, terminal, deps) = {
            let node = self
                .nodes
                .get_mut(&id)
                .ok_or_else(|| unknown_id("complete", id))?;
            let holder = node.assignee;
            let terminal = node.status.is_terminal();
            if terminal && !summary.is_empty() {
                node.summary = summary.to_string();
            }
            let deps = if terminal || status != WorkStatus::Done {
                Vec::new()
            } else {
                node.blocking().collect()
            };
            (holder, terminal, deps)
        };
        if terminal {
            if let Some(detail) = mismatch.take() {
                self.note("not-assignee", detail);
            }
            return Ok(holder);
        }
        // Done says the work is finished, and work that waits on unfinished
        // work is not. Failed and cancelled stay open: giving up on a node
        // does not need what it waits on. The warning is recorded only once
        // the finish is applied.
        if status == WorkStatus::Done {
            let open = self.unfinished_deps(&deps);
            if !open.is_empty() {
                return Err(format!("complete: deps unfinished {}", open.join(" ")));
            }
        }
        if let Some(detail) = mismatch.take() {
            self.note("not-assignee", detail);
        }
        let was_active = {
            let node = self
                .nodes
                .get_mut(&id)
                .ok_or_else(|| unknown_id("complete", id))?;
            let was_active = matches!(node.status, WorkStatus::Claimed | WorkStatus::Running);
            node.status = status;
            if !summary.is_empty() {
                node.summary = summary.to_string();
            }
            node.finished_unix = now;
            node.updated_unix = now;
            was_active
        };
        if was_active {
            self.remove_active_claim(holder, id);
        }
        let op = if forced {
            "complete-forced"
        } else {
            "complete"
        };
        self.push_ledger(id, actor, op);
        self.promote_dependents(id);
        Ok(holder)
    }

    pub fn archive(&mut self, id: WorkId, actor: WorkId) -> Result<(), String> {
        if id.is_zero() {
            return Err("archive: zero id".into());
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("archive", id))?;
        if !node.status.is_terminal() {
            return Err(archive_not_terminal(node));
        }
        if node.archived {
            return Ok(());
        }
        node.archived = true;
        node.updated_unix = Self::now();
        node.cas_gen = node.cas_gen.saturating_add(1);
        self.push_ledger(id, actor, "archive");
        Ok(())
    }

    pub fn unarchive(&mut self, id: WorkId, actor: WorkId) -> Result<(), String> {
        if id.is_zero() {
            return Err("unarchive: zero id".into());
        }
        let node = self
            .nodes
            .get_mut(&id)
            .ok_or_else(|| unknown_id("unarchive", id))?;
        if !node.archived {
            return Ok(());
        }
        node.archived = false;
        node.updated_unix = Self::now();
        node.cas_gen = node.cas_gen.saturating_add(1);
        self.push_ledger(id, actor, "unarchive");
        Ok(())
    }

    pub fn verify(&self) -> Result<(), Fault> {
        // Sorted so the node named in a cycle does not depend on hash order.
        let mut ids: Vec<WorkId> = self.nodes.keys().copied().collect();
        ids.sort();
        for id in ids {
            let n = &self.nodes[&id];
            for dep in &n.deps {
                if !self.nodes.contains_key(dep) {
                    return Err(Fault::Msg(format!(
                        "verify: {} deps missing {}",
                        id.to_hex(),
                        dep.to_hex()
                    )));
                }
            }
            // Advisory edges do not order, so a loop of them is not a cycle.
            let mut stack: Vec<WorkId> = n.blocking().collect();
            let mut seen = HashSet::new();
            while let Some(cur) = stack.pop() {
                if cur == id {
                    return Err(Fault::Cycle { node: id });
                }
                if !seen.insert(cur) {
                    continue;
                }
                if let Some(nn) = self.nodes.get(&cur) {
                    stack.extend(nn.blocking());
                }
            }
            // A parent that is not in the graph is not an error: prune drops
            // finished work and leaves its children as roots. A parent chain
            // that comes back to where it started is.
            if !n.parent.is_zero() && self.parent_reaches(n.parent, id) {
                return Err(Fault::Msg(format!(
                    "verify: parent cycle involving {}",
                    id.to_hex()
                )));
            }
        }
        Ok(())
    }

    /// The graph in a directory, or why there is none: no directory, an
    /// unreadable snapshot, or an empty graph. Readers need the difference.
    pub fn open_dir(dir: &Path) -> Result<Self, Absent> {
        Self::open_recovered(dir, false)
    }

    /// Load `dir` after a pending `work.commit` is finished.
    ///
    /// `lock_held` is true when the caller already holds the directory lock
    /// ([`WorkGraph::load_for_write`]). Recovery must not lock again: a
    /// second `flock` on this directory in the same process waits until the
    /// first times out. Readers pass false, and take the lock only when a
    /// commit file is actually there.
    fn open_recovered(dir: &Path, lock_held: bool) -> Result<Self, Absent> {
        match std::fs::metadata(dir) {
            Ok(meta) if !meta.is_dir() => return Err(Absent::NotDirectory(dir.to_path_buf())),
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Err(Absent::NoDirectory(dir.to_path_buf()));
            }
            Err(err) => return Err(Absent::Unreadable(dir.to_path_buf(), err.to_string())),
        }
        // A crash can leave the new snapshot named only in `work.commit`,
        // with no `work.bin` yet. Finish that before deciding the directory
        // has no snapshot, or the next save writes over a commit it never
        // loaded.
        let recovered = if lock_held {
            recover_commit_locked(dir)
        } else {
            recover_commit(dir)
        };
        if let Err(why) = recovered {
            return Err(Absent::Unreadable(dir.to_path_buf(), why));
        }
        if !dir.join(crate::snap::SNAP_BIN).is_file() {
            return Err(Absent::NoSnapshot(dir.to_path_buf()));
        }
        match crate::snap::read_bin(dir) {
            Ok((next_seq, mint_seq, nodes)) => {
                let schedule =
                    read_schedule(dir).map_err(|why| Absent::Unreadable(dir.to_path_buf(), why))?;
                Self::from_loaded(dir, next_seq, mint_seq, nodes, schedule)
                    .map_err(|why| Absent::Unreadable(dir.to_path_buf(), why))
            }
            Err(why) => Err(Absent::Unreadable(dir.to_path_buf(), why)),
        }
    }

    fn from_loaded(
        dir: &Path,
        next_seq: u64,
        mint_seq: u64,
        nodes: Vec<WorkNode>,
        mut schedule: IdMap<(u64, Vec<String>)>,
    ) -> Result<Self, String> {
        // The node cap is how many finished nodes prune drops. A graph of live
        // work can sit above it, and that snapshot still has to load.
        let mut seen = IdSet::with_capacity_and_hasher(nodes.len(), WorkIdBuildHasher);
        let mut map = HashMap::with_capacity_and_hasher(nodes.len(), WorkIdBuildHasher);
        for mut node in nodes {
            if !seen.insert(node.id) {
                return Err(format!("snapshot: duplicate id {}", node.id.to_hex()));
            }
            if let Some((weight, resources)) = schedule.remove(&node.id) {
                node.weight = weight.max(1);
                node.resources = resources;
            }
            map.insert(node.id, node);
        }
        let mut rev_deps: IdMap<Vec<WorkId>> = IdMap::default();
        let mut active_claims: IdMap<Vec<WorkId>> = IdMap::default();
        for (&id, node) in &map {
            for &dep in &node.deps {
                let children = rev_deps.entry(dep).or_default();
                if children.last() != Some(&id) {
                    children.push(id);
                }
            }
            if matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
                active_claims.entry(node.assignee).or_default().push(id);
            }
        }
        Ok(Self {
            nodes: map,
            rev_deps,
            active_claims,
            ledger: VecDeque::new(),
            next_seq,
            mint_seq,
            pruned_path: Some(dir.join(PRUNED_FILE)),
            pruned_log: std::sync::OnceLock::new(),
            dropped: Vec::new(),
            warnings: Vec::new(),
        })
    }

    /// The graph a writer starts from: empty when the seat has none yet, and
    /// refused when a snapshot is there but cannot be read.
    ///
    /// [`WorkGraph::load_dir`] answers an unreadable snapshot with an empty
    /// graph, so the next save replaces every node with the one being
    /// written. A torn or truncated `work.bin` has to stop the writer instead.
    ///
    /// # Errors
    ///
    /// [`Absent::Unreadable`] when `work.bin` exists and does not parse.
    pub fn load_for_write(dir: &Path) -> Result<Self, Absent> {
        // The caller holds the directory lock from load through save.
        match Self::open_recovered(dir, true) {
            Ok(graph) => Ok(graph),
            Err(Absent::NoDirectory(_) | Absent::NoSnapshot(_)) => Ok(Self {
                pruned_path: Some(dir.join(PRUNED_FILE)),
                ..Self::default()
            }),
            Err(unreadable) => Err(unreadable),
        }
    }

    /// The graph in a directory, empty when there is none or it cannot be
    /// read. A writer wants [`WorkGraph::load_for_write`], a reader
    /// [`WorkGraph::open_dir`].
    pub fn load_dir(dir: &Path) -> Self {
        // A half-applied commit is finished before the read. When a commit
        // file is present that finish takes the directory lock; a quiet
        // directory does not. A commit that cannot be finished, or a
        // schedule that does not parse, is an empty graph: treating a
        // corrupt sidecar as "every weight is 1" is how a later save
        // deletes the weights.
        if recover_commit(dir).is_err() {
            return Self::default();
        }
        match crate::snap::read_bin(dir) {
            Ok((next_seq, mint_seq, nodes)) => {
                let Ok(schedule) = read_schedule(dir) else {
                    return Self::default();
                };
                Self::from_loaded(dir, next_seq, mint_seq, nodes, schedule).unwrap_or_default()
            }
            Err(_) => Self::default(),
        }
    }

    /// Atomic replace of `$dir/work.bin` (unpacked Cap'n), optional
    /// `$dir/schedule.tsv` for non-default scheduling fields, then the nodes
    /// prune dropped onto `pruned.log`.
    pub fn save_dir(&self, dir: &Path) -> Result<(), String> {
        // The caller holds the directory lock. Finish a commit a crash left
        // behind before staging a new one, or the new commit file would
        // orphan the previous temp snapshot. Do not lock again here.
        recover_commit_locked(dir)?;
        remove_staged_temps(dir);
        self.publish_snapshot(dir)?;
        recover_commit_locked(dir)?;
        if !self.dropped.is_empty() {
            // Best effort: a list that is lost or behind only makes a dropped
            // node answer as one never seen, which is no reason to fail a
            // save that has already happened.
            self.write_pruned(dir).ok();
        }
        Ok(())
    }

    /// Stage `work.bin` and `schedule.tsv` and publish `work.commit` without
    /// renaming either into place. The next [`recover_commit_locked`] (the
    /// one [`WorkGraph::save_dir`] runs, and the one a later
    /// [`recover_commit`] runs after a crash) applies both names or neither.
    fn publish_snapshot(&self, dir: &Path) -> Result<(), String> {
        let bin_tmp = crate::snap::write_bin_tmp(dir, self.next_seq, self.mint_seq, &self.list())?;
        let sched = match self.stage_schedule(dir) {
            Ok(staged) => staged,
            Err(err) => {
                let _ = std::fs::remove_file(&bin_tmp);
                return Err(err);
            }
        };
        if let Err(err) = publish_commit(dir, &bin_tmp, &sched) {
            let _ = std::fs::remove_file(&bin_tmp);
            if let SchedStage::Replace(path) = sched {
                let _ = std::fs::remove_file(path);
            }
            return Err(err);
        }
        Ok(())
    }

    /// Stage `$dir/schedule.tsv`. Non-default `weight` or `resources` are
    /// written to a temp file. Defaults delete a stale sidecar. Neither
    /// rename happens until [`recover_commit_locked`], so `work.bin` and
    /// the sidecar move together. The snapshot bytes stay the ones earlier
    /// releases wrote when every weight and resource is the default.
    fn stage_schedule(&self, dir: &Path) -> Result<SchedStage, String> {
        use std::io::Write;
        let path = dir.join(SCHEDULE_FILE);
        let mut entries: Vec<&WorkNode> = self
            .nodes
            .values()
            .filter(|n| n.weight != 1 || !n.resources.is_empty())
            .collect();
        if entries.is_empty() {
            return match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => Ok(SchedStage::Delete),
                Ok(_) => Err(format!("{SCHEDULE_FILE}: not a file")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(SchedStage::Keep),
                Err(e) => Err(format!("{SCHEDULE_FILE}: {e}")),
            };
        }
        entries.sort_unstable_by_key(|n| n.id);
        let mut out = String::new();
        out.push_str(SCHEDULE_FORMAT_V1);
        out.push('\n');
        for node in entries {
            out.push_str(&node.id.to_hex());
            out.push('\t');
            out.push_str(&node.weight.max(1).to_string());
            for res in &node.resources {
                out.push('\t');
                out.push_str(&escape_tsv_field(res));
            }
            out.push('\n');
        }
        static SCHED_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SCHED_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!("{SCHEDULE_FILE}.{}.{seq}.tmp", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(out.as_bytes())?;
            f.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{SCHEDULE_FILE}: {err}"));
        }
        Ok(SchedStage::Replace(tmp))
    }

    /// Append what this graph dropped, since a rewrite adds about 0.3 ms to
    /// a writing call and an append nothing measurable
    /// (measurements/node-cap.org). Past twice [`MAX_PRUNED`] lines the file
    /// is rewritten to the newest [`MAX_PRUNED`], so a rewrite comes once in
    /// that many drops and the file never holds more than twice the list.
    fn write_pruned(&self, dir: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let fresh: Vec<String> = self
            .dropped
            .iter()
            .map(|(id, status)| format!("{} {}\n", id.to_hex(), status.as_str()))
            .collect();
        let path = dir.join(PRUNED_FILE);
        let named = std::fs::read_to_string(&path).unwrap_or_default();
        let every: Vec<&str> = named
            .lines()
            .chain(fresh.iter().map(|line| line.trim_end()))
            .collect();
        if every.len() <= 2 * MAX_PRUNED {
            let existed = path.exists();
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            f.write_all(fresh.concat().as_bytes())?;
            f.sync_data()?;
            if !existed {
                sync_parent_dir(dir)?;
            }
            return Ok(());
        }
        let kept = every[every.len() - MAX_PRUNED..].join("\n") + "\n";
        static PRUNE_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = PRUNE_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = dir.join(format!("pruned.log.{}.{seq}.tmp", std::process::id()));
        let write_res = (|| -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(kept.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, &path)?;
            sync_parent_dir(dir)
        })();
        if write_res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        write_res
    }
}

fn sync_parent_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

fn normalize_resources(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn escape_tsv_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_tsv_field(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            _ => return Err(format!("{SCHEDULE_FILE}: bad escape sequence")),
        }
    }
    Ok(out)
}

fn read_schedule(dir: &Path) -> Result<IdMap<(u64, Vec<String>)>, String> {
    let path = dir.join(SCHEDULE_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(IdMap::default()),
        Err(err) => return Err(format!("{SCHEDULE_FILE}: {err}")),
    };
    let mut lines = text.lines();
    let Some(header) = lines.next() else {
        return Ok(IdMap::default());
    };
    if header != SCHEDULE_FORMAT_V1 {
        return Err(format!("{SCHEDULE_FILE}: unsupported format {header}"));
    }
    let mut map: IdMap<(u64, Vec<String>)> = IdMap::default();
    for (idx, line) in lines.enumerate() {
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 2;
        let mut fields = line.split('\t');
        let id_hex = fields
            .next()
            .ok_or_else(|| format!("{SCHEDULE_FILE}:{line_no}: missing id"))?;
        let id = WorkId::from_hex(id_hex)
            .ok_or_else(|| format!("{SCHEDULE_FILE}:{line_no}: bad id {id_hex}"))?;
        let weight_raw = fields
            .next()
            .ok_or_else(|| format!("{SCHEDULE_FILE}:{line_no}: missing weight"))?;
        let weight = weight_raw
            .parse::<u64>()
            .map_err(|_| format!("{SCHEDULE_FILE}:{line_no}: bad weight {weight_raw}"))?;
        if weight == 0 {
            return Err(format!(
                "{SCHEDULE_FILE}:{line_no}: weight must be at least 1"
            ));
        }
        if map.contains_key(&id) {
            return Err(format!("{SCHEDULE_FILE}:{line_no}: duplicate id {id_hex}"));
        }
        let mut raw_resources = Vec::new();
        for field in fields {
            raw_resources.push(unescape_tsv_field(field)?);
        }
        map.insert(id, (weight, normalize_resources(raw_resources)));
    }
    Ok(map)
}

const COMMIT_FILE: &str = "work.commit";
const COMMIT_MAGIC: &str = "claimdag-commit/v1";

enum SchedStage {
    Keep,
    Delete,
    Replace(PathBuf),
}

fn plain_file_name(path: &Path) -> Result<String, String> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("commit: bad temp name {}", path.display()))?;
    check_commit_name(name)?;
    Ok(name.to_string())
}

fn check_commit_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains('\n')
    {
        return Err(format!("commit: bad name {name}"));
    }
    Ok(())
}

fn publish_commit(dir: &Path, bin_tmp: &Path, sched: &SchedStage) -> Result<(), String> {
    use std::io::Write;
    let bin_name = plain_file_name(bin_tmp)?;
    let sched_line = match sched {
        SchedStage::Keep => "=keep".to_string(),
        SchedStage::Delete => "=delete".to_string(),
        SchedStage::Replace(path) => plain_file_name(path)?,
    };
    let body = format!("{COMMIT_MAGIC}\nbin {bin_name}\nsched {sched_line}\n");
    let seq = SNAP_COMMIT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!("{COMMIT_FILE}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dir.join(COMMIT_FILE))?;
        sync_parent_dir(dir)
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res.map_err(|e| format!("{COMMIT_FILE}: {e}"))
}

static SNAP_COMMIT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Apply `work.commit` if a crash left one.
///
/// No commit file means there is nothing to finish, and that check does not
/// take the directory lock: a reader of a quiet graph should not queue
/// behind a writer. A commit file is finished only while this call holds
/// the lock, and it is read again after the lock is taken, so a writer that
/// already applied it leaves this call with nothing to do.
fn recover_commit(dir: &Path) -> Result<(), String> {
    if !commit_pending(dir)? {
        return Ok(());
    }
    let _lock = crate::lock::lock_dir(dir)?;
    recover_commit_locked(dir)
}

fn commit_pending(dir: &Path) -> Result<bool, String> {
    match std::fs::metadata(dir.join(COMMIT_FILE)) {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(format!("{COMMIT_FILE}: not a file")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("{COMMIT_FILE}: {err}")),
    }
}

/// Finish `work.commit` for a caller that already holds the directory lock.
///
/// Renames are idempotent: a temp name that is already gone was applied,
/// and removing a missing sidecar is success. The commit file stays until
/// both names have been applied. A commit file that is already gone, or
/// that disappears once the renames have landed, is a save that committed.
/// `NotFound` from the final unlink is success, not a failed write.
pub(crate) fn recover_commit_locked(dir: &Path) -> Result<(), String> {
    let path = dir.join(COMMIT_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("{COMMIT_FILE}: {err}")),
    };
    let mut lines = text.lines();
    let magic = lines.next().unwrap_or("");
    if magic != COMMIT_MAGIC {
        return Err(format!("{COMMIT_FILE}: unsupported format {magic}"));
    }
    let bin = commit_field(lines.next(), "bin")?;
    let sched = commit_field(lines.next(), "sched")?;
    apply_sched(dir, &sched)?;
    apply_rename(dir, &bin, crate::snap::SNAP_BIN)?;
    // Re-check under the lock the caller holds. Another recover may have
    // unlinked the record after this call applied the same renames.
    if path.exists() {
        remove_commit_file(&path)?;
    }
    sync_parent_dir(dir).map_err(|e| format!("{COMMIT_FILE}: {e}"))
}

fn remove_commit_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("{COMMIT_FILE}: {err}")),
    }
}

fn commit_field(line: Option<&str>, key: &str) -> Result<String, String> {
    let Some(line) = line else {
        return Err(format!("{COMMIT_FILE}: missing {key}"));
    };
    let prefix = format!("{key} ");
    let Some(value) = line.strip_prefix(&prefix) else {
        return Err(format!("{COMMIT_FILE}: missing {key}"));
    };
    if value.is_empty() {
        return Err(format!("{COMMIT_FILE}: empty {key}"));
    }
    Ok(value.to_string())
}

fn apply_rename(dir: &Path, tmp_name: &str, dest_name: &str) -> Result<(), String> {
    check_commit_name(tmp_name)?;
    let tmp = dir.join(tmp_name);
    if !tmp.exists() {
        return Ok(());
    }
    std::fs::rename(&tmp, dir.join(dest_name)).map_err(|e| format!("{dest_name}: {e}"))
}

fn apply_sched(dir: &Path, spec: &str) -> Result<(), String> {
    match spec {
        "=keep" => Ok(()),
        "=delete" => match std::fs::remove_file(dir.join(SCHEDULE_FILE)) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("{SCHEDULE_FILE}: {err}")),
        },
        name => apply_rename(dir, name, SCHEDULE_FILE),
    }
}

fn remove_staged_temps(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let staged = (name.starts_with("work.bin.")
            || name.starts_with("schedule.tsv.")
            || name.starts_with("work.commit."))
            && name.ends_with(".tmp");
        if staged {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u64) -> WorkId {
        WorkId {
            hi: n,
            lo: n.wrapping_mul(3),
        }
    }

    #[test]
    fn claim_cas_and_deps() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Step,
                status: WorkStatus::Ready,
                role: WorkRole::Explore,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "A",
            },
        )
        .unwrap();
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Step,
                status: WorkStatus::Todo,
                role: WorkRole::Implementor,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "B",
            },
        )
        .unwrap();
        g.link_dep(a, b, id(9)).unwrap();
        assert!(g.claim(b, id(10), None).is_err());
        g.complete(a, WorkStatus::Done, "ok", id(10), None).unwrap();
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Ready);
        assert_eq!(g.get(b).unwrap().cas_gen, 1);
        assert_eq!(
            g.claim(b, id(10), Some(99)).unwrap_err(),
            format!("claim: gen mismatch. node {} is generation 1", b.to_hex())
        );
        let cas_gen = g.claim(b, id(10), None).unwrap();
        assert_eq!(
            g.claim(b, id(11), Some(1)).unwrap_err(),
            format!("claim: gen mismatch. node {} is generation 2", b.to_hex())
        );
        assert!(g.claim(b, id(11), Some(cas_gen)).is_err());
        g.set_running(b, id(10)).unwrap();
        let since = g.get(b).unwrap().updated_unix;
        assert_eq!(
            g.claim(b, id(11), None).unwrap_err(),
            format!(
                "claim: status running. node {} is held by {} since unix {since}. claimdag release {} --actor {}",
                b.to_hex(),
                id(10).to_hex(),
                b.to_hex(),
                id(10).to_hex()
            )
        );
        g.complete(b, WorkStatus::Done, "done", id(10), None)
            .unwrap();
        assert!(g.verify().is_ok());
    }

    #[test]
    fn complete_preserves_summary_cite_when_empty() {
        let mut g = WorkGraph::default();
        let a = id(1);
        upsert_ready(&mut g, a, "cite:TICKET-compwrite do the work");
        g.complete(a, WorkStatus::Done, "", id(9), None).unwrap();
        let n = g.get(a).unwrap();
        assert_eq!(n.status, WorkStatus::Done);
        assert_eq!(n.summary, "cite:TICKET-compwrite do the work");
    }

    fn upsert_ready(g: &mut WorkGraph, node: WorkId, summary: &str) {
        g.upsert(
            node,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary,
            },
        )
        .unwrap();
    }

    #[test]
    fn claim_rejects_assignee_already_holding_live_node() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let x = id(20);
        let y = id(21);
        upsert_ready(&mut g, a, "A");
        upsert_ready(&mut g, b, "B");
        assert_eq!(g.get(a).unwrap().cas_gen, 1);
        assert_eq!(g.get(b).unwrap().cas_gen, 1);
        g.claim(a, x, None).unwrap();
        assert_eq!(g.get(a).unwrap().status, WorkStatus::Claimed);
        let err = g.claim(b, x, None).unwrap_err();
        assert!(
            err.starts_with("claim: assignee busy"),
            "expected busy, got {err}"
        );
        assert!(
            err.contains(&a.to_hex()),
            "busy error must list held id {}; got {err}",
            a.to_hex()
        );
        let b_after = g.get(b).unwrap();
        assert_eq!(b_after.status, WorkStatus::Ready);
        assert_eq!(b_after.cas_gen, 1);
        assert!(b_after.assignee.is_zero());
        g.claim(b, y, None).unwrap();
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Claimed);
        assert_eq!(g.get(b).unwrap().assignee, y);
        g.set_running(a, x).unwrap();
        let c = id(3);
        upsert_ready(&mut g, c, "C");
        let running_err = g.claim(c, x, None).unwrap_err();
        assert!(
            running_err.starts_with("claim: assignee busy"),
            "Running still occupies; got {running_err}"
        );
        assert!(running_err.contains(&a.to_hex()), "{running_err}");
        g.complete(a, WorkStatus::Done, "ok", x, None).unwrap();
        g.claim(c, x, None).unwrap();
        assert_eq!(g.get(c).unwrap().status, WorkStatus::Claimed);
        assert_eq!(g.get(c).unwrap().assignee, x);
    }

    /// A holder that stops on purpose hands the node back: ready, no
    /// assignee, generation moved, and the same holder is free to claim again.
    #[test]
    fn release_hands_a_claim_back_and_frees_the_holder() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let x = id(20);
        let y = id(21);
        upsert_ready(&mut g, a, "A");
        upsert_ready(&mut g, b, "B");
        g.claim(a, x, None).unwrap();
        assert!(g
            .claim(b, x, None)
            .unwrap_err()
            .starts_with("claim: assignee busy"));
        // Someone other than the holder hands the claim back, and the warning
        // names both. The holder is then free to take other work.
        let since = g.get(a).unwrap().updated_unix;
        let generation = g.release(a, y).unwrap();
        assert_eq!(
            g.warnings(),
            &[format!(
                "allow\twarn\tnot-assignee\trelease {} actor {} holder {} since {since}",
                a.to_hex(),
                y.to_hex(),
                x.to_hex()
            )]
        );
        let after = g.get(a).unwrap();
        assert_eq!(after.status, WorkStatus::Ready);
        assert!(after.assignee.is_zero());
        assert_eq!(after.cas_gen, generation);
        assert_eq!(generation, 3, "claim moved it to 2, release to 3");
        // The holder is free, and the released node is claimable by anyone.
        g.claim(b, x, None).unwrap();
        g.claim(a, y, None).unwrap();
        assert!(g.release(b, x).is_ok());
        assert!(g
            .release(b, x)
            .unwrap_err()
            .starts_with("release: status ready"));
        assert_eq!(g.ledger.back().unwrap().op, "release");
    }

    /// A finished node can be reopened and claimed again; a live one cannot
    /// be reopened.
    #[test]
    fn reopen_brings_a_terminal_node_back_to_ready() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let x = id(20);
        upsert_ready(&mut g, a, "A");
        assert!(g.reopen(a, x).unwrap_err().contains("not terminal"));
        g.claim(a, x, None).unwrap();
        g.complete(a, WorkStatus::Cancelled, "paused", x, None)
            .unwrap();
        assert!(
            g.claim(a, x, None).is_err(),
            "a terminal node is not claimable"
        );
        let generation = g.reopen(a, x).unwrap();
        let node = g.get(a).unwrap();
        assert_eq!(node.status, WorkStatus::Ready);
        assert!(node.assignee.is_zero());
        assert_eq!(node.cas_gen, generation);
        g.claim(a, x, None).unwrap();
        assert_eq!(g.get(a).unwrap().status, WorkStatus::Claimed);
        assert_eq!(g.ledger.iter().filter(|e| e.op == "reopen").count(), 1);
    }

    #[test]
    fn claim_concurrent_same_assignee_one_live() {
        use std::sync::{Arc, Mutex};
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let x = id(20);
        upsert_ready(&mut g, a, "A");
        upsert_ready(&mut g, b, "B");
        let g = Arc::new(Mutex::new(g));
        let g_a = Arc::clone(&g);
        let g_b = Arc::clone(&g);
        let t_a = std::thread::spawn(move || g_a.lock().unwrap().claim(a, x, None));
        let t_b = std::thread::spawn(move || g_b.lock().unwrap().claim(b, x, None));
        let r_a = t_a.join().expect("claim A thread");
        let r_b = t_b.join().expect("claim B thread");
        assert_eq!(
            u8::from(r_a.is_ok()) + u8::from(r_b.is_ok()),
            1,
            "exactly one of X-on-A / X-on-B succeeds; A={r_a:?} B={r_b:?}"
        );
        let busy = match (r_a, r_b) {
            (Err(losing), _) | (_, Err(losing)) => losing,
            (Ok(_), Ok(_)) => unreachable!("the assertion above ruled this out"),
        };
        assert!(
            busy.starts_with("claim: assignee busy"),
            "loser must be occupancy; got {busy}"
        );
        let g = g.lock().unwrap();
        let live: Vec<_> = g
            .list()
            .into_iter()
            .filter(|n| {
                n.assignee == x && matches!(n.status, WorkStatus::Claimed | WorkStatus::Running)
            })
            .collect();
        assert_eq!(live.len(), 1, "exactly one Claimed|Running for X");
    }

    #[test]
    fn reject_cycle() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "",
            },
        )
        .unwrap();
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "",
            },
        )
        .unwrap();
        g.link_dep(a, b, id(9)).unwrap();
        assert!(g.link_dep(b, a, id(9)).is_err());
    }

    #[test]
    fn mint_nonzero() {
        let mut g = WorkGraph::default();
        let id = g
            .upsert(
                WorkId::ZERO,
                WorkFields {
                    kind: WorkKind::Goal,
                    status: WorkStatus::Ready,
                    role: WorkRole::Orchestrator,
                    parent: WorkId::ZERO,
                    actor: WorkId::ZERO,
                    summary: "mint me",
                },
            )
            .unwrap();
        assert!(!id.is_zero());
    }

    /// The head of a chain outranks a leaf touched later.
    #[test]
    fn a_deep_chain_outranks_a_leaf_touched_later() {
        let mut g = WorkGraph::default();
        let make = |g: &mut WorkGraph, at: u64| {
            let node = id(at);
            g.upsert(
                node,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Ready,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: id(99),
                    summary: "x",
                },
            )
            .unwrap();
            node
        };

        // A chain of four, head first, and a leaf beside it.
        let chain: Vec<WorkId> = (1..=4).map(|at| make(&mut g, at)).collect();
        for pair in chain.windows(2) {
            g.link_dep(pair[0], pair[1], id(99)).unwrap();
        }
        let leaf = make(&mut g, 9);

        if let Some(node) = g.nodes.get_mut(&leaf) {
            node.updated_unix = u64::MAX;
        }

        let depth = g.critical_depth();
        assert_eq!(depth.get(&chain[0]).copied(), Some(3));
        assert_eq!(depth.get(&chain[3]).copied(), Some(0));
        assert_eq!(depth.get(&leaf).copied(), Some(0));

        let ready: Vec<WorkId> = g.ready_view().into_iter().map(|n| n.id).collect();
        assert_eq!(ready, vec![chain[0], leaf], "recency won over the chain");

        g.claim(chain[0], id(99), None).unwrap();
        g.complete(chain[0], WorkStatus::Done, "", id(99), None)
            .unwrap();
        let depth = g.critical_depth();
        assert_eq!(depth.get(&chain[1]).copied(), Some(2));
        let ready: Vec<WorkId> = g.ready_view().into_iter().map(|n| n.id).collect();
        assert_eq!(ready, vec![chain[1], leaf]);
    }

    /// Everything the ready view offers, claim accepts.
    #[test]
    fn everything_ready_can_actually_be_claimed() {
        let mut g = WorkGraph::default();
        let mut made = Vec::new();
        for at in 1..=5u64 {
            let node = id(at);
            g.upsert(
                node,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Ready,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: id(50),
                    summary: "x",
                },
            )
            .unwrap();
            made.push(node);
        }
        g.link_dep(made[0], made[1], id(50)).unwrap();
        g.link_dep(made[2], made[3], id(50)).unwrap();

        let ready: Vec<WorkId> = g.ready_view().into_iter().map(|n| n.id).collect();
        assert!(!ready.contains(&made[1]), "an unblocked node was offered");
        assert!(!ready.contains(&made[3]), "an unblocked node was offered");
        for (nth, node) in ready.iter().enumerate() {
            let taker = id(100 + nth as u64);
            g.claim(*node, taker, None)
                .unwrap_or_else(|e| panic!("ready offered {node:?} and claim refused it: {e}"));
        }
    }

    #[test]
    fn upsert_rejects_claim_status() {
        let mut g = WorkGraph::default();
        let a = id(7);
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "x",
            },
        )
        .unwrap();
        assert!(g
            .upsert(
                a,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Claimed,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: id(9),
                    summary: "",
                },
            )
            .is_err());
        // Initial cas_gen is 1 (wire 0 = ignore).
        assert_eq!(g.get(a).unwrap().cas_gen, 1);
    }

    #[test]
    fn snap_roundtrip_keeps_done_node() {
        let dir = std::env::temp_dir().join(format!("claimdag-work-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut g = WorkGraph::default();
        let a = id(42);
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Implementor,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "persist me",
            },
        )
        .unwrap();
        g.complete(a, WorkStatus::Done, "done on disk", id(9), None)
            .unwrap();
        g.save_dir(&dir).unwrap();
        let loaded = WorkGraph::load_dir(&dir);
        let n = loaded.get(a).expect("done node reloads");
        assert_eq!(n.status, WorkStatus::Done);
        assert_eq!(n.kind, WorkKind::Task);
        assert_eq!(n.summary, "done on disk");
        assert!(n.finished_unix > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_requires_terminal_and_hides_from_live_view() {
        let mut g = WorkGraph::default();
        let a = id(7);
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "live",
            },
        )
        .unwrap();
        assert_eq!(
            g.archive(a, id(9)).unwrap_err(),
            format!(
                "archive: not terminal. node {} is ready. claimdag complete {} --force. claimdag list --all",
                a.to_hex(),
                a.to_hex()
            )
        );
        g.complete(a, WorkStatus::Done, "done", id(9), None)
            .unwrap();
        assert_eq!(g.list_view(false, false).len(), 0);
        assert_eq!(g.list_view(true, false).len(), 1);
        g.archive(a, id(9)).unwrap();
        assert!(g.get(a).unwrap().archived);
        assert!(g.list_view(true, false).is_empty());
        assert_eq!(g.list_view(true, true).len(), 1);
        g.unarchive(a, id(9)).unwrap();
        assert!(!g.get(a).unwrap().archived);
        assert_eq!(g.get(a).unwrap().status, WorkStatus::Done);

        let dir = std::env::temp_dir().join(format!("claimdag-arch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        g.archive(a, id(9)).unwrap();
        g.save_dir(&dir).unwrap();
        let loaded = WorkGraph::load_dir(&dir);
        assert!(loaded.get(a).unwrap().archived);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The three ways there is no graph, which a caller cannot tell apart from
    /// an empty one and which mean different things.
    #[test]
    fn an_absent_graph_says_which_kind_of_absent() {
        let base = std::env::temp_dir().join(format!("claimdag-absent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let missing = base.join("never-existed");
        assert!(matches!(
            WorkGraph::open_dir(&missing),
            Err(Absent::NoDirectory(ref at)) if *at == missing
        ));
        assert!(
            WorkGraph::open_dir(&missing)
                .unwrap_err()
                .to_string()
                .contains("nothing has been claimed"),
            "the message has to say what to do about it"
        );
        assert!(
            WorkGraph::open_dir(&missing)
                .unwrap_err()
                .to_string()
                .contains("claimdag upsert"),
            "the message has to name upsert as the creator"
        );
        // A writer still starts cold there, which is the whole reason the two
        // views exist.
        assert!(WorkGraph::load_dir(&missing).list().is_empty());

        let empty = base.join("no-snapshot");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(matches!(
            WorkGraph::open_dir(&empty),
            Err(Absent::NoSnapshot(ref at)) if *at == empty
        ));
        assert!(
            WorkGraph::open_dir(&empty)
                .unwrap_err()
                .to_string()
                .contains("claimdag upsert"),
            "the message has to name upsert as the creator"
        );

        let broken = base.join("corrupt");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(crate::snap::SNAP_BIN), b"not a snapshot").unwrap();
        // The worst of the three: a graph that exists and cannot be read used
        // to report as a graph with nothing in it.
        assert!(matches!(
            WorkGraph::open_dir(&broken),
            Err(Absent::Unreadable(_, _))
        ));

        let good = base.join("real");
        std::fs::create_dir_all(&good).unwrap();
        WorkGraph::default().save_dir(&good).unwrap();
        assert!(WorkGraph::open_dir(&good).unwrap().list().is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn load_dir_missing_is_empty() {
        let dir =
            std::env::temp_dir().join(format!("claimdag-work-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let g = WorkGraph::load_dir(&dir);
        assert!(g.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snap_roundtrip_work_bin() {
        let dir = std::env::temp_dir().join(format!("claimdag-work-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut g = WorkGraph::default();
        let a = id(7);
        upsert_ready(&mut g, a, "bin");
        g.save_dir(&dir).unwrap();
        assert!(dir.join(SNAP_FILE).is_file());
        let loaded = WorkGraph::load_dir(&dir);
        assert_eq!(loaded.get(a).unwrap().summary, "bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unlink_drops_edge_and_readies() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        upsert_ready(&mut g, a, "A");
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "B",
            },
        )
        .unwrap();
        g.link_dep(a, b, id(9)).unwrap();
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Todo);
        g.unlink_dep(a, b, id(9)).unwrap();
        assert!(g.get(b).unwrap().deps.is_empty());
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Ready);
        // Missing edge is Ok; recompute_ready stays Ready.
        g.unlink_dep(a, b, id(9)).unwrap();
        assert!(g.get(b).unwrap().deps.is_empty());
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Ready);
    }

    #[test]
    fn unlink_missing_edge_is_ok() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        upsert_ready(&mut g, a, "A");
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "B",
            },
        )
        .unwrap();
        g.unlink_dep(a, b, id(9)).unwrap();
        assert!(g.get(b).unwrap().deps.is_empty());
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Ready);
    }

    #[test]
    fn sticky_terminal_rejects_reopen() {
        let mut g = WorkGraph::default();
        let a = id(1);
        upsert_ready(&mut g, a, "A");
        g.complete(a, WorkStatus::Done, "done", id(9), None)
            .unwrap();
        assert_eq!(g.get(a).unwrap().status, WorkStatus::Done);
        let err = g
            .upsert(
                a,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Ready,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: id(9),
                    summary: "reopen",
                },
            )
            .unwrap_err();
        assert_eq!(
            err,
            format!(
                "upsert: node is terminal. node {} is done. claimdag reopen {}",
                a.to_hex(),
                a.to_hex()
            )
        );
        let after_upsert = g.get(a).unwrap();
        assert_eq!(after_upsert.status, WorkStatus::Done);
        assert_eq!(after_upsert.summary, "done");
        assert_eq!(g.claim(a, id(10), None).unwrap_err(), "claim: status done");
        g.complete(a, WorkStatus::Failed, "still done", id(9), None)
            .unwrap();
        let after_complete = g.get(a).unwrap();
        assert_eq!(after_complete.status, WorkStatus::Done);
        assert_eq!(after_complete.summary, "still done");

        let b = id(2);
        upsert_ready(&mut g, b, "B");
        g.complete(b, WorkStatus::Cancelled, "nope", id(9), None)
            .unwrap();
        assert_eq!(
            g.upsert(
                b,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Todo,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: id(9),
                    summary: "",
                },
            )
            .unwrap_err(),
            format!(
                "upsert: node is terminal. node {} is cancelled. claimdag reopen {}",
                b.to_hex(),
                b.to_hex()
            )
        );
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Cancelled);
        assert_eq!(
            g.claim(b, id(10), None).unwrap_err(),
            "claim: status cancelled"
        );
    }

    #[test]
    fn test_role_affinity_tiers() {
        assert_eq!(role_affinity_tier(WorkRole::Explore, WorkRole::Explore), 0);
        assert_eq!(role_affinity_tier(WorkRole::Unset, WorkRole::Explore), 1);
        assert_eq!(role_affinity_tier(WorkRole::General, WorkRole::Explore), 1);
        assert_eq!(
            role_affinity_tier(WorkRole::Implementor, WorkRole::Explore),
            2
        );
        assert_eq!(role_affinity_tier(WorkRole::General, WorkRole::General), 0);
        assert_eq!(role_affinity_tier(WorkRole::Unset, WorkRole::General), 0);
        assert_eq!(role_affinity_tier(WorkRole::Explore, WorkRole::General), 1);
    }

    #[test]
    fn ready_view_balanced_prioritizes_role_affinity() {
        let mut g = WorkGraph::default();
        let a = id(1); // Explore
        let b = id(2); // Implementor
        let c = id(3); // Verifier
        let actor = id(99);

        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Explore,
                parent: WorkId::ZERO,
                actor,
                summary: "explore task",
            },
        )
        .unwrap();
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Implementor,
                parent: WorkId::ZERO,
                actor,
                summary: "implementor task",
            },
        )
        .unwrap();
        g.upsert(
            c,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Verifier,
                parent: WorkId::ZERO,
                actor,
                summary: "verifier task",
            },
        )
        .unwrap();

        // Implementor worker should see Implementor task first
        let worker_imp = id(10);
        let ready_imp = g.ready_view_balanced(WorkRole::Implementor, worker_imp, 1);
        assert_eq!(ready_imp[0].id, b);

        // Verifier worker should see Verifier task first
        let worker_ver = id(20);
        let ready_ver = g.ready_view_balanced(WorkRole::Verifier, worker_ver, 1);
        assert_eq!(ready_ver[0].id, c);

        // Explorer worker should see Explore task first
        let worker_exp = id(30);
        let ready_exp = g.ready_view_balanced(WorkRole::Explore, worker_exp, 1);
        assert_eq!(ready_exp[0].id, a);
    }

    #[test]
    fn ready_view_balanced_respects_critical_slack() {
        let mut g = WorkGraph::default();
        let a = id(1); // Critical chain head (depth 2)
        let a_dep = id(11);
        let a_dep2 = id(12);
        let b = id(2); // Leaf task (depth 0), role = Implementor
        let actor = id(99);

        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::General,
                parent: WorkId::ZERO,
                actor,
                summary: "critical chain head",
            },
        )
        .unwrap();
        g.upsert(
            a_dep,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::General,
                parent: WorkId::ZERO,
                actor,
                summary: "critical chain mid",
            },
        )
        .unwrap();
        g.upsert(
            a_dep2,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::General,
                parent: WorkId::ZERO,
                actor,
                summary: "critical chain tail",
            },
        )
        .unwrap();
        g.link_dep(a, a_dep, actor).unwrap();
        g.link_dep(a_dep, a_dep2, actor).unwrap();

        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Implementor,
                parent: WorkId::ZERO,
                actor,
                summary: "leaf implementor task",
            },
        )
        .unwrap();

        // With slack = 0, critical path task 'a' (depth 2) MUST outrank leaf 'b' (depth 0)
        // even for an Implementor worker who would prefer 'b' in role affinity
        let worker_imp = id(10);
        let ready_strict = g.ready_view_balanced(WorkRole::Implementor, worker_imp, 0);
        assert_eq!(ready_strict[0].id, a, "slack 0 preserves critical chain");

        // With slack = 2, 'b' is within slack of 'a' (depth 2 - 2 <= 0), so role affinity wins!
        let ready_slack = g.ready_view_balanced(WorkRole::Implementor, worker_imp, 2);
        assert_eq!(
            ready_slack[0].id, b,
            "slack 2 allows role affinity matching"
        );
    }

    #[test]
    fn claim_next_atomically_claims_and_fences() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let actor = id(99);

        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Explore,
                parent: WorkId::ZERO,
                actor,
                summary: "task A",
            },
        )
        .unwrap();
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Implementor,
                parent: WorkId::ZERO,
                actor,
                summary: "task B",
            },
        )
        .unwrap();

        let worker1 = id(10);
        let (claimed_id, gen) = g
            .claim_next(worker1, WorkRole::Implementor, 1)
            .expect("claims next work");
        assert_eq!(claimed_id, b, "claimed matching implementor task");
        assert_eq!(gen, 2, "generation bumped from 1 to 2");

        let node = g.get(b).unwrap();
        assert_eq!(node.status, WorkStatus::Claimed);
        assert_eq!(node.assignee, worker1);
        assert_eq!(node.cas_gen, 2);

        // Worker1 cannot claim another node while holding B
        let busy_err = g
            .claim_next(worker1, WorkRole::Explore, 1)
            .expect_err("assignee busy");
        assert!(busy_err.contains("assignee busy"), "{busy_err}");

        // Worker2 can claim remaining task A
        let worker2 = id(20);
        let (claimed_id2, gen2) = g
            .claim_next(worker2, WorkRole::Explore, 1)
            .expect("claims task A");
        assert_eq!(claimed_id2, a);
        assert_eq!(gen2, 2);

        // No more ready tasks
        let worker3 = id(30);
        let no_work_err = g
            .claim_next(worker3, WorkRole::Unset, 1)
            .expect_err("no ready work");
        assert_eq!(no_work_err, "claim-next: no ready work");
    }

    #[test]
    fn large_slack_saturates_without_overflow_or_truncation() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let actor = id(99);
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::General,
                parent: WorkId::ZERO,
                actor,
                summary: "head",
            },
        )
        .unwrap();
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Implementor,
                parent: WorkId::ZERO,
                actor,
                summary: "leaf",
            },
        )
        .unwrap();
        let view = g.ready_view_balanced(WorkRole::Implementor, id(10), usize::MAX);
        assert_eq!(view.len(), 2);
        assert_eq!(view[0].id, b);
        let picked = g.select_balanced_ready(WorkRole::Implementor, id(10), usize::MAX);
        assert_eq!(picked.unwrap().id, b);
    }

    #[test]
    fn hrrn_prevents_starvation_of_old_shallow_node() {
        let mut g = WorkGraph::default();
        let old = id(1);
        let chain_head = id(2);
        let chain_tail = id(3);
        let actor = id(99);
        for (wid, summary) in [(old, "old"), (chain_head, "head"), (chain_tail, "tail")] {
            g.upsert(
                wid,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Todo,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor,
                    summary,
                },
            )
            .unwrap();
        }
        g.link_dep(chain_head, chain_tail, actor).unwrap();
        // Backdate `old` by 600s so with aging_secs = 60 its response ratio is
        // (1 + 10) * 1 = 11, overtaking fresh depth-1 chain_head (1 + 0) * 2 = 2.
        let now = WorkGraph::now();
        g.nodes.get_mut(&old).unwrap().updated_unix = now.saturating_sub(600);
        g.nodes.get_mut(&chain_head).unwrap().updated_unix = now;

        let plain = g.ready_view();
        assert_eq!(plain[0].id, chain_head);
        let aged = g.ready_view_hrrn(60);
        assert_eq!(aged[0].id, old);
    }

    #[test]
    fn fenced_heartbeat_rejects_wrong_actor_or_stale_gen_and_reports_leases() {
        let mut g = WorkGraph::default();
        let n = id(1);
        let w1 = id(10);
        let w2 = id(20);
        g.upsert(
            n,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: w1,
                summary: "fenced-work",
            },
        )
        .unwrap();
        let gen1 = g.claim(n, w1, None).unwrap();
        assert_eq!(g.heartbeat(n, w1, gen1).unwrap(), gen1);
        assert!(g.heartbeat(n, w2, gen1).is_err());
        assert!(g.heartbeat(n, w1, gen1 + 1).is_err());
        assert!(g.heartbeat(n, WorkId::ZERO, gen1).is_err());

        let leases = g.lease_diagnostics(900);
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].id, n);
        assert_eq!(leases[0].holder, w1);
        assert!(!leases[0].stale);
        assert!(leases[0].remaining_secs > 0);
    }

    /// A blocking cycle already stored is the same error a refused link
    /// returns. Advisory edges are not part of that walk.
    #[test]
    fn verify_reports_a_stored_blocking_cycle() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        upsert_ready(&mut g, a, "a");
        upsert_ready(&mut g, b, "b");
        g.link_edge(a, b, EdgeKind::Hard, id(9)).unwrap();
        g.link_edge(b, a, EdgeKind::Advisory, id(9)).unwrap();
        g.verify().expect("an advisory return is not a cycle");
        g.nodes.get_mut(&a).unwrap().dep_kinds[0] = EdgeKind::Hard;
        let err = g.verify().unwrap_err();
        assert_eq!(err, Fault::Cycle { node: a });
        assert_eq!(err.to_string(), format!("cycle involving {}", a.to_hex()));
    }

    fn assert_indexes_consistent(g: &WorkGraph) {
        let mut expected_rev: IdMap<Vec<WorkId>> = IdMap::default();
        let mut expected_claims: IdMap<Vec<WorkId>> = IdMap::default();
        for (&wid, node) in &g.nodes {
            for &dep in &node.deps {
                let list = expected_rev.entry(dep).or_default();
                if !list.contains(&wid) {
                    list.push(wid);
                }
            }
            if matches!(node.status, WorkStatus::Claimed | WorkStatus::Running) {
                expected_claims.entry(node.assignee).or_default().push(wid);
            }
        }
        assert_eq!(
            g.rev_deps.len(),
            expected_rev.len(),
            "rev_deps key count mismatch"
        );
        for (parent, mut want) in expected_rev {
            let mut got = g.rev_deps.get(&parent).cloned().unwrap_or_default();
            want.sort();
            got.sort();
            assert_eq!(
                got,
                want,
                "rev_deps mismatch for parent {}",
                parent.to_hex()
            );
        }
        assert_eq!(
            g.active_claims.len(),
            expected_claims.len(),
            "active_claims key count mismatch"
        );
        for (assignee, mut want) in expected_claims {
            let mut got = g.active_claims.get(&assignee).cloned().unwrap_or_default();
            want.sort();
            got.sort();
            assert_eq!(
                got,
                want,
                "active_claims mismatch for assignee {}",
                assignee.to_hex()
            );
        }
    }

    #[test]
    fn ready_with_depths_and_critical_depth_of_match_full_pass() {
        let mut g = WorkGraph::default();
        let actor = id(99);
        let a = id(1);
        let b = id(2);
        let c = id(3);
        let d = id(4);
        let e = id(5);
        for (wid, role) in [
            (a, WorkRole::Explore),
            (b, WorkRole::Implementor),
            (c, WorkRole::Verifier),
            (d, WorkRole::General),
            (e, WorkRole::Implementor),
        ] {
            g.upsert(
                wid,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Todo,
                    role,
                    parent: WorkId::ZERO,
                    actor,
                    summary: "node",
                },
            )
            .unwrap();
        }
        // Diamond a -> {b, c} -> d, plus advisory a -> e.
        g.link_edge(a, b, EdgeKind::Hard, actor).unwrap();
        g.link_edge(a, c, EdgeKind::Needs, actor).unwrap();
        g.link_edge(b, d, EdgeKind::Hard, actor).unwrap();
        g.link_edge(c, d, EdgeKind::Hard, actor).unwrap();
        g.link_edge(a, e, EdgeKind::Advisory, actor).unwrap();
        assert_indexes_consistent(&g);

        let full_depths = g.critical_depth();
        for wid in [a, b, c, d, e, id(999)] {
            assert_eq!(
                g.critical_depth_of(wid),
                full_depths.get(&wid).copied().unwrap_or(0),
                "critical_depth_of mismatch for {}",
                wid.to_hex()
            );
        }

        let ready_plain: Vec<(WorkId, u32)> = g
            .ready_view()
            .into_iter()
            .map(|n| (n.id, full_depths.get(&n.id).copied().unwrap_or(0)))
            .collect();
        let ready_depths: Vec<(WorkId, u32)> = g
            .ready_view_with_depths()
            .into_iter()
            .map(|(n, depth)| (n.id, depth))
            .collect();
        assert_eq!(ready_depths, ready_plain);

        let worker = id(42);
        let bal_plain: Vec<(WorkId, u32)> = g
            .ready_view_balanced(WorkRole::Implementor, worker, 1)
            .into_iter()
            .map(|n| (n.id, full_depths.get(&n.id).copied().unwrap_or(0)))
            .collect();
        let bal_depths: Vec<(WorkId, u32)> = g
            .ready_view_balanced_with_depths(WorkRole::Implementor, worker, 1)
            .into_iter()
            .map(|(n, depth)| (n.id, depth))
            .collect();
        assert_eq!(bal_depths, bal_plain);

        let hrrn_plain: Vec<(WorkId, u32)> = g
            .ready_view_hrrn(60)
            .into_iter()
            .map(|n| (n.id, full_depths.get(&n.id).copied().unwrap_or(0)))
            .collect();
        let hrrn_depths: Vec<(WorkId, u32)> = g
            .ready_view_hrrn_with_depths(60)
            .into_iter()
            .map(|(n, depth)| (n.id, depth))
            .collect();
        assert_eq!(hrrn_depths, hrrn_plain);

        // Complete `a` and verify terminal node still reports unfinished waiting_below.
        g.claim(a, worker, None).unwrap();
        g.complete(a, WorkStatus::Done, "done", worker, None)
            .unwrap();
        let full_after = g.critical_depth();
        assert_eq!(g.critical_depth_of(a), 2);
        assert_eq!(
            g.critical_depth_of(a),
            full_after.get(&a).copied().unwrap_or(0)
        );
        assert_indexes_consistent(&g);
    }

    #[test]
    fn indexes_stay_consistent_across_all_mutations_and_reload() {
        let dir = std::env::temp_dir().join(format!("claimdag-idx-consist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let c = id(3);
        let w1 = id(10);
        let w2 = id(20);
        let actor = id(99);
        upsert_ready(&mut g, a, "A");
        upsert_ready(&mut g, b, "B");
        upsert_ready(&mut g, c, "C");
        g.link_edge(a, b, EdgeKind::Hard, actor).unwrap();
        g.link_edge(b, c, EdgeKind::Hard, actor).unwrap();
        g.link_edge(a, c, EdgeKind::Advisory, actor).unwrap();
        assert_indexes_consistent(&g);

        g.claim(a, w1, None).unwrap();
        assert_indexes_consistent(&g);
        g.set_running(a, w1).unwrap();
        assert_indexes_consistent(&g);
        g.release(a, w1).unwrap();
        assert_indexes_consistent(&g);

        let (picked, _) = g.claim_next(w2, WorkRole::Unset, 1).unwrap();
        assert_eq!(picked, a);
        assert_indexes_consistent(&g);

        g.save_dir(&dir).unwrap();
        let mut reloaded = WorkGraph::open_dir(&dir).unwrap();
        assert_indexes_consistent(&reloaded);

        assert_eq!(reloaded.reclaim(0), vec![a]);
        assert_indexes_consistent(&reloaded);

        reloaded.claim(a, w1, None).unwrap();
        reloaded
            .complete(a, WorkStatus::Done, "finished", w1, None)
            .unwrap();
        assert_eq!(reloaded.get(b).unwrap().status, WorkStatus::Ready);
        assert_indexes_consistent(&reloaded);

        reloaded.unlink_dep(a, c, actor).unwrap();
        reloaded.reopen(a, actor).unwrap();
        assert_indexes_consistent(&reloaded);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn weight_and_resources_roundtrip_and_omit_sidecar_when_default() {
        let dir = std::env::temp_dir().join(format!("claimdag-sched-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let actor = id(99);

        // Default nodes do not write schedule.tsv.
        upsert_ready(&mut g, a, "default node");
        assert_eq!(g.get(a).unwrap().weight, 1);
        assert!(g.get(a).unwrap().resources.is_empty());
        g.save_dir(&dir).unwrap();
        assert!(!dir.join(SCHEDULE_FILE).exists());

        // Setting custom weight and resources persists to schedule.tsv.
        g.upsert_with_schedule(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Implementor,
                parent: WorkId::ZERO,
                actor,
                summary: "weighted scoped node",
            },
            Some(5),
            Some(vec![
                "path:crates/foo\\bar".to_string(),
                "lock:db\tprimary".to_string(),
                "path:crates/foo\\bar".to_string(),
                "   ".to_string(),
            ]),
        )
        .unwrap();
        assert_eq!(g.get(b).unwrap().weight, 5);
        assert_eq!(
            g.get(b).unwrap().resources,
            vec!["path:crates/foo\\bar", "lock:db\tprimary"]
        );
        g.save_dir(&dir).unwrap();
        assert!(dir.join(SCHEDULE_FILE).is_file());

        // Plain upsert without schedule args keeps weight and resources intact.
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Unset,
                status: WorkStatus::Ready,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor,
                summary: "updated summary",
            },
        )
        .unwrap();
        g.save_dir(&dir).unwrap();

        let loaded = WorkGraph::open_dir(&dir).unwrap();
        let loaded_a = loaded.get(a).unwrap();
        assert_eq!(loaded_a.weight, 1);
        assert!(loaded_a.resources.is_empty());
        let loaded_b = loaded.get(b).unwrap();
        assert_eq!(loaded_b.summary, "updated summary");
        assert_eq!(loaded_b.weight, 5);
        assert_eq!(
            loaded_b.resources,
            vec!["path:crates/foo\\bar", "lock:db\tprimary"]
        );

        // Resetting back to defaults removes schedule.tsv on save.
        let mut loaded = loaded;
        loaded.set_weight(b, 1, actor).unwrap();
        loaded.set_resources(b, Vec::new(), actor).unwrap();
        loaded.save_dir(&dir).unwrap();
        assert!(!dir.join(SCHEDULE_FILE).exists());

        // Validation checks.
        assert!(loaded.set_weight(b, 0, actor).is_err());
        assert!(loaded
            .upsert_with_schedule(
                WorkId::ZERO,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Ready,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor,
                    summary: "bad weight",
                },
                Some(0),
                None,
            )
            .is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopen_demotes_dependents_and_release_does_not_leave_them_ready() {
        let mut g = WorkGraph::default();
        let a = id(1);
        let b = id(2);
        let holder = id(10);
        upsert_ready(&mut g, a, "A");
        g.upsert(
            b,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: holder,
                summary: "B",
            },
        )
        .unwrap();
        g.link_dep(a, b, holder).unwrap();
        g.claim(a, holder, None).unwrap();
        g.complete(a, WorkStatus::Done, "done", holder, None)
            .unwrap();
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Ready);
        g.claim(b, holder, None).unwrap();
        g.reopen(a, holder).unwrap();
        assert_eq!(g.get(a).unwrap().status, WorkStatus::Ready);
        assert_eq!(
            g.get(b).unwrap().status,
            WorkStatus::Claimed,
            "a live claim stays held when its dependency is reopened"
        );
        g.release(b, holder).unwrap();
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Todo);
        assert!(g.ready_view().iter().all(|n| n.id != b));
        assert!(g.claim(b, holder, None).is_err());
        g.claim(a, holder, None).unwrap();
        g.complete(a, WorkStatus::Done, "again", holder, None)
            .unwrap();
        assert_eq!(g.get(b).unwrap().status, WorkStatus::Ready);
        assert_indexes_consistent(&g);
    }

    #[test]
    fn a_duplicate_snapshot_is_not_loaded_for_writing() {
        let dir = std::env::temp_dir().join(format!("claimdag-dup-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let node = WorkNode {
            id: id(1),
            kind: WorkKind::Task,
            status: WorkStatus::Ready,
            role: WorkRole::Unset,
            assignee: WorkId::ZERO,
            parent: WorkId::ZERO,
            deps: Vec::new(),
            dep_kinds: Vec::new(),
            cas_gen: 1,
            created_unix: 1,
            updated_unix: 1,
            finished_unix: 0,
            summary: "once".into(),
            archived: false,
            weight: 1,
            resources: Vec::new(),
        };
        let bytes = crate::snap::encode_nodes_capnp(&[&node, &node]).unwrap();
        let path = dir.join(crate::snap::SNAP_BIN);
        std::fs::write(&path, &bytes).unwrap();
        let err = WorkGraph::open_dir(&dir).unwrap_err();
        assert!(err.to_string().contains("duplicate id"), "{err}");
        assert!(WorkGraph::load_for_write(&dir).is_err());
        assert!(WorkGraph::load_dir(&dir).list().is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_schedule_sidecar_does_not_become_default_weights() {
        let dir = std::env::temp_dir().join(format!("claimdag-bad-sched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = WorkGraph::default();
        let a = id(1);
        g.upsert_with_schedule(
            a,
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Ready,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "weighted",
            },
            Some(5),
            Some(vec!["path:crates/a".into()]),
        )
        .unwrap();
        g.save_dir(&dir).unwrap();
        let snap = std::fs::read(dir.join(crate::snap::SNAP_BIN)).unwrap();
        std::fs::write(dir.join(SCHEDULE_FILE), b"not-a-schedule\n").unwrap();
        let err = WorkGraph::open_dir(&dir).unwrap_err();
        assert!(err.to_string().contains("unsupported format"), "{err}");
        assert!(WorkGraph::load_for_write(&dir).is_err());
        assert!(WorkGraph::load_dir(&dir).get(a).is_none());
        assert_eq!(
            std::fs::read(dir.join(crate::snap::SNAP_BIN)).unwrap(),
            snap
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_crashed_commit_is_finished_on_the_next_open() {
        let dir = std::env::temp_dir().join(format!("claimdag-commit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = WorkGraph::default();
        let a = id(1);
        upsert_ready(&mut g, a, "before");
        g.save_dir(&dir).unwrap();
        let before = crate::snap::read_bin(&dir).unwrap();
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Unset,
                status: WorkStatus::Ready,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "after",
            },
        )
        .unwrap();
        g.set_weight(a, 4, id(9)).unwrap();
        g.publish_snapshot(&dir).unwrap();
        let still = crate::snap::read_bin(&dir).unwrap();
        assert_eq!(still.2[0].summary, before.2[0].summary);
        assert!(!dir.join(SCHEDULE_FILE).is_file());
        assert!(dir.join(COMMIT_FILE).is_file());
        let loaded = WorkGraph::open_dir(&dir).unwrap();
        assert_eq!(loaded.get(a).unwrap().summary, "after");
        assert_eq!(loaded.get(a).unwrap().weight, 4);
        assert!(!dir.join(COMMIT_FILE).exists());
        assert!(dir.join(SCHEDULE_FILE).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_garbage_commit_file_refuses_the_open_and_keeps_the_snapshot() {
        let dir = std::env::temp_dir().join(format!("claimdag-bad-commit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = WorkGraph::default();
        upsert_ready(&mut g, id(1), "kept");
        g.save_dir(&dir).unwrap();
        let snap = std::fs::read(dir.join(crate::snap::SNAP_BIN)).unwrap();
        std::fs::write(dir.join(COMMIT_FILE), b"garbage\n").unwrap();
        let err = WorkGraph::open_dir(&dir).unwrap_err();
        assert!(err.to_string().contains("unsupported format"), "{err}");
        assert_eq!(
            std::fs::read(dir.join(crate::snap::SNAP_BIN)).unwrap(),
            snap
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Several readers can finish one crashed commit. The reader that loses
    /// the unlink must not report a failed save: the snapshot is already
    /// committed. A writer that already holds the directory lock recovers
    /// and saves without locking a second time.
    #[test]
    fn concurrent_readers_finish_one_commit_and_a_missing_unlink_is_success() {
        let dir = std::env::temp_dir().join(format!("claimdag-commit-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut g = WorkGraph::default();
        let a = id(1);
        upsert_ready(&mut g, a, "before");
        g.save_dir(&dir).unwrap();
        g.upsert(
            a,
            WorkFields {
                kind: WorkKind::Unset,
                status: WorkStatus::Ready,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: id(9),
                summary: "after",
            },
        )
        .unwrap();
        g.publish_snapshot(&dir).unwrap();
        assert!(dir.join(COMMIT_FILE).is_file());

        let mut threads = Vec::new();
        for n in 0..8 {
            let path = dir.clone();
            threads.push(std::thread::spawn(move || {
                if n % 2 == 0 {
                    WorkGraph::open_dir(&path)
                        .map(|loaded| loaded.get(a).unwrap().summary.clone())
                        .map_err(|err| err.to_string())
                } else {
                    recover_commit(&path)?;
                    WorkGraph::load_dir(&path)
                        .get(a)
                        .map(|node| node.summary.clone())
                        .ok_or_else(|| "load_dir dropped the committed node".to_string())
                }
            }));
        }
        for thread in threads {
            let summary = thread.join().unwrap().unwrap();
            assert_eq!(summary, "after");
        }
        assert!(!dir.join(COMMIT_FILE).exists());
        let snap = std::fs::read(dir.join(crate::snap::SNAP_BIN)).unwrap();

        // The record is already gone. Finishing again, and unlinking a
        // commit file that is not there, are both success.
        recover_commit(&dir).unwrap();
        recover_commit_locked(&dir).unwrap();
        remove_commit_file(&dir.join(COMMIT_FILE)).unwrap();
        assert_eq!(
            std::fs::read(dir.join(crate::snap::SNAP_BIN)).unwrap(),
            snap
        );

        // Plant the commit and delete it after the renames, which is the
        // lost unlink. The locked finish must still succeed.
        g.publish_snapshot(&dir).unwrap();
        let pending = dir.join(COMMIT_FILE);
        let text = std::fs::read_to_string(&pending).unwrap();
        let bin = text
            .lines()
            .find_map(|line| line.strip_prefix("bin "))
            .unwrap();
        apply_rename(&dir, bin, crate::snap::SNAP_BIN).unwrap();
        std::fs::remove_file(&pending).unwrap();
        recover_commit_locked(&dir).unwrap();
        remove_commit_file(&pending).unwrap();
        assert!(!pending.exists());

        g.publish_snapshot(&dir).unwrap();
        {
            let _lock = crate::lock::lock_dir(&dir).unwrap();
            let loaded = WorkGraph::load_for_write(&dir).unwrap();
            assert_eq!(loaded.get(a).unwrap().summary, "after");
            assert!(!dir.join(COMMIT_FILE).exists());
            loaded.save_dir(&dir).unwrap();
            assert!(!dir.join(COMMIT_FILE).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
