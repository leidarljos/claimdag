//! Unpacked Cap'n snapshot. Hosts mmap `work.bin`.

use std::fs::File;
use std::io::{BufWriter, Cursor, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use capnp::message::{Builder, HeapAllocator, ReaderOptions};
use capnp::serialize;
use memmap2::Mmap;

use crate::claimdag_capnp;
use crate::graph::{EdgeKind, WorkKind, WorkNode, WorkRole, WorkStatus, FORMAT_V1};
use crate::id::WorkId;

pub const SNAP_BIN: &str = "work.bin";

const MAX_TRAVERSAL_WORDS: usize = 64 * 1024 * 1024;
const MAX_NESTING_LIMIT: i32 = 64;

static SNAP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn reader_options() -> ReaderOptions {
    let mut opts = ReaderOptions::new();
    opts.traversal_limit_in_words(Some(MAX_TRAVERSAL_WORDS))
        .nesting_limit(MAX_NESTING_LIMIT);
    opts
}

fn build_snap_message(
    next_seq: u64,
    mint_seq: u64,
    nodes: &[&WorkNode],
) -> Result<Builder<HeapAllocator>, String> {
    let count = u32::try_from(nodes.len())
        .map_err(|_| format!("snapshot has too many nodes ({})", nodes.len()))?;
    // Pre-size the first segment so the whole snapshot fits in one contiguous
    // Cap'n Proto segment with no chained allocations or far pointers.
    let est_words = (nodes.len() * 24 + 128).min(u32::MAX as usize) as u32;
    let mut message = Builder::new(HeapAllocator::new().first_segment_words(est_words));
    // A snapshot whose edges are all hard is written with the schema from
    // before `depKinds`. The field is then absent, which reads back as hard,
    // and the bytes stay the ones that schema wrote. A kind other than hard
    // is a new field on the node, ordinal 13, and does not move `deps`.
    let widened = nodes
        .iter()
        .any(|n| n.dep_kinds.iter().any(|kind| *kind != EdgeKind::Hard));
    if widened {
        let mut snap = message.init_root::<claimdag_capnp::snap::Builder>();
        snap.set_format(FORMAT_V1);
        snap.set_next_seq(next_seq);
        snap.set_mint_seq(mint_seq);
        let mut list = snap.init_nodes(count);
        for (i, n) in nodes.iter().enumerate() {
            fill_node(list.reborrow().get(i as u32), n)?;
        }
    } else {
        let mut snap = message.init_root::<crate::claimdag_capnp_hard::snap::Builder>();
        snap.set_format(FORMAT_V1);
        snap.set_next_seq(next_seq);
        snap.set_mint_seq(mint_seq);
        let mut list = snap.init_nodes(count);
        for (i, n) in nodes.iter().enumerate() {
            fill_node_hard(list.reborrow().get(i as u32), n)?;
        }
    }
    Ok(message)
}

/// Encode a slice of nodes as a binary Cap'n Proto `Snap` message.
pub fn encode_nodes_capnp(nodes: &[&WorkNode]) -> Result<Vec<u8>, String> {
    let message = build_snap_message(0, 0, nodes)?;
    let mut buf = Vec::new();
    serialize::write_message(&mut buf, &message).map_err(|e| e.to_string())?;
    Ok(buf)
}

/// Decode a binary Cap'n Proto `Snap` message back into its nodes.
pub fn decode_nodes_capnp(bytes: &[u8]) -> Result<Vec<WorkNode>, String> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), reader_options())
        .map_err(|e| e.to_string())?;
    let snap = reader
        .get_root::<claimdag_capnp::snap::Reader>()
        .map_err(|e| e.to_string())?;
    let list = snap.get_nodes().map_err(|e| e.to_string())?;
    let mut nodes = Vec::with_capacity(list.len() as usize);
    for n in list.iter() {
        nodes.push(node_from_reader(n)?);
    }
    Ok(nodes)
}

