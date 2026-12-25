//! claimdag: CAS claim/complete on a DAG.
//!
//! Only the host process writes the graph. The snapshot is `work.bin`, an
//! unpacked Cap'n Proto message that readers map.

mod claimdag_capnp;
// The schema before edge kinds. Writing through it leaves `depKinds` off
// the wire, which is that field's default, so a hard-only snapshot keeps
// the bytes it had.
#[allow(dead_code)]
mod claimdag_capnp_hard;
mod cpm;
mod graph;
mod id;
mod label;
mod seat;
mod snap;

pub use cpm::{
    ClaimShard, ClaimWait, ClaimWave, ClaimWavePlan, LeaseStatus, NodeSchedule, ScheduleReport,
};
pub use graph::DEFAULT_LEASE_SECS;
pub use graph::{
    role_affinity_tier, Absent, EdgeKind, Fault, WorkFields, WorkGraph, WorkKind, WorkLedgerEntry,
    WorkNode, WorkRole, WorkStatus, CYCLE_EXIT, SCHEDULE_FILE, SNAP_FILE,
};
pub use id::{mint_work_id, WorkId};
pub use label::{append as append_warn, emit as emit_warn, line as warn_line, FILE as WARN_LOG};
pub use seat::{locate, resolve_dir, Located};
pub use snap::{
    decode_node_capnp, decode_nodes_capnp, encode_node_capnp, encode_nodes_capnp, SNAP_BIN,
};

pub mod lock;
pub use lock::lock_dir;
