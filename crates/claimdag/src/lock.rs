//! One writer at a time across processes: an advisory lock on the graph
//! directory, held from load to save.

use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// How long a writer waits for the lock before it names the holder and
/// fails. A holder keeps the lock for one load-to-save section, which at the
/// 4096-node cap took a median of 4.1 to 4.9 ms a run and 52 ms at the very
/// worst of 35,000 (`measurements/lock-wait.md`). A second is 200 median
/// sections back to back and 19 of the slowest, so a holder still at work
/// outlasts it only at the back of a queue that long; a stuck one costs each
/// call a second instead of stalling every seat behind it.
const WAIT: Duration = Duration::from_secs(1);

/// Upper bound for a waiter even while the holder record keeps changing.
/// One stuck holder still fails at [`WAIT`]. A live queue of claim, release
/// and complete calls rewrites the record on every acquire, which resets
/// that one-holder clock, and this cap is what stops the reset from waiting
/// forever.
const QUEUE_CAP: Duration = Duration::from_secs(30);

/// Initial and ceiling backoff sleeps for contended `flock` retries
/// (Mellor-Crummey & Scott, TOCS 1991, doi:10.1145/103727.103729): exponential
/// backoff (`1ms -> 2ms -> 4ms -> 8ms -> 15ms` capped) with per-attempt jitter
/// so contending waiters do not wake in lockstep.
const RETRY_MIN_US: u64 = 1_000;
const RETRY_MAX_US: u64 = 15_000;
#[cfg(test)]
const RETRY: Duration = Duration::from_millis(1);

static BACKOFF_SEED: AtomicU64 = AtomicU64::new(1);
static LOCK_GEN: AtomicU64 = AtomicU64::new(1);

/// Pid and generation written into the lock file. The generation moves on
/// every acquire, including two acquires in one process, so a waiter can
/// tell a live queue from one holder that never lets go.
#[derive(Clone, Copy, PartialEq, Eq)]
struct HoldMark {
    pid: Option<u32>,
    gen: Option<u64>,
}

fn read_hold(path: &Path) -> HoldMark {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut lines = text.lines();
    let pid = lines
        .next()
        .and_then(|line| line.trim().parse::<u32>().ok());
    let gen = lines
        .next()
        .and_then(|line| line.trim().parse::<u64>().ok());
    HoldMark { pid, gen }
}

fn pid_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if raw <= 0 {
        return false;
    }
    // SAFETY: signal 0 does not deliver a signal; it only checks the pid.
    let rc = unsafe { libc::kill(raw, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

fn next_backoff(backoff_us: u64, rng: &mut u64) -> (u64, u64) {
    *rng = rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *rng;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let sample = z ^ (z >> 31);
    let jitter_span = (backoff_us / 4).max(1);
    let sleep_us = backoff_us.saturating_sub(sample % jitter_span).max(1);
    let next_us = backoff_us.saturating_mul(2).min(RETRY_MAX_US);
    (sleep_us, next_us)
}

/// The lock, released on drop. While it is held the file holds the id of
/// this process, so a writer left waiting can name it.
pub struct Lock {
    file: File,
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Emptied before the descriptor closes, so a waiter is not sent
        // after a writer that has already finished.
        let _ = self.file.set_len(0);
    }
}

/// Take the exclusive lock on `dir/lock`, creating the directory, and write
/// the id of this process into it. Waits a bounded time while another
/// process holds it. A default location is made private. One another user
/// owns is still locked, and the warning from [`prepare`] is recorded.
///
/// # Errors
///
/// Fails when the directory or the lock file cannot be created, the lock
/// cannot be taken or is still held when the wait runs out (the one line
/// names the process that holds it and how to release it). A default
/// location another user owns is still locked, and [`prepare`] records
/// `not-owner`.
pub fn lock_dir(dir: &Path) -> Result<Lock, String> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let uid = unsafe { libc::geteuid() };
    if let Some(line) = prepare(dir, crate::seat::is_default_dir(dir), uid)? {
        crate::label::emit(dir, &line);
    }
    let path = dir.join("lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let started = Instant::now();
    let mut backoff_us = RETRY_MIN_US;
    let mut rng = BACKOFF_SEED
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ u64::from(std::process::id()).wrapping_mul(0x517c_c1b7_2722_0a95);
    let mut mark = read_hold(&path);
    let mut progress = started;
    // SAFETY: flock on a descriptor this function owns, then the Lock does.
    while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(format!("{}: {err}", path.display()));
        }
        let seen = read_hold(&path);
        if seen != mark {
            mark = seen;
            progress = Instant::now();
        }
        let same_holder = progress.elapsed();
        if same_holder >= WAIT {
            return Err(held(&path));
        }
        if started.elapsed() >= QUEUE_CAP {
            return Err(queue_busy(&path, mark));
        }
        let (sleep_us, next_us) = next_backoff(backoff_us, &mut rng);
        let sleep = Duration::from_micros(sleep_us).min(WAIT.saturating_sub(same_holder));
        std::thread::sleep(sleep);
        backoff_us = next_us;
    }
    // The pid only names the holder to a waiter: the lock is held whether or
    // not it was written. The generation is how the next waiter tells this
    // acquire from the previous one in the same process.
    let gen = LOCK_GEN.fetch_add(1, Ordering::Relaxed);
    let record = format!("{}\n{gen}\n", std::process::id());
    let _ = file
        .set_len(0)
        .and_then(|()| file.write_all_at(record.as_bytes(), 0));
    Ok(Lock { file })
}

