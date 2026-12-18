//! `list` keeps nodes by status, assignee and kind, then `-n`.
//! Text, JSON and Cap'n Proto all print that same set.

use std::path::Path;
use std::process::{Command, Output};

const SEAT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SEAT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const NOBODY: &str = "00000000000000000000000000000000";

fn claimdag(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_claimdag"))
        .arg("--dir")
        .arg(dir)
        .args(args)
        .output()
        .expect("run claimdag")
}

fn claimdag_bare(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_claimdag"))
        .args(args)
        .output()
        .expect("run claimdag")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn upsert(dir: &Path, args: &[&str]) -> String {
    let mut full = vec!["upsert"];
    full.extend_from_slice(args);
    let out = claimdag(dir, &full);
    assert_eq!(out.status.code(), Some(0), "upsert: {}", stderr(&out));
    stdout(&out)
}

fn ok(dir: &Path, args: &[&str]) -> Output {
    let out = claimdag(dir, args);
    assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
    out
}

struct Row {
    id: String,
    status: String,
    kind: String,
    assignee: String,
    summary: String,
    archived: bool,
}

fn sample(dir: &Path) -> Vec<Row> {
    let blocker = upsert(
        dir,
        &[
            "--kind",
            "molecule",
            "--status",
            "ready",
            "--summary",
            "blocker",
        ],
    );
    let waiting = upsert(
        dir,
        &["--kind", "step", "--status", "todo", "--summary", "waiting"],
    );
    let _ = ok(dir, &["link", &blocker, &waiting]);
    let stuck = upsert(
        dir,
        &["--kind", "goal", "--status", "todo", "--summary", "stuck"],
    );
    let _ = ok(dir, &["link", &blocker, &stuck]);
    let _ = upsert(
        dir,
        &["--id", &stuck, "--status", "blocked", "--summary", "stuck"],
    );
    let archived_done = upsert(
        dir,
        &[
            "--kind",
            "goal",
            "--status",
            "ready",
            "--summary",
            "archived-done",
        ],
    );
    let _ = ok(dir, &["claim", &archived_done, "--assignee", SEAT_A]);
    let _ = ok(
        dir,
        &["complete", &archived_done, "--status", "done", "--force"],
    );
    let _ = ok(dir, &["archive", &archived_done]);
    let held_a = upsert(
        dir,
        &["--kind", "task", "--status", "ready", "--summary", "held-a"],
    );
    let _ = ok(dir, &["claim", &held_a, "--assignee", SEAT_A]);
    let held_b = upsert(
        dir,
        &[
            "--kind",
            "unset",
            "--status",
            "ready",
            "--summary",
            "held-b",
        ],
    );
    let _ = ok(dir, &["claim", &held_b, "--assignee", SEAT_B]);
    let finished = upsert(
        dir,
        &[
            "--kind",
            "task",
            "--status",
            "ready",
            "--summary",
            "finished",
        ],
    );
    let _ = ok(dir, &["complete", &finished, "--status", "done", "--force"]);
    let failed = upsert(
        dir,
        &[
            "--kind",
            "step",
            "--status",
            "ready",
            "--summary",
            "failed-one",
        ],
    );
    let _ = ok(dir, &["complete", &failed, "--status", "failed", "--force"]);
    let archived = upsert(
        dir,
        &[
            "--kind",
            "goal",
            "--status",
            "ready",
            "--summary",
            "archived-one",
        ],
    );
    let _ = ok(
        dir,
        &["complete", &archived, "--status", "cancelled", "--force"],
    );
    let _ = ok(dir, &["archive", &archived]);
    let rows = rows_of(&ok(dir, &["list", "--json", "--all"]));
    assert!(
        rows.iter()
            .any(|row| row.summary == "waiting" && row.status == "todo"),
        "waiting should stay todo: {}",
        summaries(&rows)
    );
    assert!(
        rows.iter()
            .any(|row| row.summary == "stuck" && row.status == "blocked"),
        "stuck should stay blocked: {}",
        summaries(&rows)
    );
    rows
}

fn summaries(rows: &[Row]) -> String {
    rows.iter()
        .map(|row| format!("{}={}", row.summary, row.status))
        .collect::<Vec<_>>()
        .join(" ")
}

fn rows_of(out: &Output) -> Vec<Row> {
    json_objects(&stdout(out))
        .into_iter()
        .map(|obj| Row {
            id: json_string(obj, "id"),
            status: json_string(obj, "status"),
            kind: json_string(obj, "kind"),
            assignee: json_string(obj, "assignee"),
            summary: json_string(obj, "summary"),
            archived: json_bool(obj, "archived"),
        })
        .collect()
}

fn json_objects(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        let start = i;
        let mut depth = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    i += 1;
                    if depth == 0 {
                        out.push(&text[start..i]);
                        break;
                    }
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
    }
    out
}

