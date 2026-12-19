//! Pane state and key handling; drawing lives in [`crate::view`]. Mutations
//! go through [`claimdag::WorkGraph`] with the graph's own guards.

use std::path::{Path, PathBuf};

use claimdag::{WorkGraph, WorkId, WorkStatus};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind};

use crate::forest::{self, Row};
use crate::handles::Handles;

/// What the event loop does after a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Stay in the event loop.
    Continue,
    /// Leave the event loop.
    Quit,
}

/// The bindings, as drawn in the footer.
pub const HELP: &str =
    "c claim  d done  R reclaim  a archive  u unlink  h done?  A archived?  r reload  q quit";

/// The work graph pane.
#[derive(Debug)]
pub struct App {
    dir: PathBuf,
    actor: WorkId,
    handles: Handles,
    /// Rows for the current filter, depth first.
    pub rows: Vec<Row>,
    /// Index into [`Self::rows`].
    pub selected: usize,
    /// Whether finished work is drawn.
    pub show_terminal: bool,
    /// Whether archived work is drawn.
    pub show_archived: bool,
    /// The last thing that happened, drawn in the status line.
    pub message: String,
    /// What the files looked like at the last reload.
    stamp: u64,
    /// Whether the last reload found a corrupt snapshot.
    unreadable: bool,
    /// How long a claim may go quiet before the pane hands it back; the graph
    /// takes the lease per call.
    pub lease: u64,
}

/// The lease the pane offers, which is the one every other seat means too.
pub use claimdag::DEFAULT_LEASE_SECS as DEFAULT_LEASE;

impl App {
    /// Open the pane on a directory.
    #[must_use]
    pub fn open(dir: PathBuf, actor: WorkId) -> Self {
        let handles = Handles::load(&dir);
        let mut app = Self {
            dir,
            actor,
            handles,
            rows: Vec::new(),
            selected: 0,
            show_terminal: false,
            show_archived: false,
            message: String::new(),
            stamp: 0,
            unreadable: false,
            lease: DEFAULT_LEASE,
        };
        app.reload();
        app
    }

    /// The directory this pane is open on.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The id under the cursor, if any.
    #[must_use]
    pub fn selected_id(&self) -> Option<WorkId> {
        self.rows
            .get(self.selected)
            .filter(|row| !row.cycle)
            .map(|row| row.id)
    }

    /// Re-read the graph and rebuild the rows, keeping the cursor on its node.
    pub fn reload(&mut self) {
        let held = self.selected_id();
        self.handles = Handles::load(&self.dir);
        match WorkGraph::open_dir(&self.dir) {
            Ok(graph) => {
                let nodes = graph.list_view(self.show_terminal, self.show_archived);
                self.rows = forest::rows(&nodes, &self.handles);
                if self.unreadable {
                    self.message.clear();
                    self.unreadable = false;
                }
            }
            Err(claimdag::Absent::NoDirectory(_) | claimdag::Absent::NoSnapshot(_)) => {
                self.rows.clear();
                self.unreadable = false;
                self.message = "no graph yet. run claimdag upsert --summary \"...\"".into();
            }
            Err(err @ (claimdag::Absent::Unreadable(_, _) | claimdag::Absent::NotDirectory(_))) => {
                self.rows.clear();
                self.unreadable = true;
                self.message = err.to_string();
            }
        }
        self.stamp = self.snapshot_stamp();
        self.selected = held
            .and_then(|id| self.rows.iter().position(|row| row.id == id))
            .unwrap_or_else(|| self.selected.min(self.rows.len().saturating_sub(1)));
    }

    /// Reload when the files changed under us, so a claim made elsewhere shows
    /// up without anyone pressing a key.
    pub fn poll(&mut self) {
        if self.snapshot_stamp() != self.stamp {
            self.reload();
        }
    }