/// The failure for a lock still held when the wait runs out: the pid the
/// holder wrote, and what lets the lock go.
fn held(path: &Path) -> String {
    match read_hold(path).pid {
        Some(pid) if pid_alive(pid) => format!(
            "{}: held by pid {pid} past the {WAIT:?} wait; the lock goes when it finishes: \
             kill -CONT {pid} if it is stopped, kill {pid} to end it",
            path.display()
        ),
        Some(pid) => format!(
            "{}: held past the {WAIT:?} wait; recorded pid {pid} is not running. \
             The lock is still held by a process that inherited it; it goes when that process exits",
            path.display()
        ),
        None => format!(
            "{}: held past the {WAIT:?} wait by a process that wrote no pid; \
             the lock goes when that process exits",
            path.display()
        ),
    }
}

fn queue_busy(path: &Path, mark: HoldMark) -> String {
    match mark.pid {
        Some(pid) => format!(
            "{}: still busy after {QUEUE_CAP:?}; holders kept changing (last pid {pid}), \
             so this was not one stuck process",
            path.display()
        ),
        None => format!(
            "{}: still busy after {QUEUE_CAP:?}; the holder record kept changing and named no pid",
            path.display()
        ),
    }
}

/// Make the graph directory. A default location (the state directory,
/// `/tmp/claimdag-UID` or the old `/tmp/claimdag`) is made with mode 0700,
/// so another user cannot read a graph this seat created under `/tmp`. A
/// default another user already owns is still used: the returned line is
/// `not-owner`, and the caller records it. A directory named by
/// `CLAIMDAG_DIR` or `--dir` is used as given, with no such line: a team
/// can share one on purpose.
///
/// # Errors
///
/// Fails when the directory cannot be made or its owner cannot be read.
pub fn prepare(dir: &Path, default: bool, uid: u32) -> Result<Option<String>, String> {
    if std::fs::metadata(dir).is_ok_and(|meta| !meta.is_dir()) {
        return Err(format!("{}: not a directory", dir.display()));
    }
    if !default {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        return Ok(None);
    }
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    owned_by(dir, uid)
}