fn json_string(obj: &str, key: &str) -> String {
    let pat = format!("\"{key}\":\"");
    let at = obj
        .find(&pat)
        .unwrap_or_else(|| panic!("no {key} in {obj}"));
    let rest = &obj[at + pat.len()..];
    let end = rest
        .find('"')
        .unwrap_or_else(|| panic!("open {key} in {obj}"));
    rest[..end].to_string()
}

fn json_bool(obj: &str, key: &str) -> bool {
    let pat = format!("\"{key}\":");
    let at = obj
        .find(&pat)
        .unwrap_or_else(|| panic!("no {key} in {obj}"));
    obj[at + pat.len()..].starts_with("true")
}

fn text_ids(out: &Output) -> Vec<String> {
    stdout(out)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| line.split_whitespace().next().expect("id").to_string())
        .collect()
}

fn json_ids(out: &Output) -> Vec<String> {
    rows_of(out).into_iter().map(|row| row.id).collect()
}

fn is_terminal(status: &str) -> bool {
    matches!(status, "done" | "failed" | "cancelled")
}

fn visible(row: &Row, terminal: bool, archived: bool, all: bool) -> bool {
    if all {
        return true;
    }
    if row.archived {
        archived
    } else if is_terminal(&row.status) {
        terminal
    } else {
        true
    }
}

struct Want<'a> {
    terminal: bool,
    archived: bool,
    all: bool,
    statuses: &'a [&'a str],
    assignees: &'a [&'a str],
    kinds: &'a [&'a str],
    limit: Option<usize>,
}