    /// A hash of the files the pane reads. Write time is not enough: two
    /// saves inside one clock tick share it.
    fn snapshot_stamp(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for name in ["work.bin", "handles.json"] {
            std::fs::read(self.dir.join(name)).ok().hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Load, mutate, save. The graph is the only writer of its own rules.
    ///
    /// The lock is the one the command line and the MCP server take, held from
    /// load to save, so a claim made elsewhere between the two is not
    /// overwritten. A snapshot that does not parse is refused.
    fn mutate(&mut self, done: &str, change: impl FnOnce(&mut WorkGraph) -> Result<(), String>) {
        self.message = match self.locked(change) {
            Err(why) => why,
            Ok(((), warnings)) => labeled(&self.dir, done, &warnings),
        };
        self.reload();
    }

    /// Lock, load for writing, change, save, unlock. Warnings recorded on the
    /// graph come back with the value, so the pane can show them.
    fn locked<T>(
        &self,
        change: impl FnOnce(&mut WorkGraph) -> Result<T, String>,
    ) -> Result<(T, Vec<String>), String> {
        let _lock = claimdag::lock_dir(&self.dir)?;
        let mut graph = WorkGraph::load_for_write(&self.dir).map_err(|e| e.to_string())?;
        let out = change(&mut graph)?;
        let warnings = graph.warnings().to_vec();
        graph.save_dir(&self.dir)?;
        Ok((out, warnings))
    }

    /// Handle one key.
    pub fn handle_key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::Continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Action::Quit,
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = self.rows.len().saturating_sub(1),
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('h') => {
                self.show_terminal = !self.show_terminal;
                self.message = if self.show_terminal {
                    "showing finished work".into()
                } else {
                    "hiding finished work".into()
                };
                self.reload();
            }
            KeyCode::Char('A') => {
                self.show_archived = !self.show_archived;
                self.message = if self.show_archived {
                    "showing archived work".into()
                } else {
                    "hiding archived work".into()
                };
                self.reload();
            }
            KeyCode::Char('c') => self.claim(),
            KeyCode::Char('d') => self.complete(),
            KeyCode::Char('a') => self.archive(),
            KeyCode::Char('u') => self.unlink(),
            KeyCode::Char('R') => self.reclaim(),
            _ => {}
        }
        Action::Continue
    }

    fn move_by(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        self.selected = match delta {
            d if d < 0 => self.selected.saturating_sub(d.unsigned_abs()),
            d => (self.selected + d.unsigned_abs()).min(last),
        };
    }

    fn claim(&mut self) {
        let Some(id) = self.selected_id() else {
            self.message = "select a node".into();
            return;
        };
        let actor = self.actor;
        // No generation: the pane claims what it is looking at, and the graph
        // still refuses one already held by somebody else.
        self.mutate("claimed", |graph| graph.claim(id, actor, None).map(|_| ()));
    }

    /// Hand back every claim quiet longer than the lease, not only the selected one.
    fn reclaim(&mut self) {
        match WorkGraph::open_dir(&self.dir) {
            Err(claimdag::Absent::NoDirectory(_) | claimdag::Absent::NoSnapshot(_)) => {
                self.message = "no graph yet. run claimdag upsert --summary \"...\"".into();
                self.reload();
                return;
            }
            Err(claimdag::Absent::NotDirectory(_) | claimdag::Absent::Unreadable(_, _)) | Ok(_) => {
            }
        }
        let lease = self.lease;
        self.message = match self.locked(|graph| Ok(graph.reclaim(lease).len())) {
            Err(why) => why,
            Ok((0, warnings)) => labeled(
                &self.dir,
                &format!("nothing has been quiet for {lease}s"),
                &warnings,
            ),
            Ok((1, warnings)) => labeled(&self.dir, "handed back 1 claim", &warnings),
            Ok((n, warnings)) => labeled(&self.dir, &format!("handed back {n} claims"), &warnings),
        };
        self.reload();
    }

    fn complete(&mut self) {
        let Some(id) = self.selected_id() else {
            self.message = "select a node".into();
            return;
        };
        let actor = self.actor;
        self.mutate("done", |graph| {
            graph.complete(id, WorkStatus::Done, "", actor, None)
        });
    }

    fn archive(&mut self) {
        let Some(id) = self.selected_id() else {
            self.message = "select a node".into();
            return;
        };
        let actor = self.actor;
        self.mutate("archived", |graph| graph.archive(id, actor));
    }

    /// Drop the first dependency the selected node waits on.
    ///
    /// The first rather than a chosen one, because the pane draws a count and
    /// not the edges; a node with several is unblocked one press at a time.
    fn unlink(&mut self) {
        let Some(id) = self.selected_id() else {
            self.message = "select a node".into();
            return;
        };
        let graph = match WorkGraph::open_dir(&self.dir) {
            Ok(graph) => graph,
            Err(err) => {
                self.message = err.to_string();
                return;
            }
        };
        let Some(dep) = graph.get(id).and_then(|node| node.deps.first().copied()) else {
            self.message = "no edge".into();
            return;
        };
        let actor = self.actor;
        self.mutate("unlinked", |graph| graph.unlink_dep(dep, id, actor));
    }
}