/// The warning when a default graph directory belongs to someone else.
///
/// A shared default made one user's claims land in another user's graph.
/// The directory is still the one to open: the line names the owner, and
/// the call proceeds. `Ok(None)` when `uid` owns it.
///
/// # Errors
///
/// Fails when the directory's owner cannot be read.
pub fn owned_by(dir: &Path, uid: u32) -> Result<Option<String>, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if meta.uid() != uid {
        return Ok(Some(crate::label::line(
            "not-owner",
            &format!("{} owner {} uid {uid}", dir.display(), meta.uid()),
        )));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another user's directory is labeled and still usable.
    #[test]
    fn a_directory_another_user_owns_is_labeled() {
        use std::os::unix::fs::MetadataExt;
        let dir = std::env::temp_dir().join(format!("claimdag-own-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mine = std::fs::metadata(&dir).unwrap().uid();
        assert_eq!(owned_by(&dir, mine).unwrap(), None);
        let line = owned_by(&dir, mine + 1).unwrap().unwrap();
        assert_eq!(
            line,
            format!(
                "allow\twarn\tnot-owner\t{} owner {mine} uid {}",
                dir.display(),
                mine + 1
            )
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A default location is made private. Another user's directory is
    /// labeled, and the directory is still there to open.
    #[test]
    fn a_default_directory_is_private_and_another_owner_is_labeled() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("claimdag-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let graph = dir.join("graph");
        // SAFETY: geteuid has no preconditions and cannot fail.
        let mine = unsafe { libc::geteuid() };
        assert_eq!(prepare(&graph, true, mine).unwrap(), None);
        let meta = std::fs::metadata(&graph).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        let line = prepare(&graph, true, meta.uid() + 1).unwrap().unwrap();
        assert!(line.starts_with("allow\twarn\tnot-owner\t"), "{line}");
        assert!(graph.is_dir());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A directory named by `CLAIMDAG_DIR` or `--dir` is used as given,
    /// whoever owns it.
    #[test]
    fn a_named_directory_is_trusted() {
        use std::os::unix::fs::MetadataExt;
        let dir = std::env::temp_dir().join(format!("claimdag-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let other = std::fs::metadata(&dir).unwrap().uid() + 1;
        assert!(prepare(&dir, false, other).is_ok());
        assert!(prepare(&dir.join("new"), false, other).is_ok());
        assert!(dir.join("new").is_dir());
        drop(lock_dir(&dir).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_path_is_refused_as_not_a_directory() {
        let root = std::env::temp_dir().join(format!("claimdag-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("work.bin");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            prepare(&file, false, unsafe { libc::geteuid() }).unwrap_err(),
            format!("{}: not a directory", file.display())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A second lock waits for the first to drop.
    #[test]
    fn the_lock_is_exclusive_across_handles() {
        let dir = std::env::temp_dir().join(format!("claimdag-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = lock_dir(&dir).unwrap();
        let dir2 = dir.clone();
        let waited = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let _second = lock_dir(&dir2).unwrap();
            started.elapsed()
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(first);
        let elapsed = waited.join().unwrap();
        assert!(
            elapsed >= std::time::Duration::from_millis(100),
            "{elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backoff_doubles_and_caps_with_jitter() {
        let mut rng = 0x1234_5678_9abc_def0u64;
        let expected_next = [2_000, 4_000, 8_000, 15_000, 15_000, 15_000, 15_000];
        let mut cur = RETRY_MIN_US;
        let mut capped_sleeps = Vec::new();
        for want_next in expected_next {
            let (sleep_us, next_us) = next_backoff(cur, &mut rng);
            assert!(
                (cur - cur / 4..=cur).contains(&sleep_us),
                "{sleep_us} vs {cur}"
            );
            assert_eq!(next_us, want_next);
            if cur == RETRY_MAX_US {
                capped_sleeps.push(sleep_us);
            }
            cur = next_us;
        }
        assert!(capped_sleeps.len() >= 3);
        assert!(
            capped_sleeps.windows(2).any(|w| w[0] != w[1]),
            "jitter must vary at cap: {capped_sleeps:?}"
        );
    }

    /// Set on this test binary run again as the holder: take the lock on
    /// the directory it names and sleep until stdin closes.
    const HOLD: &str = "CLAIMDAG_TEST_HOLD";
    /// Set on this test binary run again as a writer: take the lock on the
    /// directory it names once, and exit as a command-line write does.
    const TAKE: &str = "CLAIMDAG_TEST_TAKE";

    /// This test binary again, running only the named test.
    fn this_test(name: &str) -> std::process::Command {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", name, "--nocapture"]);
        cmd
    }

    /// A holder that hangs costs the next writer the wait and no more: it
    /// fails with one line naming the holder's pid, and goes through once
    /// the holder is gone.
    #[test]
    fn a_hung_holder_is_named_when_the_wait_runs_out() {
        use std::io::{BufRead, Read};
        use std::process::Stdio;

        const NAME: &str = "lock::tests::a_hung_holder_is_named_when_the_wait_runs_out";
        if let Some(dir) = std::env::var_os(HOLD) {
            let _lock = lock_dir(Path::new(&dir)).unwrap();
            println!("held");
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            return;
        }
        if let Some(dir) = std::env::var_os(TAKE) {
            if let Err(e) = lock_dir(Path::new(&dir)) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            std::process::exit(0);
        }

        let dir = std::env::temp_dir().join(format!("claimdag-hung-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut holder = this_test(NAME)
            .env(HOLD, &dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = std::io::BufReader::new(holder.stdout.take().unwrap()).lines();
        assert!(
            said.any(|line| line.is_ok_and(|l| l == "held")),
            "the holder never took the lock"
        );

        // Starting a process takes milliseconds, so a second bound's worth of
        // room past the wait runs out only on a writer that did not stop at it.
        let started = Instant::now();
        let mut waiter = this_test(NAME)
            .env(TAKE, &dir)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        while waiter.try_wait().unwrap().is_none() && started.elapsed() < 2 * WAIT {
            std::thread::sleep(RETRY);
        }
        let elapsed = started.elapsed();
        let _ = waiter.kill();
        let waited = waiter.wait_with_output().unwrap();
        assert!(elapsed >= WAIT && elapsed < 2 * WAIT, "{elapsed:?}");
        let stderr = String::from_utf8_lossy(&waited.stderr);
        let pid = holder.id();
        assert!(!waited.status.success(), "{stderr}");
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.contains(&format!("held by pid {pid}")), "{stderr}");
        assert!(stderr.contains(&format!("kill {pid}")), "{stderr}");

        // Ended the way the line says.
        // SAFETY: kill has no memory preconditions; the pid is our child's.
        assert_eq!(
            unsafe { libc::kill(pid.try_into().unwrap(), libc::SIGTERM) },
            0
        );
        holder.wait().unwrap();
        let again = this_test(NAME)
            .env(TAKE, &dir)
            .stdout(Stdio::null())
            .output()
            .unwrap();
        assert!(
            again.status.success(),
            "{}",
            String::from_utf8_lossy(&again.stderr)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One holder that never rewrites the record fails the wait. A holder
    /// that stays and rewrites the generation is a live queue: the waiter
    /// stays past one wait and takes the lock when that holder drops it.
    #[test]
    fn a_live_queue_is_not_reported_as_a_stuck_holder() {
        let dir = std::env::temp_dir().join(format!("claimdag-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let held = lock_dir(&dir).unwrap();
        let lock_path = dir.join("lock");
        let dir2 = dir.clone();
        let started = Instant::now();
        let waiter = std::thread::spawn(move || lock_dir(&dir2));
        let pid = std::process::id();
        for gen in 1..13 {
            // Truncate in place so the flock stays on this inode. A rename
            // would leave the waiter blocked on the unlinked file.
            std::fs::write(&lock_path, format!("{pid}\n{gen}\n")).unwrap();
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(held);
        let got = waiter.join().unwrap();
        let elapsed = started.elapsed();
        if let Err(err) = &got {
            panic!("{err}");
        }
        assert!(
            elapsed >= Duration::from_millis(1100) && elapsed < QUEUE_CAP,
            "{elapsed:?}"
        );
        drop(got);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recorded pid that is already gone is not a process to signal.
    #[test]
    fn a_dead_recorded_pid_is_not_a_kill_target() {
        let dir = std::env::temp_dir().join(format!("claimdag-deadpid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lock");
        let pid = 2_000_000_000u32;
        assert!(!pid_alive(pid), "the fixture pid is running");
        std::fs::write(&path, format!("{pid}\n1\n")).unwrap();
        let msg = held(&path);
        assert!(msg.contains("is not running"), "{msg}");
        assert!(!msg.contains(&format!("kill {pid}")), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The section the wait bound rests on, as one command-line write runs
    /// it: lock, load, one upsert, save, unlock, on a graph at the node cap.
    /// Prints the distribution that `measurements/lock-wait.md` records.
    #[test]
    #[ignore = "a measurement; cargo test --release -p claimdag --lib \
                section_at_the_cap -- --ignored --nocapture"]
    fn section_at_the_cap() {
        use crate::graph::{WorkFields, WorkGraph, WorkKind, WorkRole, WorkStatus};
        use crate::id::WorkId;

        // A thousand runs put ten samples above the 99th percentile.
        const RUNS: usize = 1000;

        fn todo(summary: &str) -> WorkFields<'_> {
            WorkFields {
                kind: WorkKind::Task,
                status: WorkStatus::Todo,
                role: WorkRole::Unset,
                parent: WorkId::ZERO,
                actor: WorkId::ZERO,
                summary,
            }
        }

        let dir = std::env::temp_dir().join(format!("claimdag-section-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let seat = WorkId::from_hex("0000000000000000000000000000000f").unwrap();

        // Finished work until prune stops the count growing: that count is
        // the cap, and a seat's graph sits there once it has run long enough.
        let mut graph = WorkGraph::default();
        let mut made = 0usize;
        loop {
            let before = graph.list().len();
            let id = graph
                .upsert(WorkId::ZERO, todo(&format!("work item {made}")))
                .unwrap();
            made += 1;
            graph.claim(id, seat, None).unwrap();
            graph
                .complete(id, WorkStatus::Done, "", seat, None)
                .unwrap();
            if graph.list().len() == before {
                break;
            }
        }
        let nodes = graph.list().len();
        graph.save_dir(&dir).unwrap();
        let bytes = std::fs::metadata(dir.join(crate::snap::SNAP_BIN))
            .unwrap()
            .len();

        let mut times: Vec<f64> = (0..RUNS)
            .map(|n| {
                let start = Instant::now();
                let lock = lock_dir(&dir).unwrap();
                let mut graph = WorkGraph::load_for_write(&dir).unwrap();
                graph
                    .upsert(WorkId::ZERO, todo(&format!("work item {}", made + n)))
                    .unwrap();
                graph.save_dir(&dir).unwrap();
                drop(lock);
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        let at = |q: f64| times[((times.len() - 1) as f64 * q) as usize];
        println!(
            "nodes {nodes}  work.bin {bytes} B  runs {RUNS}  \
             median {:.2} ms  p99 {:.2} ms  max {:.2} ms",
            at(0.5),
            at(0.99),
            at(1.0)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