fn live<'a>(statuses: &'a [&'a str], assignees: &'a [&'a str], kinds: &'a [&'a str]) -> Want<'a> {
    Want {
        terminal: false,
        archived: false,
        all: false,
        statuses,
        assignees,
        kinds,
        limit: None,
    }
}

fn expect(rows: &[Row], want: &Want<'_>) -> Vec<String> {
    let mut ids: Vec<String> = rows
        .iter()
        .filter(|row| visible(row, want.terminal, want.archived, want.all))
        .filter(|row| want.statuses.is_empty() || want.statuses.contains(&row.status.as_str()))
        .filter(|row| want.assignees.is_empty() || want.assignees.contains(&row.assignee.as_str()))
        .filter(|row| want.kinds.is_empty() || want.kinds.contains(&row.kind.as_str()))
        .map(|row| row.id.clone())
        .collect();
    if let Some(limit) = want.limit {
        ids.truncate(limit);
    }
    ids
}

fn assert_list(dir: &Path, rows: &[Row], args: &[&str], ids: &[String]) {
    let mut full = vec!["list"];
    full.extend_from_slice(args);
    let text = ok(dir, &full);
    assert_eq!(text_ids(&text), ids, "text {args:?}: {}", stdout(&text));
    let mut json_args = full.clone();
    json_args.push("--json");
    let json = ok(dir, &json_args);
    assert_eq!(json_ids(&json), ids, "json {args:?}: {}", stdout(&json));
    let mut cap_args = full.clone();
    cap_args.push("--capnp");
    let cap = ok(dir, &cap_args);
    let decoded = decode_snap(&cap.stdout);
    let cap_ids: Vec<String> = decoded.iter().map(|node| node.id.clone()).collect();
    assert_eq!(cap_ids, ids, "capnp {args:?}");
    for (node, id) in decoded.iter().zip(ids) {
        let row = rows.iter().find(|row| row.id == *id).expect("row");
        assert_eq!(node.status, row.status, "capnp status {id}");
        assert_eq!(node.kind, row.kind, "capnp kind {id}");
        assert_eq!(node.assignee, row.assignee, "capnp assignee {id}");
        assert_eq!(node.summary, row.summary, "capnp summary {id}");
    }
}

fn same_as_base(dir: &Path, args: &[&str]) {
    let Some(bin) = std::env::var_os("CLAIMDAG_BASE_BIN") else {
        return;
    };
    let new = claimdag(dir, args);
    let old = Command::new(bin)
        .arg("--dir")
        .arg(dir)
        .args(args)
        .output()
        .expect("run base claimdag");
    assert_eq!(new.status.code(), old.status.code(), "{args:?}");
    assert_eq!(new.stdout, old.stdout, "stdout {args:?}");
    assert_eq!(new.stderr, old.stderr, "stderr {args:?}");
}

struct CapNode {
    id: String,
    status: String,
    kind: String,
    assignee: String,
    summary: String,
}

/// Read the snap `list --capnp` writes.
///
/// A hard-edge node is 5 data words and 5 pointers. Status is the second
/// u16, kind the first, and the id, assignee and summary are pointers.
fn decode_snap(bytes: &[u8]) -> Vec<CapNode> {
    assert!(bytes.len() >= 8, "short snap: {}", bytes.len());
    let segments = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) + 1;
    assert_eq!(segments, 1, "snap segments {segments}");
    let words = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
    let seg = &bytes[8..8 + words * 8];
    let (data_at, data_words, ptr_at, ptr_words) = struct_at(seg, 0);
    assert!(data_words >= 2 && ptr_words >= 2, "snap shape");
    let _ = (data_at, ptr_at);
    let nodes_ptr = struct_at(seg, 0).2 + 1;
    let (body, count, data_words, ptr_words) = composite_at(seg, nodes_ptr);
    assert_eq!(data_words, 5, "node data words");
    assert_eq!(ptr_words, 5, "node pointers");
    let stride = data_words + ptr_words;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let at = body + i * stride;
        let kind = u16_at(seg, at, 0);
        let status = u16_at(seg, at, 1);
        let id = work_id(seg, at + data_words);
        let assignee = work_id(seg, at + data_words + 1);
        let summary = text_at(seg, at + data_words + 4);
        out.push(CapNode {
            id,
            status: status_name(status).to_string(),
            kind: kind_name(kind).to_string(),
            assignee,
            summary,
        });
    }
    out
}

fn word_at(seg: &[u8], index: usize) -> u64 {
    let off = index * 8;
    assert!(off + 8 <= seg.len(), "word {index} past {}", seg.len());
    u64::from_le_bytes(seg[off..off + 8].try_into().unwrap())
}

fn ptr_target(seg: &[u8], index: usize) -> (u64, usize) {
    let ptr = word_at(seg, index);
    let kind = ptr & 3;
    assert_eq!(kind & 2, 0, "far pointer at {index}: {ptr:#x}");
    let offset = 1 + ((ptr as i32) >> 2);
    let at = (index as i32 + offset) as usize;
    (ptr, at)
}

fn struct_at(seg: &[u8], index: usize) -> (usize, usize, usize, usize) {
    let (ptr, at) = ptr_target(seg, index);
    assert_eq!(ptr & 3, 0, "struct pointer at {index}");
    let upper = (ptr >> 32) as u32;
    let data_words = (upper & 0xffff) as usize;
    let ptr_words = (upper >> 16) as usize;
    (at, data_words, at + data_words, ptr_words)
}

fn list_at(seg: &[u8], index: usize) -> (usize, u32, u32) {
    let (ptr, at) = ptr_target(seg, index);
    assert_eq!(ptr & 3, 1, "list pointer at {index}");
    let upper = (ptr >> 32) as u32;
    (at, upper & 7, upper >> 3)
}

fn composite_at(seg: &[u8], index: usize) -> (usize, usize, usize, usize) {
    let (at, elem, _) = list_at(seg, index);
    assert_eq!(elem, 7, "composite list");
    let tag = word_at(seg, at);
    assert_eq!(tag & 3, 0, "composite tag");
    let count = ((tag as u32) >> 2) as usize;
    let upper = (tag >> 32) as u32;
    let data_words = (upper & 0xffff) as usize;
    let ptr_words = (upper >> 16) as usize;
    (at + 1, count, data_words, ptr_words)
}

fn text_at(seg: &[u8], index: usize) -> String {
    let (at, elem, count) = list_at(seg, index);
    assert_eq!(elem, 2, "text list");
    let start = at * 8;
    let end = start + count as usize;
    assert!(end <= seg.len(), "text past end");
    let bytes = &seg[start..end];
    let n = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..n]).into_owned()
}