/// The pane's status line, with any warning underneath it. The lines are also
/// appended to `warn.log`. stderr is left alone: the pane owns the screen.
fn labeled(dir: &Path, done: &str, warnings: &[String]) -> String {
    if warnings.is_empty() {
        return done.to_string();
    }
    for line in warnings {
        claimdag::append_warn(dir, line);
    }
    format!("{done}\n{}", warnings.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use claimdag::{WorkFields, WorkKind, WorkRole};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, ratatui::crossterm::event::KeyModifiers::NONE)
    }

    fn seeded(dir: &Path) -> WorkId {
        let mut graph = WorkGraph::default();
        let id = graph.mint_id(WorkKind::Task, WorkId::ZERO, "land the adapter");
        graph
            .upsert(
                id,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Todo,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: WorkId::ZERO,
                    summary: "land the adapter",
                },
            )
            .unwrap();
        graph.save_dir(dir).unwrap();
        id
    }

    fn actor() -> WorkId {
        WorkId::from_hex("0123456789abcdef0123456789abcdef").unwrap()
    }

    #[test]
    fn the_pane_opens_on_what_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let id = seeded(dir.path());
        let app = App::open(dir.path().to_path_buf(), actor());
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.selected_id(), Some(id));
    }

    #[test]
    fn claiming_writes_through_the_graph_and_shows_up_on_reload() {
        let dir = tempfile::tempdir().unwrap();
        let id = seeded(dir.path());
        let mut app = App::open(dir.path().to_path_buf(), actor());
        app.handle_key(key(KeyCode::Char('c')));
        assert_eq!(app.message, "claimed", "{}", app.message);
        let graph = WorkGraph::load_dir(dir.path());
        assert_eq!(graph.get(id).unwrap().assignee, actor());
    }

    /// A torn snapshot is refused by the pane too, and left on disk as it
    /// was, rather than saved over with the one node the key touched.
    #[test]
    fn the_pane_does_not_save_over_a_torn_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        seeded(dir.path());
        let mut app = App::open(dir.path().to_path_buf(), actor());
        let snapshot = dir.path().join(claimdag::SNAP_BIN);
        let whole = std::fs::read(&snapshot).unwrap();
        let torn = &whole[..whole.len() / 2];
        std::fs::write(&snapshot, torn).unwrap();
        app.handle_key(key(KeyCode::Char('c')));
        assert!(app.message.contains("could not be read"), "{}", app.message);
        assert_eq!(std::fs::read(&snapshot).unwrap(), torn);
    }

    /// The pane runs the same call the command line runs, and shows the same
    /// warning when the actor is not the holder.
    #[test]
    fn a_stranger_completes_and_the_pane_labels_it() {
        let dir = tempfile::tempdir().unwrap();
        let id = seeded(dir.path());
        let mut holder = App::open(dir.path().to_path_buf(), actor());
        holder.handle_key(key(KeyCode::Char('c')));

        let other = WorkId::from_hex("fedcba9876543210fedcba9876543210").unwrap();
        let mut stranger = App::open(dir.path().to_path_buf(), other);
        stranger.handle_key(key(KeyCode::Char('d')));
        assert!(
            stranger.message.contains("allow\twarn\tnot-assignee\t"),
            "{}",
            stranger.message
        );
        assert!(WorkGraph::load_dir(dir.path())
            .get(id)
            .unwrap()
            .status
            .is_terminal());
        let log = std::fs::read_to_string(dir.path().join(claimdag::WARN_LOG)).unwrap();
        assert!(log.contains("allow\twarn\tnot-assignee\t"), "{log}");
    }

    #[test]
    fn finished_work_is_hidden_until_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        seeded(dir.path());
        let mut app = App::open(dir.path().to_path_buf(), actor());
        app.handle_key(key(KeyCode::Char('c')));
        app.handle_key(key(KeyCode::Char('d')));
        assert!(app.rows.is_empty());
        app.handle_key(key(KeyCode::Char('h')));
        assert_eq!(app.rows.len(), 1);
    }

    #[test]
    fn a_write_from_elsewhere_arrives_without_a_key_press() {
        let dir = tempfile::tempdir().unwrap();
        seeded(dir.path());
        let mut app = App::open(dir.path().to_path_buf(), actor());
        assert_eq!(app.rows.len(), 1);

        let mut graph = WorkGraph::load_dir(dir.path());
        let extra = graph.mint_id(WorkKind::Task, WorkId::ZERO, "write the tree");
        graph
            .upsert(
                extra,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Todo,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: WorkId::ZERO,
                    summary: "write the tree",
                },
            )
            .unwrap();
        graph.save_dir(dir.path()).unwrap();

        app.poll();
        assert_eq!(app.rows.len(), 2);
    }

    #[test]
    fn the_cursor_stays_on_its_node_across_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let first = seeded(dir.path());
        let mut graph = WorkGraph::load_dir(dir.path());
        let second = graph.mint_id(WorkKind::Task, WorkId::ZERO, "write the tree");
        graph
            .upsert(
                second,
                WorkFields {
                    kind: WorkKind::Task,
                    status: WorkStatus::Todo,
                    role: WorkRole::Unset,
                    parent: WorkId::ZERO,
                    actor: WorkId::ZERO,
                    summary: "write the tree",
                },
            )
            .unwrap();
        graph.save_dir(dir.path()).unwrap();

        let mut app = App::open(dir.path().to_path_buf(), actor());
        let held = app.rows.iter().position(|row| row.id != first).unwrap();
        app.selected = held;
        let id = app.selected_id();
        app.reload();
        assert_eq!(app.selected_id(), id);
    }

    #[test]
    fn unlinking_with_no_edge_says_so_rather_than_writing() {
        let dir = tempfile::tempdir().unwrap();
        seeded(dir.path());
        let mut app = App::open(dir.path().to_path_buf(), actor());
        app.handle_key(key(KeyCode::Char('u')));
        assert_eq!(app.message, "no edge");
    }

    #[test]
    fn opening_an_unreadable_snapshot_surfaces_the_read_error() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = dir.path().join(claimdag::SNAP_BIN);
        std::fs::write(&snapshot, b"corrupt bytes").unwrap();

        let mut app = App::open(dir.path().to_path_buf(), actor());
        assert!(app.rows.is_empty());
        assert!(
            app.message.contains("could not be read"),
            "expected unreadable snapshot error, got: {}",
            app.message
        );

        seeded(dir.path());
        app.poll();
        assert_eq!(app.rows.len(), 1);
        assert_eq!(app.message, "");
    }

    #[test]
    fn opening_a_missing_directory_hints_at_upsert() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let app = App::open(missing, actor());
        assert!(app.rows.is_empty());
        assert!(app.message.contains("claimdag upsert"), "{}", app.message);
    }

    #[test]
    fn reclaim_on_a_missing_directory_does_not_create_work_bin() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing");
        let mut app = App::open(missing.clone(), actor());
        app.handle_key(key(KeyCode::Char('R')));
        assert!(app.message.contains("claimdag upsert"), "{}", app.message);
        assert!(!missing.join(claimdag::SNAP_BIN).exists());
    }
}