/// Encode a single node as a binary Cap'n Proto `Node` message.
pub fn encode_node_capnp(node: &WorkNode) -> Result<Vec<u8>, String> {
    let mut message = Builder::new(HeapAllocator::new());
    {
        let root = message.init_root::<claimdag_capnp::node::Builder>();
        fill_node(root, node)?;
    }
    let mut buf = Vec::new();
    serialize::write_message(&mut buf, &message).map_err(|e| e.to_string())?;
    Ok(buf)
}

/// Decode a single binary Cap'n Proto `Node` message.
pub fn decode_node_capnp(bytes: &[u8]) -> Result<WorkNode, String> {
    let reader = serialize::read_message(&mut Cursor::new(bytes), reader_options())
        .map_err(|e| e.to_string())?;
    let root = reader
        .get_root::<claimdag_capnp::node::Reader>()
        .map_err(|e| e.to_string())?;
    node_from_reader(root)
}

pub fn write_bin(
    dir: &Path,
    next_seq: u64,
    mint_seq: u64,
    nodes: &[&WorkNode],
) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(SNAP_BIN);
    let seq = SNAP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("{SNAP_BIN}.{}.{seq}.tmp", std::process::id()));
    let message = build_snap_message(next_seq, mint_seq, nodes)?;
    let write_res = (|| -> Result<(), String> {
        let f = File::create(&tmp).map_err(|e| e.to_string())?;
        let mut bw = BufWriter::with_capacity(64 * 1024, f);
        serialize::write_message(&mut bw, &message).map_err(|e| e.to_string())?;
        bw.flush().map_err(|e| e.to_string())?;
        let f = bw.into_inner().map_err(|e| e.into_error().to_string())?;
        // The bytes reach the disk before the name moves, and the directory
        // entry after, so a crash leaves the old snapshot or the new one and
        // never a renamed file that is still empty.
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| e.to_string())?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

pub fn read_bin(dir: &Path) -> Result<(u64, u64, Vec<WorkNode>), String> {
    let path = dir.join(SNAP_BIN);
    let file = File::open(&path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    if len == 0 {
        return Err(format!("{}: empty snapshot file", path.display()));
    }
    let map = unsafe { Mmap::map(&file).map_err(|e| e.to_string())? };
    let mut slice: &[u8] = &map;
    let reader = serialize::read_message_from_flat_slice(&mut slice, reader_options())
        .map_err(|e| e.to_string())?;
    let snap = reader
        .get_root::<claimdag_capnp::snap::Reader>()
        .map_err(|e| e.to_string())?;
    let next_seq = snap.get_next_seq();
    let mint_seq = snap.get_mint_seq();
    let list = snap.get_nodes().map_err(|e| e.to_string())?;
    let mut nodes = Vec::with_capacity(list.len() as usize);
    for n in list.iter() {
        nodes.push(node_from_reader(n)?);
    }
    Ok((next_seq, mint_seq, nodes))
}

fn fill_id(mut b: claimdag_capnp::work_id::Builder<'_>, id: WorkId) {
    b.set_hi(id.hi);
    b.set_lo(id.lo);
}

fn fill_node(mut b: claimdag_capnp::node::Builder<'_>, n: &WorkNode) -> Result<(), String> {
    fill_id(b.reborrow().init_id(), n.id);
    b.set_kind(kind_to_cap(n.kind));
    b.set_status(status_to_cap(n.status));
    b.set_role(role_to_cap(n.role));
    fill_id(b.reborrow().init_assignee(), n.assignee);
    fill_id(b.reborrow().init_parent(), n.parent);
    {
        let dep_count = u32::try_from(n.deps.len()).map_err(|_| {
            format!(
                "node {} has too many deps ({})",
                n.id.to_hex(),
                n.deps.len()
            )
        })?;
        let mut deps = b.reborrow().init_deps(dep_count);
        for (i, d) in n.deps.iter().enumerate() {
            fill_id(deps.reborrow().get(i as u32), *d);
        }
    }
    b.set_cas_gen(n.cas_gen);
    b.set_created_unix(n.created_unix);
    b.set_updated_unix(n.updated_unix);
    b.set_finished_unix(n.finished_unix);
    b.set_summary(n.summary.as_str());
    b.set_archived(n.archived);
    if n.dep_kinds.iter().any(|kind| *kind != EdgeKind::Hard) {
        let dep_count = u32::try_from(n.deps.len()).map_err(|_| {
            format!(
                "node {} has too many deps ({})",
                n.id.to_hex(),
                n.deps.len()
            )
        })?;
        let mut kinds = b.reborrow().init_dep_kinds(dep_count);
        for (i, _) in n.deps.iter().enumerate() {
            kinds.set(i as u32, edge_to_cap(n.kind_at(i)));
        }
    }
    Ok(())
}

/// The node layout from before `depKinds`, so a hard-only save matches it.
fn fill_node_hard(
    mut b: crate::claimdag_capnp_hard::node::Builder<'_>,
    n: &WorkNode,
) -> Result<(), String> {
    fill_id_hard(b.reborrow().init_id(), n.id);
    b.set_kind(kind_to_hard(n.kind));
    b.set_status(status_to_hard(n.status));
    b.set_role(role_to_hard(n.role));
    fill_id_hard(b.reborrow().init_assignee(), n.assignee);
    fill_id_hard(b.reborrow().init_parent(), n.parent);
    {
        let dep_count = u32::try_from(n.deps.len()).map_err(|_| {
            format!(
                "node {} has too many deps ({})",
                n.id.to_hex(),
                n.deps.len()
            )
        })?;
        let mut deps = b.reborrow().init_deps(dep_count);
        for (i, d) in n.deps.iter().enumerate() {
            fill_id_hard(deps.reborrow().get(i as u32), *d);
        }
    }
    b.set_cas_gen(n.cas_gen);
    b.set_created_unix(n.created_unix);
    b.set_updated_unix(n.updated_unix);
    b.set_finished_unix(n.finished_unix);
    b.set_summary(n.summary.as_str());
    b.set_archived(n.archived);
    Ok(())
}

fn fill_id_hard(mut b: crate::claimdag_capnp_hard::work_id::Builder<'_>, id: WorkId) {
    b.set_hi(id.hi);
    b.set_lo(id.lo);
}

fn id_from_reader(r: claimdag_capnp::work_id::Reader<'_>) -> WorkId {
    WorkId {
        hi: r.get_hi(),
        lo: r.get_lo(),
    }
}

fn node_from_reader(r: claimdag_capnp::node::Reader<'_>) -> Result<WorkNode, String> {
    let id = id_from_reader(r.get_id().map_err(|e| e.to_string())?);
    let assignee = id_from_reader(r.get_assignee().map_err(|e| e.to_string())?);
    let parent = id_from_reader(r.get_parent().map_err(|e| e.to_string())?);
    let deps_r = r.get_deps().map_err(|e| e.to_string())?;
    let mut deps = Vec::with_capacity(deps_r.len() as usize);
    for d in deps_r.iter() {
        deps.push(id_from_reader(d));
    }
    // Missing `depKinds`, or a short list, is hard. The ordinal was added;
    // an old file has no such word.
    let kinds_r = r.get_dep_kinds().map_err(|e| e.to_string())?;
    if kinds_r.len() as usize > deps.len() {
        return Err("snapshot: edge kinds longer than deps".into());
    }
    let mut dep_kinds = Vec::with_capacity(deps.len());
    for i in 0..kinds_r.len() {
        let kind = kinds_r
            .get(i)
            .map_err(|e| format!("snapshot: bad edge kind {e:?}"))?;
        dep_kinds.push(edge_from_cap(kind));
    }
    dep_kinds.resize(deps.len(), EdgeKind::Hard);
    let summary = r
        .get_summary()
        .map_err(|e| e.to_string())?
        .to_string()
        .map_err(|e| e.to_string())?;
    Ok(WorkNode {
        id,
        kind: kind_from_cap(r.get_kind().map_err(|e| e.to_string())?),
        status: status_from_cap(r.get_status().map_err(|e| e.to_string())?),
        role: role_from_cap(r.get_role().map_err(|e| e.to_string())?),
        assignee,
        parent,
        deps,
        dep_kinds,
        cas_gen: r.get_cas_gen(),
        created_unix: r.get_created_unix(),
        updated_unix: r.get_updated_unix(),
        finished_unix: r.get_finished_unix(),
        summary,
        archived: r.get_archived(),
        weight: 1,
        resources: Vec::new(),
    })
}

fn kind_to_cap(k: WorkKind) -> claimdag_capnp::Kind {
    match k {
        WorkKind::Unset => claimdag_capnp::Kind::Unset,
        WorkKind::Goal => claimdag_capnp::Kind::Goal,
        WorkKind::Step => claimdag_capnp::Kind::Step,
        WorkKind::Task => claimdag_capnp::Kind::Task,
        WorkKind::Molecule => claimdag_capnp::Kind::Molecule,
    }
}

fn kind_from_cap(k: claimdag_capnp::Kind) -> WorkKind {
    match k {
        claimdag_capnp::Kind::Unset => WorkKind::Unset,
        claimdag_capnp::Kind::Goal => WorkKind::Goal,
        claimdag_capnp::Kind::Step => WorkKind::Step,
        claimdag_capnp::Kind::Task => WorkKind::Task,
        claimdag_capnp::Kind::Molecule => WorkKind::Molecule,
    }
}

fn status_to_cap(s: WorkStatus) -> claimdag_capnp::Status {
    match s {
        WorkStatus::Todo => claimdag_capnp::Status::Todo,
        WorkStatus::Ready => claimdag_capnp::Status::Ready,
        WorkStatus::Claimed => claimdag_capnp::Status::Claimed,
        WorkStatus::Running => claimdag_capnp::Status::Running,
        WorkStatus::Blocked => claimdag_capnp::Status::Blocked,
        WorkStatus::Done => claimdag_capnp::Status::Done,
        WorkStatus::Failed => claimdag_capnp::Status::Failed,
        WorkStatus::Cancelled => claimdag_capnp::Status::Cancelled,
    }
}

fn status_from_cap(s: claimdag_capnp::Status) -> WorkStatus {
    match s {
        claimdag_capnp::Status::Todo => WorkStatus::Todo,
        claimdag_capnp::Status::Ready => WorkStatus::Ready,
        claimdag_capnp::Status::Claimed => WorkStatus::Claimed,
        claimdag_capnp::Status::Running => WorkStatus::Running,
        claimdag_capnp::Status::Blocked => WorkStatus::Blocked,
        claimdag_capnp::Status::Done => WorkStatus::Done,
        claimdag_capnp::Status::Failed => WorkStatus::Failed,
        claimdag_capnp::Status::Cancelled => WorkStatus::Cancelled,
    }
}

fn role_to_cap(r: WorkRole) -> claimdag_capnp::Role {
    match r {
        WorkRole::Unset => claimdag_capnp::Role::Unset,
        WorkRole::Explore => claimdag_capnp::Role::Explore,
        WorkRole::Architect => claimdag_capnp::Role::Architect,
        WorkRole::Implementor => claimdag_capnp::Role::Implementor,
        WorkRole::Verifier => claimdag_capnp::Role::Verifier,
        WorkRole::Orchestrator => claimdag_capnp::Role::Orchestrator,
        WorkRole::General => claimdag_capnp::Role::General,
    }
}

fn edge_to_cap(k: EdgeKind) -> claimdag_capnp::EdgeKind {
    match k {
        EdgeKind::Hard => claimdag_capnp::EdgeKind::Hard,
        EdgeKind::Needs => claimdag_capnp::EdgeKind::Needs,
        EdgeKind::Pin => claimdag_capnp::EdgeKind::Pin,
        EdgeKind::History => claimdag_capnp::EdgeKind::History,
        EdgeKind::Advisory => claimdag_capnp::EdgeKind::Advisory,
    }
}

fn edge_from_cap(k: claimdag_capnp::EdgeKind) -> EdgeKind {
    match k {
        claimdag_capnp::EdgeKind::Hard => EdgeKind::Hard,
        claimdag_capnp::EdgeKind::Needs => EdgeKind::Needs,
        claimdag_capnp::EdgeKind::Pin => EdgeKind::Pin,
        claimdag_capnp::EdgeKind::History => EdgeKind::History,
        claimdag_capnp::EdgeKind::Advisory => EdgeKind::Advisory,
    }
}

fn kind_to_hard(k: WorkKind) -> crate::claimdag_capnp_hard::Kind {
    match k {
        WorkKind::Unset => crate::claimdag_capnp_hard::Kind::Unset,
        WorkKind::Goal => crate::claimdag_capnp_hard::Kind::Goal,
        WorkKind::Step => crate::claimdag_capnp_hard::Kind::Step,
        WorkKind::Task => crate::claimdag_capnp_hard::Kind::Task,
        WorkKind::Molecule => crate::claimdag_capnp_hard::Kind::Molecule,
    }
}

fn status_to_hard(s: WorkStatus) -> crate::claimdag_capnp_hard::Status {
    match s {
        WorkStatus::Todo => crate::claimdag_capnp_hard::Status::Todo,
        WorkStatus::Ready => crate::claimdag_capnp_hard::Status::Ready,
        WorkStatus::Claimed => crate::claimdag_capnp_hard::Status::Claimed,
        WorkStatus::Running => crate::claimdag_capnp_hard::Status::Running,
        WorkStatus::Blocked => crate::claimdag_capnp_hard::Status::Blocked,
        WorkStatus::Done => crate::claimdag_capnp_hard::Status::Done,
        WorkStatus::Failed => crate::claimdag_capnp_hard::Status::Failed,
        WorkStatus::Cancelled => crate::claimdag_capnp_hard::Status::Cancelled,
    }
}

fn role_to_hard(r: WorkRole) -> crate::claimdag_capnp_hard::Role {
    match r {
        WorkRole::Unset => crate::claimdag_capnp_hard::Role::Unset,
        WorkRole::Explore => crate::claimdag_capnp_hard::Role::Explore,
        WorkRole::Architect => crate::claimdag_capnp_hard::Role::Architect,
        WorkRole::Implementor => crate::claimdag_capnp_hard::Role::Implementor,
        WorkRole::Verifier => crate::claimdag_capnp_hard::Role::Verifier,
        WorkRole::Orchestrator => crate::claimdag_capnp_hard::Role::Orchestrator,
        WorkRole::General => crate::claimdag_capnp_hard::Role::General,
    }
}

fn role_from_cap(r: claimdag_capnp::Role) -> WorkRole {
    match r {
        claimdag_capnp::Role::Unset => WorkRole::Unset,
        claimdag_capnp::Role::Explore => WorkRole::Explore,
        claimdag_capnp::Role::Architect => WorkRole::Architect,
        claimdag_capnp::Role::Implementor => WorkRole::Implementor,
        claimdag_capnp::Role::Verifier => WorkRole::Verifier,
        claimdag_capnp::Role::Orchestrator => WorkRole::Orchestrator,
        claimdag_capnp::Role::General => WorkRole::General,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_snapshot_returns_clear_error_and_capnp_round_trips() {
        let dir = std::env::temp_dir().join(format!("claimdag-empty-snap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SNAP_BIN), b"").unwrap();
        let err = read_bin(&dir).unwrap_err();
        assert!(err.contains("empty snapshot"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);

        let node = WorkNode {
            id: WorkId { hi: 1, lo: 2 },
            kind: WorkKind::Task,
            status: WorkStatus::Ready,
            role: WorkRole::Implementor,
            assignee: WorkId::ZERO,
            parent: WorkId::ZERO,
            deps: vec![WorkId { hi: 3, lo: 4 }],
            dep_kinds: Vec::new(),
            cas_gen: 7,
            created_unix: 100,
            updated_unix: 200,
            finished_unix: 0,
            summary: "capnp wire".into(),
            archived: false,
            weight: 1,
            resources: Vec::new(),
        };
        let one = encode_node_capnp(&node).unwrap();
        let back_one = decode_node_capnp(&one).unwrap();
        assert_eq!(back_one.id, node.id);
        assert_eq!(back_one.summary, "capnp wire");
        assert_eq!(back_one.deps, node.deps);

        let many = encode_nodes_capnp(&[&node]).unwrap();
        let back_many = decode_nodes_capnp(&many).unwrap();
        assert_eq!(back_many.len(), 1);
        assert_eq!(back_many[0].id, node.id);
    }
}