fn work_id(seg: &[u8], index: usize) -> String {
    let (at, data_words, _, _) = struct_at(seg, index);
    assert!(data_words >= 2, "work id");
    let hi = word_at(seg, at);
    let lo = word_at(seg, at + 1);
    format!("{hi:016x}{lo:016x}")
}

fn u16_at(seg: &[u8], word: usize, index: usize) -> u16 {
    let off = word * 8 + index * 2;
    u16::from_le_bytes(seg[off..off + 2].try_into().unwrap())
}

fn status_name(value: u16) -> &'static str {
    match value {
        0 => "todo",
        1 => "ready",
        2 => "claimed",
        3 => "running",
        4 => "blocked",
        5 => "done",
        6 => "failed",
        7 => "cancelled",
        other => panic!("status ordinal {other}"),
    }
}

fn kind_name(value: u16) -> &'static str {
    match value {
        0 => "unset",
        1 => "goal",
        2 => "step",
        3 => "task",
        4 => "molecule",
        other => panic!("kind ordinal {other}"),
    }
}

#[test]
fn each_filter_keeps_the_matching_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    struct Case {
        args: &'static [&'static str],
        statuses: &'static [&'static str],
        assignees: &'static [&'static str],
        kinds: &'static [&'static str],
    }
    let cases = [
        Case {
            args: &["--status", "ready"],
            statuses: &["ready"],
            assignees: &[],
            kinds: &[],
        },
        Case {
            args: &["--status", "todo"],
            statuses: &["todo"],
            assignees: &[],
            kinds: &[],
        },
        Case {
            args: &["--status", "blocked"],
            statuses: &["blocked"],
            assignees: &[],
            kinds: &[],
        },
        Case {
            args: &["--status", "claimed"],
            statuses: &["claimed"],
            assignees: &[],
            kinds: &[],
        },
        Case {
            args: &["--status", "running"],
            statuses: &["running"],
            assignees: &[],
            kinds: &[],
        },
        Case {
            args: &["--kind", "molecule"],
            statuses: &[],
            assignees: &[],
            kinds: &["molecule"],
        },
        Case {
            args: &["--kind", "unset"],
            statuses: &[],
            assignees: &[],
            kinds: &["unset"],
        },
        Case {
            args: &["--kind", "step"],
            statuses: &[],
            assignees: &[],
            kinds: &["step"],
        },
        Case {
            args: &["--assignee", SEAT_A],
            statuses: &[],
            assignees: &[SEAT_A],
            kinds: &[],
        },
        Case {
            args: &["--assignee", SEAT_B],
            statuses: &[],
            assignees: &[SEAT_B],
            kinds: &[],
        },
        Case {
            args: &["--assignee", NOBODY],
            statuses: &[],
            assignees: &[NOBODY],
            kinds: &[],
        },
    ];
    for case in cases {
        let ids = expect(&rows, &live(case.statuses, case.assignees, case.kinds));
        assert_list(dir.path(), &rows, case.args, &ids);
    }
    let done = expect(&rows, &live(&["done"], &[], &[]));
    assert!(done.is_empty(), "done without --terminal: {done:?}");
    assert_list(dir.path(), &rows, &["--status", "done"], &done);
    let with_terminal = expect(
        &rows,
        &Want {
            terminal: true,
            ..live(&["done"], &[], &[])
        },
    );
    assert!(!with_terminal.is_empty(), "done --terminal");
    assert_list(
        dir.path(),
        &rows,
        &["--terminal", "--status", "done"],
        &with_terminal,
    );
    let cancelled = expect(
        &rows,
        &Want {
            archived: true,
            ..live(&["cancelled"], &[], &[])
        },
    );
    assert!(!cancelled.is_empty(), "cancelled --archived");
    assert_list(
        dir.path(),
        &rows,
        &["--archived", "--status", "cancelled"],
        &cancelled,
    );
}