#[cfg(test)]
mod reclaim_tests {
    use super::*;
    use claimdag::{WorkFields, WorkKind, WorkRole};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// The pane can act on the stall it is showing, without leaving the pane.
    #[test]
    fn the_pane_hands_back_a_claim_it_shows_as_quiet() {
        let dir = tempfile::tempdir().expect("tempdir");
        let holder = WorkId { hi: 7, lo: 7 };
        let mut graph = WorkGraph::default();
        let node = graph
            .upsert(
                WorkId::ZERO,
                WorkFields {
                    kind: WorkKind::Task,
                    status: claimdag::WorkStatus::Ready,
                    role: WorkRole::Implementor,
                    parent: WorkId::ZERO,
                    actor: holder,
                    summary: "the work",
                },
            )
            .expect("upsert");
        graph.claim(node, holder, None).expect("claim");
        graph.save_dir(dir.path()).expect("save");

        let mut app = App::open(dir.path().to_path_buf(), holder);
        // A live lease is not reclaimed, and the pane says so rather than
        // reporting a count of zero as if something happened.
        app.handle_key(key(KeyCode::Char('R')));
        assert!(
            app.message.contains("nothing has been quiet"),
            "{}",
            app.message
        );
        assert_eq!(
            WorkGraph::load_dir(dir.path())
                .get(node)
                .expect("node")
                .status,
            claimdag::WorkStatus::Claimed
        );

        // A zero lease is every claim past it, which is how this is tested
        // without waiting.
        app.lease = 0;
        app.handle_key(key(KeyCode::Char('R')));
        assert!(app.message.contains("handed back 1"), "{}", app.message);
        assert_eq!(
            WorkGraph::load_dir(dir.path())
                .get(node)
                .expect("node")
                .status,
            claimdag::WorkStatus::Ready
        );
    }

    /// A held node says how long it has been quiet, because the decision to
    /// hand it back cannot be made from a status that reads the same either
    /// way.
    #[test]
    fn a_held_node_shows_how_long_it_has_been_quiet() {
        let mut graph = WorkGraph::default();
        let holder = WorkId { hi: 3, lo: 3 };
        let node = graph
            .upsert(
                WorkId::ZERO,
                WorkFields {
                    kind: WorkKind::Task,
                    status: claimdag::WorkStatus::Ready,
                    role: WorkRole::Implementor,
                    parent: WorkId::ZERO,
                    actor: holder,
                    summary: "the work",
                },
            )
            .expect("upsert");
        let ready = graph.get(node).expect("node").clone();
        assert!(
            crate::forest::quiet_for(&ready).is_none(),
            "unheld work is not quiet"
        );

        graph.claim(node, holder, None).expect("claim");
        let held = graph.get(node).expect("node").clone();
        let quiet = crate::forest::quiet_for(&held).expect("a held node is quiet for a time");
        assert!(quiet.ends_with('s'), "{quiet}");
    }
}
