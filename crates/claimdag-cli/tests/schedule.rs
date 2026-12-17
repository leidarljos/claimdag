//! Weighted CPM, K-worker wave sharding, resource-conflict clustering,
//! and live-claim fencing over the `claimdag` command line.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const SEAT: &str = "00000000000000000000000000000007";

fn claimdag(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_claimdag"))
        .arg("--dir")
        .arg(dir)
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

fn run_ok(dir: &Path, args: &[&str]) -> String {
    let out = claimdag(dir, args);
    assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
    stdout(&out)
}

#[test]
fn upsert_and_add_alias_persist_weight_and_resources_and_reject_zero_weight() {
    let dir = tempfile::tempdir().unwrap();

    // `add` works as an alias for `upsert` with --weight and repeatable --resource.
    let id = run_ok(
        dir.path(),
        &[
            "add",
            "--summary",
            "build engine",
            "--weight",
            "5",
            "--resource",
            "crates/core/src/**",
            "--resource",
            "target:gpu",
        ],
    );

    let got = run_ok(dir.path(), &["get", &id]);
    let lines: Vec<&str> = got.lines().collect();
    assert!(lines.len() >= 4, "{got}");
    assert_eq!(lines[1], "deps  -");
    assert_eq!(lines[2], "weight  5");
    assert_eq!(lines[3], "resources  crates/core/src/** target:gpu");

    // Updating only summary preserves stored weight and resources.
    let again = run_ok(
        dir.path(),
        &["upsert", "--id", &id, "--summary", "build engine v2"],
    );
    assert_eq!(again, id);
    let got_again = run_ok(dir.path(), &["get", &id]);
    assert!(got_again.contains("weight  5"), "{got_again}");
    assert!(
        got_again.contains("resources  crates/core/src/** target:gpu"),
        "{got_again}"
    );

    // Zero weight is refused.
    let bad = claimdag(dir.path(), &["upsert", "--summary", "bad", "--weight", "0"]);
    assert_eq!(bad.status.code(), Some(1), "{}", stderr(&bad));
    assert!(
        stderr(&bad).contains("weight must be at least 1"),
        "{}",
        stderr(&bad)
    );
}

#[test]
fn schedule_reports_weighted_cpm_lpt_shards_conflict_clusters_and_live_waits() {
    let dir = tempfile::tempdir().unwrap();

    let held = run_ok(
        dir.path(),
        &[
            "upsert",
            "--summary",
            "held",
            "--weight",
            "4",
            "--resource",
            "crates/core/src/**",
        ],
    );
    let blocked_res = run_ok(
        dir.path(),
        &[
            "upsert",
            "--summary",
            "blocked-res",
            "--weight",
            "2",
            "--resource",
            "crates/core/src/lib.rs",
        ],
    );
    let shared_a = run_ok(
        dir.path(),
        &[
            "upsert",
            "--summary",
            "shared-a",
            "--weight",
            "5",
            "--resource",
            "crates/cli/src/main.rs",
        ],
    );
    let shared_b = run_ok(
        dir.path(),
        &[
            "upsert",
            "--summary",
            "shared-b",
            "--weight",
            "4",
            "--resource",
            "crates/cli/src/**",
        ],
    );
    let indep = run_ok(
        dir.path(),
        &[
            "upsert",
            "--summary",
            "indep",
            "--weight",
            "8",
            "--resource",
            "crates/mcp/src/server.rs",
        ],
    );

    run_ok(dir.path(), &["claim", &held, "--assignee", SEAT]);

    // Without --workers, schedule --json keeps the legacy schema (no wave_plan key).
    let plain_raw = run_ok(dir.path(), &["schedule", "--json"]);
    let plain: Value = serde_json::from_str(&plain_raw).expect("valid json");
    assert!(plain.get("wave_plan").is_none(), "{plain}");
    assert_eq!(plain["total_work"].as_u64(), Some(23));
    assert_eq!(plain["makespan"].as_u64(), Some(8));

    // With --workers 2, wave_plan fences blocked_res on held's live claim and clusters shared_a+shared_b.
    let plan_raw = run_ok(dir.path(), &["schedule", "--workers", "2", "--json"]);
    let planned: Value = serde_json::from_str(&plan_raw).expect("valid json");
    let wp = &planned["wave_plan"];
    assert_eq!(wp["workers"].as_u64(), Some(2));
    assert_eq!(wp["fence_active"].as_bool(), Some(true));

    let waits = wp["waits"].as_array().expect("waits array");
    assert_eq!(waits.len(), 1, "{wp}");
    assert_eq!(waits[0]["item"].as_str(), Some(blocked_res.as_str()));
    assert_eq!(waits[0]["holders"][0].as_str(), Some(SEAT));

    let waves = wp["waves"].as_array().expect("waves array");
    assert_eq!(waves.len(), 1, "{wp}");
    let shards = waves[0]["shards"].as_array().expect("shards array");
    assert_eq!(shards.len(), 2, "{wp}");
    assert_eq!(waves[0]["total_weight"].as_u64(), Some(17));
    assert_eq!(waves[0]["max_shard_weight"].as_u64(), Some(9));
    let shared_together = shards.iter().any(|shard| {
        let items: Vec<&str> = shard["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        items.contains(&shared_a.as_str()) && items.contains(&shared_b.as_str())
    });
    assert!(
        shared_together,
        "shared_a and shared_b must share a shard: {wp}"
    );
    let indep_present = shards.iter().any(|shard| {
        shard["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(indep.as_str()))
    });
    assert!(indep_present, "indep must be scheduled: {wp}");

    // Text output with --workers prints wave_plan, shard, and wait lines.
    let text = run_ok(dir.path(), &["schedule", "--workers", "2"]);
    assert!(
        text.contains("wave_plan  workers=2 fence_active=true"),
        "{text}"
    );
    assert!(text.contains("shard=0"), "{text}");
    assert!(text.contains(&format!("wait  {blocked_res}")), "{text}");

    // --no-fence-active disables live-claim waits.
    let unfenced_raw = run_ok(
        dir.path(),
        &["schedule", "--workers", "2", "--no-fence-active", "--json"],
    );
    let unfenced: Value = serde_json::from_str(&unfenced_raw).expect("valid json");
    assert_eq!(unfenced["wave_plan"]["fence_active"].as_bool(), Some(false));
    assert!(unfenced["wave_plan"]["waits"]
        .as_array()
        .unwrap()
        .is_empty());
}