#[test]
fn repeated_values_match_any_and_flags_together_match_all() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    let any = expect(&rows, &live(&["todo", "blocked"], &[], &[]));
    assert!(any.len() >= 2, "{any:?}");
    assert_list(
        dir.path(),
        &rows,
        &["--status", "todo", "--status", "blocked"],
        &any,
    );
    let both = expect(&rows, &live(&["claimed"], &[SEAT_A], &["task"]));
    assert_eq!(both.len(), 1, "{both:?}");
    assert_list(
        dir.path(),
        &rows,
        &[
            "--status",
            "claimed",
            "--assignee",
            SEAT_A,
            "--kind",
            "task",
        ],
        &both,
    );
    let none = expect(&rows, &live(&["claimed"], &[SEAT_B], &["task"]));
    assert!(none.is_empty(), "{none:?}");
    assert_list(
        dir.path(),
        &rows,
        &[
            "--status",
            "claimed",
            "--assignee",
            SEAT_B,
            "--kind",
            "task",
        ],
        &none,
    );
    let either = expect(&rows, &live(&["claimed"], &[SEAT_A, SEAT_B], &[]));
    assert_eq!(either.len(), 2, "{either:?}");
    assert_list(
        dir.path(),
        &rows,
        &["--assignee", SEAT_A, "--assignee", SEAT_B],
        &either,
    );
}

#[test]
fn limit_keeps_the_first_n_after_filtering() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    let claimed = expect(&rows, &live(&["claimed"], &[], &[]));
    assert!(claimed.len() >= 2, "{claimed:?}");
    let first = expect(
        &rows,
        &Want {
            limit: Some(1),
            ..live(&["claimed"], &[], &[])
        },
    );
    assert_eq!(first, claimed[..1]);
    assert_list(
        dir.path(),
        &rows,
        &["--status", "claimed", "-n", "1"],
        &first,
    );
    assert_list(
        dir.path(),
        &rows,
        &["--status", "claimed", "--limit", "1"],
        &first,
    );
    let live_ids = expect(&rows, &live(&[], &[], &[]));
    let two = expect(
        &rows,
        &Want {
            limit: Some(2),
            ..live(&[], &[], &[])
        },
    );
    assert_eq!(two, live_ids[..2]);
    assert_list(dir.path(), &rows, &["-n", "2"], &two);
    // The newest live node may already match `--status claimed`. A second
    // status, one that node does not have, still has to keep its own first row.
    let first_status = rows
        .iter()
        .find(|row| visible(row, false, false, false))
        .expect("live node")
        .status
        .clone();
    let mut pinned = false;
    for status in ["todo", "ready", "blocked", "claimed"] {
        if status == first_status {
            continue;
        }
        let ids = expect(&rows, &live(&[status], &[], &[]));
        if ids.is_empty() {
            continue;
        }
        let one = expect(
            &rows,
            &Want {
                limit: Some(1),
                ..live(&[status], &[], &[])
            },
        );
        assert_eq!(one, ids[..1]);
        assert_ne!(one[0], live_ids[0]);
        assert_list(dir.path(), &rows, &["--status", status, "-n", "1"], &one);
        pinned = true;
        break;
    }
    assert!(pinned, "live view needs two statuses");
}

#[test]
fn unknown_status_and_kind_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let _rows = sample(dir.path());
    let status = claimdag(dir.path(), &["list", "--status", "nope"]);
    assert_eq!(status.status.code(), Some(1), "{}", stderr(&status));
    assert_eq!(
        stderr(&status),
        concat!(
            "bad --status nope: expected todo, ready, claimed, ",
            "running, blocked, done, failed, or cancelled\n"
        )
    );
    assert!(status.stdout.is_empty(), "{}", stdout(&status));
    let kind = claimdag(dir.path(), &["list", "--kind", "nope"]);
    assert_eq!(kind.status.code(), Some(1), "{}", stderr(&kind));
    assert_eq!(
        stderr(&kind),
        "bad --kind nope: expected unset, goal, step, task, or molecule\n"
    );
    assert!(kind.stdout.is_empty(), "{}", stdout(&kind));
    let help = claimdag_bare(&["list", "--help"]);
    assert_eq!(help.status.code(), Some(0), "{}", stderr(&help));
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(!text.contains("empty"), "{text}");
    let status_line = text
        .lines()
        .find(|line| line.contains("--status"))
        .expect("--status help");
    assert!(
        status_line.contains("--terminal")
            && status_line.contains("--all")
            && status_line.contains("--archived"),
        "{status_line}"
    );
}

#[test]
fn a_bad_assignee_is_refused_like_any_other_id() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    let short = claimdag(dir.path(), &["list", "--assignee", "zz"]);
    let short_get = claimdag(dir.path(), &["get", "zz"]);
    assert_eq!(short.status.code(), Some(1), "{}", stderr(&short));
    assert_eq!(short.stderr, short_get.stderr);
    assert!(short.stdout.is_empty(), "{}", stdout(&short));
    let id = &rows[0].id;
    let prefix = &id[..8];
    let hinted = claimdag(dir.path(), &["list", "--assignee", prefix]);
    let hinted_get = claimdag(dir.path(), &["get", prefix]);
    assert_eq!(hinted.status.code(), Some(1), "{}", stderr(&hinted));
    assert_eq!(hinted.stderr, hinted_get.stderr);
    assert!(
        stderr(&hinted).contains("did you mean"),
        "{}",
        stderr(&hinted)
    );
}

#[test]
fn limit_zero_is_refused_and_a_word_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let _rows = sample(dir.path());
    for args in [vec!["list", "-n", "0"], vec!["list", "--limit", "0"]] {
        let out = claimdag(dir.path(), &args);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert_eq!(stderr(&out), "bad -n 0: N is a whole number of 1 or more\n");
        assert!(out.stdout.is_empty(), "{}", stdout(&out));
    }
    let word = claimdag(dir.path(), &["list", "-n", "x"]);
    assert_eq!(word.status.code(), Some(2), "{}", stderr(&word));
    assert!(stderr(&word).contains('x'), "{}", stderr(&word));
    assert!(word.stdout.is_empty(), "{}", stdout(&word));
}

#[test]
fn list_without_filters_matches_the_base() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    let forms: &[&[&str]] = &[
        &["list"],
        &["list", "--terminal"],
        &["list", "--archived"],
        &["list", "--all"],
        &["list", "--json"],
        &["list", "--json", "--all"],
        &["list", "--json", "--terminal"],
        &["list", "--json", "--archived"],
        &["list", "--capnp"],
        &["list", "--capnp", "--all"],
        &["list", "--capnp", "--terminal"],
        &["list", "--capnp", "--archived"],
    ];
    for args in forms {
        let (terminal, archived, all) = view_flags(args);
        let ids = expect(
            &rows,
            &Want {
                terminal,
                archived,
                all,
                ..live(&[], &[], &[])
            },
        );
        if args.contains(&"--capnp") {
            let out = ok(dir.path(), args);
            let decoded = decode_snap(&out.stdout);
            let got: Vec<String> = decoded.into_iter().map(|node| node.id).collect();
            assert_eq!(got, ids, "{args:?}");
        } else if args.contains(&"--json") {
            let out = ok(dir.path(), args);
            assert_eq!(json_ids(&out), ids, "{args:?}: {}", stdout(&out));
        } else {
            let out = ok(dir.path(), args);
            assert_eq!(text_ids(&out), ids, "{args:?}: {}", stdout(&out));
        }
        same_as_base(dir.path(), args);
    }
}

#[test]
fn done_nodes_appear_only_in_a_view_that_shows_them() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    let live_done = rows
        .iter()
        .filter(|row| row.status == "done" && !row.archived)
        .count();
    let archived_done = rows
        .iter()
        .filter(|row| row.status == "done" && row.archived)
        .count();
    assert_eq!(live_done, 1, "{}", summaries(&rows));
    assert_eq!(archived_done, 1, "{}", summaries(&rows));
    let alone = expect(&rows, &live(&["done"], &[], &[]));
    assert!(alone.is_empty(), "{alone:?}");
    assert_list(dir.path(), &rows, &["--status", "done"], &alone);
    let shown = expect(
        &rows,
        &Want {
            terminal: true,
            ..live(&["done"], &[], &[])
        },
    );
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_list(
        dir.path(),
        &rows,
        &["--terminal", "--status", "done"],
        &shown,
    );
    let archived = expect(
        &rows,
        &Want {
            archived: true,
            ..live(&["done"], &[], &[])
        },
    );
    assert_eq!(archived.len(), 1, "{archived:?}");
    assert!(archived != shown, "archived done is not the live done node");
    assert_list(
        dir.path(),
        &rows,
        &["--archived", "--status", "done"],
        &archived,
    );
    let both = expect(
        &rows,
        &Want {
            all: true,
            ..live(&["done"], &[], &[])
        },
    );
    assert_eq!(both.len(), 2, "{both:?}");
    assert_list(dir.path(), &rows, &["--all", "--status", "done"], &both);
}

#[test]
fn two_kinds_keep_the_union() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    let steps = expect(&rows, &live(&[], &[], &["step"]));
    let tasks = expect(&rows, &live(&[], &[], &["task"]));
    let either = expect(&rows, &live(&[], &[], &["step", "task"]));
    assert!(either.len() > steps.len(), "{either:?} vs {steps:?}");
    assert!(either.len() > tasks.len(), "{either:?} vs {tasks:?}");
    assert_list(
        dir.path(),
        &rows,
        &["--kind", "step", "--kind", "task"],
        &either,
    );
}

#[test]
fn all_with_kind_and_assignee_keeps_hidden_matches() {
    let dir = tempfile::tempdir().unwrap();
    let rows = sample(dir.path());
    let goals = expect(
        &rows,
        &Want {
            all: true,
            ..live(&[], &[], &["goal"])
        },
    );
    let goals_live = expect(&rows, &live(&[], &[], &["goal"]));
    assert!(
        goals.len() > goals_live.len(),
        "{goals:?} vs {goals_live:?}"
    );
    assert_list(dir.path(), &rows, &["--all", "--kind", "goal"], &goals);
    let seat = expect(
        &rows,
        &Want {
            all: true,
            ..live(&[], &[SEAT_A], &[])
        },
    );
    let seat_live = expect(&rows, &live(&[], &[SEAT_A], &[]));
    assert!(seat.len() > seat_live.len(), "{seat:?} vs {seat_live:?}");
    assert_list(dir.path(), &rows, &["--all", "--assignee", SEAT_A], &seat);
}

fn view_flags(args: &[&str]) -> (bool, bool, bool) {
    (
        args.contains(&"--terminal"),
        args.contains(&"--archived"),
        args.contains(&"--all"),
    )
}
