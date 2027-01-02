use super::*;
use crate::floating::FloatAnchor;

struct OpenTab {
    group: WindowGroupId,
    is_mirror: bool,
}

fn saved_groups(
    order: &[WindowId],
    open_tab: impl Fn(WindowId) -> Option<OpenTab>,
) -> Vec<(WindowGroupId, Vec<WindowId>)> {
    let mut groups: Vec<(WindowGroupId, Vec<WindowId>)> = Vec::new();
    for window_id in order {
        let Some(tab) = open_tab(*window_id).filter(|tab| !tab.is_mirror) else {
            continue;
        };
        match groups.iter_mut().find(|(group, _)| *group == tab.group) {
            Some((_, tabs)) => tabs.push(*window_id),
            None => groups.push((tab.group, vec![*window_id])),
        }
    }
    groups
}

/// Session persistence (`window-save-state`): capture the live window/tab/split
/// topology + per-pane cwd, and rebuild it on launch.
impl App {
    /// Capture the current topology into a serializable [`session::SessionState`].
    /// Windows are grouped by their AppKit tab group (`WindowGroupId`) so each
    /// logical window carries its tabs; the focused window/tab/pane are recorded
    /// as indices into that structure.
    fn capture_session(&self) -> session::SessionState {
        // Group native tabs by logical window, preserving `window_order`.
        let groups = saved_groups(&self.window_order, |window_id| {
            let state = self.windows.get(&window_id)?;
            Some(OpenTab {
                group: state.group,
                is_mirror: state.mirror.is_some(),
            })
        });

        let focused_group = self
            .focused
            .and_then(|id| self.windows.get(&id))
            .map(|s| s.group);
        let focused_window =
            focused_group.and_then(|group| groups.iter().position(|(g, _)| *g == group));

        let windows = groups
            .iter()
            .map(|(_, tabs)| self.capture_window(tabs))
            .collect();

        session::SessionState {
            windows,
            focused_window,
        }
    }

    fn capture_window(&self, tabs: &[WindowId]) -> session::WindowSession {
        let frame = tabs
            .first()
            .and_then(|id| self.windows.get(id))
            .map(|state| capture_window_frame(&state.window));
        // App-wide focus only identifies the tab of the focused group; a
        // background window's selected tab is the one in front of it.
        let focused_tab = saved_focused_tab(tabs, self.focused, |id| {
            self.tab_is_in_front(id).unwrap_or(false)
        });
        let tab_sessions = tabs
            .iter()
            .filter_map(|id| {
                let state = self.windows.get(id)?;
                Some(self.capture_tab(*id, state))
            })
            .collect();
        // Window-anchored floats sit in whichever tab was last on screen.
        let floats = tabs
            .iter()
            .filter_map(|id| Some((*id, self.windows.get(id)?)))
            .flat_map(|(id, state)| self.float_records(id, state, FloatAnchor::Window))
            .collect();
        session::WindowSession {
            frame,
            focused_tab,
            floats,
            tabs: tab_sessions,
        }
    }

    fn capture_tab(&self, window_id: WindowId, state: &WindowState) -> session::TabSession {
        let split = self.split_tree_to_node(window_id, &state.split_tree);
        let mut leaves = Vec::new();
        collect_leaf_ids(&state.split_tree, &mut leaves);
        let focused_leaf = leaves
            .iter()
            .position(|pane| *pane == state.split_focus())
            .unwrap_or(0);
        session::TabSession {
            focused_leaf,
            title: state.title_override.clone(),
            floats: self.float_records(window_id, state, FloatAnchor::Tab),
            split,
        }
    }

    /// floating-panes REQ-017: `state`'s floats on `anchor`, with each one's
    /// cwd, less the workers an IPC spawn started (REL-09).
    fn float_records(
        &self,
        window_id: WindowId,
        state: &WindowState,
        anchor: FloatAnchor,
    ) -> Vec<session::FloatRecord> {
        restorable_float_records(
            &state.floats,
            anchor,
            |id| self.pane_cwd(window_id, id),
            |id| {
                state
                    .surfaces
                    .get(&id)
                    .is_some_and(|surface| surface.orchestration.is_some())
            },
        )
    }

    /// floating-panes REQ-017: respawn a restored tab's floats. Pane-anchored
    /// records pair with the rebuilt tree's leaves in pre-order, the order
    /// they were saved in.
    fn restore_tab_floats(
        &mut self,
        window_id: WindowId,
        tab: &session::TabSession,
        window_floats: &[session::FloatRecord],
    ) {
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        let mut panes = Vec::new();
        collect_leaf_ids(&state.split_tree, &mut panes);
        let mut leaf_floats = Vec::new();
        collect_leaf_floats(&tab.split, &mut leaf_floats);
        let mut pending: Vec<(FloatAnchor, &session::FloatRecord)> = panes
            .iter()
            .zip(&leaf_floats)
            .flat_map(|(pane, records)| {
                records
                    .iter()
                    .map(|record| (FloatAnchor::Pane(*pane), record))
            })
            .collect();
        pending.extend(tab.floats.iter().map(|record| (FloatAnchor::Tab, record)));
        pending.extend(
            window_floats
                .iter()
                .map(|record| (FloatAnchor::Window, record)),
        );
        if pending.is_empty() {
            return;
        }
        let placeholder_grid = GridSize::new(self.config.cols, self.config.rows);
        let placeholder_rect = PaneRectApp::new(
            0,
            0,
            state.surface_config.width,
            state.surface_config.height,
        );
        let auto_approve_enabled = state.auto_approve_enabled.clone();
        let redraw_floor = state.redraw_floor.clone();
        for (anchor, record) in pending {
            let id = PaneId::alloc();
            let surface = match self.spawn_float_surface(
                window_id,
                id,
                placeholder_grid,
                placeholder_rect,
                record.cwd.clone(),
                auto_approve_enabled.clone(),
                redraw_floor.clone(),
                // A restored float is no worker (orchestration is not
                // restored), so IPC does not see it.
                super::floating::float_ipc_exposure(),
            ) {
                Ok(surface) => surface,
                Err(err) => {
                    log::warn!("session restore: failed to spawn floating pane: {err}");
                    continue;
                }
            };
            if let Some(state) = self.windows.get_mut(&window_id) {
                state.surfaces.insert(id, surface);
                state.floats.restore(id, anchor, record);
            }
        }
        self.relayout_and_resize_window(window_id);
    }

    fn split_tree_to_node(&self, window_id: WindowId, tree: &SplitTree) -> session::PaneNode {
        match tree {
            SplitTree::Leaf { pane } => session::PaneNode::Leaf {
                resume: self.pane_resume_command(window_id, *pane),
                cwd: self.pane_cwd(window_id, *pane),
                // Only claim a snapshot while persistence is on: with the key
                // absent, the launch collector treats the file as an orphan
                // and the directory drains itself.
                scrollback: self
                    .scrollback_persist_enabled()
                    .then(|| {
                        self.windows
                            .get(&window_id)
                            .and_then(|state| state.surfaces.get(pane))
                            .and_then(|surface| surface.scrollback_key.clone())
                    })
                    .flatten(),
                floats: self.windows.get(&window_id).map_or_else(Vec::new, |state| {
                    self.float_records(window_id, state, FloatAnchor::Pane(*pane))
                }),
                remote: self
                    .windows
                    .get(&window_id)
                    .and_then(|state| state.surfaces.get(pane))
                    .and_then(|surface| match &surface.transport {
                        SurfaceTransport::Local(_) => None,
                        SurfaceTransport::Remote(remote) => Some(saved_remote(remote)),
                    }),
            },
            SplitTree::Split {
                orientation,
                ratio,
                first,
                second,
            } => session::PaneNode::Split {
                orientation: orientation_to_session(*orientation),
                ratio: *ratio,
                first: Box::new(self.split_tree_to_node(window_id, first)),
                second: Box::new(self.split_tree_to_node(window_id, second)),
            },
        }
    }

    /// Persist the current session to disk (atomic). A no-op while restoring,
    /// when `window-save-state = never`, or when no local windows are live — the last
    /// case deliberately leaves the previously written file intact so the
    /// close-last-window path still restores that final window next launch.
    pub(super) fn persist_session(&mut self) {
        if self.restoring || !self.config.window_save_state.restores() || self.windows.is_empty() {
            return;
        }
        let Some(path) = noa_config::session_state_path() else {
            return;
        };
        let state = self.capture_session();
        if state.windows.is_empty() {
            return;
        }
        self.session_persister.save(path, state);
    }

    /// Restore the saved session on launch, if enabled and present. Suppressed
    /// entirely by `window-save-state = never` or an explicit CLI grid size. A
    /// missing/malformed/empty file is a silent no-op — startup is never
    /// blocked by session state.
    pub(super) fn restore_session_if_enabled(&mut self, event_loop: &ActiveEventLoop) {
        let saved = noa_config::session_state_path().and_then(|path| session::load(&path));
        // Collect before any early return: snapshots outlive the setting that
        // wrote them, so turning restore (or persistence) off must still drain
        // the directory rather than stranding records on disk forever.
        let referenced = saved
            .as_ref()
            .map(referenced_scrollback_keys)
            .unwrap_or_default();
        self.collect_scrollback_snapshots(referenced.clone());
        // Fan the reads and inflates out before the restore loop, so the winit
        // thread pays one pane's worth of latency rather than every pane's.
        self.preload_scrollback_records(&referenced);

        if !self.config.window_save_state.restores() || self.config.cli_grid_override {
            return;
        }
        let Some(mut state) = saved else {
            return;
        };
        if state.windows.is_empty() {
            return;
        }
        if let Some(path) = noa_config::session_state_path()
            && let Err(err) = session::forget_resume_commands(&path, &state)
        {
            log::warn!(
                "session restore: not resuming programs, as the session file kept them: {err}"
            );
            state.forget_resume_commands();
        }
        self.restoring = true;
        self.restore_session(event_loop, &state);
        self.restoring = false;
        // Anything left belongs to a pane that failed to spawn.
        self.pending_records.clear();
    }

    fn restore_session(&mut self, event_loop: &ActiveEventLoop, state: &session::SessionState) {
        // One entry per saved logical window: the native-tab `WindowId`s
        // spawned for it, in tab order, used to restore focus at the end.
        let mut restored_groups: Vec<Vec<WindowId>> = Vec::new();
        for window in &state.windows {
            let mut tab_ids = Vec::new();
            for tab in &window.tabs {
                // The first tab starts a fresh logical window (tab group);
                // the rest join it, matching how `new tab` vs `new window`
                // pick a group.
                let target = if tab_ids.is_empty() {
                    SpawnTarget::NewWindow
                } else {
                    SpawnTarget::CurrentWindow
                };
                let first_leaf_cwd = tab.split.first_leaf_cwd();
                let spawn_result = match tab.split.first_leaf_remote() {
                    Some(remote) => {
                        self.spawn_detached_remote_tab(event_loop, target, saved_identity(remote))
                    }
                    None => self.spawn_tab_with_cwd(event_loop, target, Some(first_leaf_cwd)),
                };
                let window_id = match spawn_result {
                    Ok(window_id) => window_id,
                    Err(err) => {
                        log::warn!("session restore: failed to spawn tab: {err}");
                        continue;
                    }
                };
                tab_ids.push(window_id);
                if let Some(state) = self.windows.get_mut(&window_id) {
                    state.title_override = tab.title.clone();
                }
                // The tab's initial surface *is* the tree's first leaf, so its
                // record loads here; `materialize_tab` handles the rest once
                // their surfaces exist.
                if let Some(root_pane) = self.windows.get(&window_id).map(|s| s.focused_pane) {
                    self.restore_pane_record(
                        window_id,
                        root_pane,
                        tab.split.first_leaf_scrollback(),
                    );
                    self.resume_program(
                        window_id,
                        root_pane,
                        tab.split.first_leaf_resume(),
                        tab.split.first_leaf_cwd().as_deref(),
                    );
                }
                self.materialize_tab(window_id, tab);
                // The window's own floats ride on its first restored tab;
                // whichever tab comes to the front adopts them.
                let window_floats: &[session::FloatRecord] = if tab_ids.len() == 1 {
                    &window.floats
                } else {
                    &[]
                };
                self.restore_tab_floats(window_id, tab, window_floats);
            }
            if let Some(first) = tab_ids.first() {
                self.apply_window_frame(*first, window.frame.as_ref());
            }
            restored_groups.push(tab_ids);
        }

        // Re-select each group's saved tab before restoring app-wide focus, so
        // background windows come back showing the tab they were left on.
        for (group, saved) in restored_groups.iter().zip(&state.windows) {
            #[cfg(target_os = "macos")]
            if group.first().and_then(|id| self.window_tab_hosting(*id))
                == Some(sidebar::TabHosting::Native)
            {
                if saved.focused_tab != 0
                    && saved.focused_tab < group.len()
                    && let Some(state) = group.first().and_then(|id| self.windows.get(id))
                {
                    state.window.select_tab_at_index(saved.focused_tab);
                }
                continue;
            }
            // Each spawned tab took the front of its shared OS window,
            // leaving the group's last tab in front; bring the saved one
            // forward.
            if let Some(&tab) = group.get(saved.focused_tab) {
                self.activate_tab(tab);
            }
        }

        if let Some(focused_window) = state.focused_window
            && let (Some(group), Some(saved)) = (
                restored_groups.get(focused_window),
                state.windows.get(focused_window),
            )
            && let Some(window_id) = group.get(saved.focused_tab).or_else(|| group.first())
        {
            self.focus_tab(*window_id);
        }
    }

    /// Rebuild a tab's saved split topology onto its just-spawned single pane.
    /// The initial pane becomes the tree's first (left-most) leaf — its cwd was
    /// already set at spawn — and fresh panes are spawned for every other leaf.
    fn materialize_tab(&mut self, window_id: WindowId, tab: &session::TabSession) {
        if tab.split.leaf_count() <= 1 {
            return;
        }
        let Some((root_pane, placeholder_rect)) = self.windows.get(&window_id).map(|state| {
            (
                state.focused_pane,
                PaneRectApp::new(
                    0,
                    0,
                    state.surface_config.width,
                    state.surface_config.height,
                ),
            )
        }) else {
            return;
        };

        let mut minter = PaneMinter {
            root: Some(root_pane),
        };
        let mut leaves = Vec::new();
        let tree = build_split_tree(&tab.split, &mut minter, &mut leaves);

        // Spawn surfaces for the non-root leaves before mutating window state.
        // A rough grid/rect is fine —
        // `relayout_and_resize_window` fixes every pane's geometry below.
        let placeholder_grid = GridSize::new(self.config.cols, self.config.rows);
        let Some((auto_approve_enabled, redraw_floor)) =
            self.windows.get(&window_id).map(|state| {
                (
                    state.auto_approve_enabled.clone(),
                    state.redraw_floor.clone(),
                )
            })
        else {
            return;
        };
        let mut spawned = Vec::new();
        let mut spawn_failed = false;
        for leaf in &leaves {
            if leaf.is_root {
                continue;
            }
            if let Some(remote) = &leaf.remote {
                spawned.push((
                    leaf.pane,
                    self.detached_remote_surface(
                        placeholder_grid,
                        placeholder_rect,
                        saved_identity(remote.clone()),
                    ),
                ));
            } else {
                match self.spawn_pane_surface(
                    window_id,
                    leaf.pane,
                    placeholder_grid,
                    placeholder_rect,
                    leaf.cwd.clone(),
                    auto_approve_enabled.clone(),
                    redraw_floor.clone(),
                ) {
                    Ok(surface) => spawned.push((leaf.pane, surface)),
                    Err(err) => {
                        spawn_failed = true;
                        log::warn!("session restore: failed to spawn split pane: {err}");
                    }
                }
            }
        }
        if spawn_failed {
            for (_, mut surface) in spawned {
                surface.shutdown();
            }
            log::warn!(
                "session restore: skipped split topology because one or more panes failed to spawn"
            );
            return;
        }

        let focused_pane = leaves
            .get(tab.focused_leaf)
            .map(|leaf| leaf.pane)
            .unwrap_or(root_pane);
        let remote_cards = leaves
            .iter()
            .filter(|leaf| !leaf.is_root)
            .filter_map(|leaf| {
                leaf.remote
                    .as_ref()
                    .map(|remote| (leaf.pane, saved_identity(remote.clone())))
            })
            .collect::<Vec<_>>();
        if let Some(state) = self.windows.get_mut(&window_id) {
            state.split_tree = tree;
            for (pane, surface) in spawned {
                state.surfaces.insert(pane, surface);
            }
            if state.surfaces.contains_key(&focused_pane) {
                state.focused_pane = focused_pane;
                state.last_mouse_pane = Some(focused_pane);
            }
        }
        for (pane_id, identity) in remote_cards {
            self.register_remote_session_card(window_id, pane_id, &identity);
        }
        for leaf in &leaves {
            if leaf.is_root || leaf.remote.is_some() {
                continue;
            }
            self.restore_pane_record(window_id, leaf.pane, leaf.scrollback.clone());
            self.resume_program(
                window_id,
                leaf.pane,
                leaf.resume.clone(),
                leaf.cwd.as_deref(),
            );
        }
        self.relayout_and_resize_window(window_id);
    }

    /// Record the authenticated Program Resume reports, in the order they
    /// were sent, on the pane that sent them, and save the session when the
    /// record changed, so a crash afterwards still finds it.
    pub(super) fn record_program_resumes(
        &mut self,
        window_id: WindowId,
        pane_id: PaneId,
        reports: Vec<noa_grid::ProgramResumeReport>,
    ) {
        let Some(window_id) = self.resolve_pane_window(window_id, pane_id) else {
            return;
        };
        let Some(surface) = self
            .windows
            .get_mut(&window_id)
            .and_then(|state| state.surfaces.get_mut(&pane_id))
        else {
            return;
        };
        let pane_child = surface.child_pid;
        let procs = noa_pty::ProcSnapshot::capture().procs;
        let before = surface.program_resume.clone();
        surface.program_resume = crate::program_resume::apply_reports(
            surface.program_resume.take(),
            reports,
            crate::program_resume::token(),
            crate::program_resume::now_secs(),
            |pid| crate::program_resume::owner_start_in_pane(&procs, pid, pane_child?),
        );
        if surface.program_resume != before {
            self.persist_session();
        }
    }

    /// The pane's resume command for the saved session, while the program
    /// that reported it still runs.
    fn pane_resume_command(
        &self,
        window_id: WindowId,
        pane: PaneId,
    ) -> Option<session::ResumeCommand> {
        let command = self
            .windows
            .get(&window_id)?
            .surfaces
            .get(&pane)?
            .program_resume
            .as_ref()?;
        let procs = noa_pty::ProcSnapshot::capture().procs;
        crate::program_resume::owner_still_runs(&procs, command).then(|| session::ResumeCommand {
            argv: command.argv.clone(),
            cwd: command.cwd.clone(),
        })
    }

    /// Type a restored pane's resume command into its shell, once: the
    /// pane's own record starts empty, so the program must report again to
    /// be resumed after the next restart. A pane whose `command` is not a
    /// shell gets nothing typed into it.
    fn resume_program(
        &mut self,
        window_id: WindowId,
        pane: PaneId,
        resume: Option<session::ResumeCommand>,
        pane_cwd: Option<&str>,
    ) {
        let Some(resume) = resume else {
            return;
        };
        let runs_shell = self
            .windows
            .get(&window_id)
            .and_then(|state| state.surfaces.get(&pane))
            .is_some_and(|surface| surface.runs_shell);
        if !runs_shell {
            return;
        }
        let Some(line) =
            crate::program_resume::command_line(&resume.argv, resume.cwd.as_deref(), pane_cwd)
        else {
            return;
        };
        self.write_pane_pty_bytes(window_id, pane, format!("{line}\r").into_bytes());
    }

    fn apply_window_frame(&self, window_id: WindowId, frame: Option<&session::WindowFrame>) {
        let Some(frame) = frame else {
            return;
        };
        let Some(state) = self.windows.get(&window_id) else {
            return;
        };
        if let Some((x, y)) = frame.position {
            state.window.set_outer_position(LogicalPosition::new(x, y));
        }
        let _ = state
            .window
            .request_inner_size(LogicalSize::new(frame.width, frame.height));
    }
}

/// Mints pane ids while rebuilding a saved split tree, handing out the existing
/// initial pane (`root`) for the first leaf and a fresh process-global id
/// ([`PaneId::alloc`]) for every leaf after that. Saved sessions never
/// persist the old `PaneId` values (`session::PaneNode` carries only cwd/
/// remote info), so there is nothing to seed the allocator from — every
/// restored pane simply gets whatever id is next in line.
struct PaneMinter {
    root: Option<PaneId>,
}

impl PaneMinter {
    /// Returns the next pane id and whether it is the reused initial pane.
    fn mint(&mut self) -> (PaneId, bool) {
        match self.root.take() {
            Some(pane) => (pane, true),
            None => (PaneId::alloc(), false),
        }
    }
}

fn saved_remote(remote: &RemoteSurfaceTransport) -> session::RemotePane {
    session::RemotePane {
        endpoint: remote.identity.endpoint.clone(),
        pane_id: remote.identity.pane_id,
        cached_title: remote.identity.cached_title.clone(),
        server_instance: remote.server_instance(),
    }
}

pub(super) fn saved_identity(
    remote: session::RemotePane,
) -> crate::remote_attach::RemotePaneIdentity {
    crate::remote_attach::RemotePaneIdentity {
        endpoint: remote.endpoint,
        pane_id: remote.pane_id,
        cached_title: remote.cached_title,
        server_instance: remote.server_instance,
    }
}

/// A leaf of a rebuilt split tree: its minted pane id, saved cwd, and whether
/// it reuses the tab's initial pane (whose surface already exists).
struct LeafSpec {
    pane: PaneId,
    cwd: Option<String>,
    remote: Option<session::RemotePane>,
    /// The leaf's persisted scrollback key, restored into the pane once its
    /// surface exists.
    scrollback: Option<String>,
    resume: Option<session::ResumeCommand>,
    is_root: bool,
}

/// Build a `SplitTree` from a saved [`session::PaneNode`], minting pane ids and
/// collecting the leaves in pre-order (matching [`collect_leaf_ids`] and the
/// serialized `focused_leaf` index).
fn build_split_tree(
    node: &session::PaneNode,
    minter: &mut PaneMinter,
    leaves: &mut Vec<LeafSpec>,
) -> SplitTree {
    match node {
        session::PaneNode::Leaf {
            cwd,
            remote,
            scrollback,
            resume,
            ..
        } => {
            let (pane, is_root) = minter.mint();
            leaves.push(LeafSpec {
                pane,
                cwd: cwd.clone(),
                remote: remote.clone(),
                scrollback: scrollback.clone(),
                resume: resume.clone(),
                is_root,
            });
            SplitTree::leaf(pane)
        }
        session::PaneNode::Split {
            orientation,
            ratio,
            first,
            second,
        } => {
            let first_tree = build_split_tree(first, minter, leaves);
            let second_tree = build_split_tree(second, minter, leaves);
            SplitTree::split(
                orientation_from_session(*orientation),
                *ratio,
                first_tree,
                second_tree,
            )
        }
    }
}

/// Every snapshot key a saved session claims. Anything else in the snapshot
/// directory is an orphan the collector may drop.
fn referenced_scrollback_keys(state: &session::SessionState) -> std::collections::HashSet<String> {
    fn walk(node: &session::PaneNode, out: &mut std::collections::HashSet<String>) {
        match node {
            session::PaneNode::Leaf { scrollback, .. } => {
                if let Some(key) = scrollback {
                    out.insert(key.clone());
                }
            }
            session::PaneNode::Split { first, second, .. } => {
                walk(first, out);
                walk(second, out);
            }
        }
    }
    let mut out = std::collections::HashSet::new();
    for window in &state.windows {
        for tab in &window.tabs {
            walk(&tab.split, &mut out);
        }
    }
    out
}

/// Each leaf's float records, in the pre-order [`collect_leaf_ids`] uses.
fn collect_leaf_floats<'a>(node: &'a session::PaneNode, out: &mut Vec<&'a [session::FloatRecord]>) {
    match node {
        session::PaneNode::Leaf { floats, .. } => out.push(floats),
        session::PaneNode::Split { first, second, .. } => {
            collect_leaf_floats(first, out);
            collect_leaf_floats(second, out);
        }
    }
}

fn collect_leaf_ids(tree: &SplitTree, out: &mut Vec<PaneId>) {
    match tree {
        SplitTree::Leaf { pane } => out.push(*pane),
        SplitTree::Split { first, second, .. } => {
            collect_leaf_ids(first, out);
            collect_leaf_ids(second, out);
        }
    }
}

fn orientation_to_session(orientation: SplitOrientation) -> session::Orientation {
    match orientation {
        SplitOrientation::Horizontal => session::Orientation::Horizontal,
        SplitOrientation::Vertical => session::Orientation::Vertical,
    }
}

fn orientation_from_session(orientation: session::Orientation) -> SplitOrientation {
    match orientation {
        session::Orientation::Horizontal => SplitOrientation::Horizontal,
        session::Orientation::Vertical => SplitOrientation::Vertical,
    }
}

/// Index of the tab to record as a group's selected tab: the app-focused
/// window when it belongs to this group, otherwise the natively selected tab,
/// otherwise the first.
fn saved_focused_tab(
    tabs: &[WindowId],
    focused: Option<WindowId>,
    is_selected: impl Fn(WindowId) -> bool,
) -> usize {
    focused
        .and_then(|focused| tabs.iter().position(|id| *id == focused))
        .or_else(|| tabs.iter().position(|id| is_selected(*id)))
        .unwrap_or(0)
}

/// Read a window's logical-pixel frame (scale-independent) for persistence.
/// The position may be unavailable on some platforms; the size always is.
fn capture_window_frame(window: &Window) -> session::WindowFrame {
    let scale = window.scale_factor();
    let size = window.inner_size().to_logical::<f64>(scale);
    let position = window
        .outer_position()
        .ok()
        .map(|position| position.to_logical::<f64>(scale))
        .map(|position| (position.x, position.y));
    session::WindowFrame {
        position,
        width: size.width,
        height: size.height,
    }
}

/// `floats`' records on `anchor`, leaving out the floats `is_worker` names
/// (REL-09): an IPC-spawned worker's program is gone after a relaunch and the
/// orchestration is not restored, so it would come back as a bare shell —
/// one per stowed worker, piled over the board's pane past any float limit.
fn restorable_float_records(
    floats: &crate::floating::FloatSet,
    anchor: FloatAnchor,
    cwd: impl Fn(PaneId) -> Option<String>,
    is_worker: impl Fn(PaneId) -> bool,
) -> Vec<session::FloatRecord> {
    let mut kept = floats.clone();
    for float in floats.floats().iter().filter(|float| is_worker(float.id)) {
        kept.remove(float.id);
    }
    kept.records_on(anchor, cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    // REL-09: a relaunch brought every stowed worker back as a shell float
    // over the board's pane; only the user's own floats are recorded.
    #[test]
    fn ipc_spawned_worker_floats_are_not_recorded() {
        let anchor = FloatAnchor::Pane(PaneId::new(1));
        let record = |seq| session::FloatRecord {
            origin: (0.1, 0.1),
            size: (0.5, 0.5),
            collapsed: false,
            seq,
            z: seq,
            cwd: None,
            strip_moved: false,
        };
        let mut floats = crate::floating::FloatSet::default();
        floats.restore(PaneId::new(5), anchor, &record(1));
        floats.restore(PaneId::new(6), anchor, &record(2));

        let records = restorable_float_records(
            &floats,
            anchor,
            |id| Some(format!("/cwd/{}", id.get())),
            |id| id == PaneId::new(6),
        );

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].cwd.as_deref(), Some("/cwd/5"));
        assert_eq!(floats.floats().len(), 2, "the live set is untouched");
    }

    #[test]
    fn saved_focused_tab_prefers_app_focus_then_native_selection() {
        let tabs: Vec<WindowId> = (0..3).map(|i| WindowId::from(i as u64)).collect();
        // Focused window in this group wins.
        assert_eq!(saved_focused_tab(&tabs, Some(tabs[2]), |_| false), 2);
        // Focus elsewhere: the natively selected tab is recorded.
        let other = WindowId::from(99u64);
        assert_eq!(saved_focused_tab(&tabs, Some(other), |id| id == tabs[1]), 1);
        // Nothing selected: first tab.
        assert_eq!(saved_focused_tab(&tabs, None, |_| false), 0);
    }

    #[test]
    fn the_session_file_holds_the_local_windows_only() {
        let tab = |id: u64| WindowId::from(id);
        let order = [tab(1), tab(2), tab(3), tab(4), tab(5)];
        let open_tab = |id: WindowId| {
            let (group, is_mirror) = match u64::from(id) {
                1 | 4 => (1, false),
                2 | 3 => (2, true),
                _ => (3, false),
            };
            Some(OpenTab {
                group: WindowGroupId(group),
                is_mirror,
            })
        };
        assert_eq!(
            saved_groups(&order, open_tab),
            [
                (WindowGroupId(1), vec![tab(1), tab(4)]),
                (WindowGroupId(3), vec![tab(5)]),
            ]
        );
        assert_eq!(saved_groups(&[tab(2), tab(3)], open_tab), []);
    }

    #[test]
    fn split_rebuild_keeps_remote_identity_on_the_original_leaf() {
        let remote = session::RemotePane {
            endpoint: "server.local:61771".to_string(),
            pane_id: 19,
            cached_title: Some("remote editor".to_string()),
            server_instance: None,
        };
        let node = session::PaneNode::Split {
            orientation: session::Orientation::Horizontal,
            ratio: 0.5,
            first: Box::new(session::PaneNode::Leaf {
                resume: None,
                cwd: None,
                remote: Some(remote.clone()),
                scrollback: None,
                floats: Vec::new(),
            }),
            second: Box::new(session::PaneNode::Leaf {
                resume: None,
                cwd: Some("/local".to_string()),
                remote: None,
                scrollback: None,
                floats: Vec::new(),
            }),
        };
        let root = PaneId::new(7);
        let mut minter = PaneMinter { root: Some(root) };
        let mut leaves = Vec::new();

        let _tree = build_split_tree(&node, &mut minter, &mut leaves);

        assert_eq!(leaves.len(), 2);
        assert_eq!(leaves[0].pane, root);
        assert!(leaves[0].is_root);
        assert_eq!(leaves[0].remote, Some(remote));
        assert_eq!(leaves[1].cwd.as_deref(), Some("/local"));
        assert_eq!(leaves[1].remote, None);
    }

    #[test]
    fn only_a_device_pane_is_saved_with_the_server_that_listed_it() {
        let saved = |endpoint: &str| {
            saved_remote(&RemoteSurfaceTransport::detached(
                crate::remote_attach::RemotePaneIdentity {
                    endpoint: endpoint.to_string(),
                    pane_id: 19,
                    cached_title: None,
                    server_instance: Some("a".to_string()),
                },
            ))
            .server_instance
        };
        assert_eq!(saved("device:home-mini").as_deref(), Some("a"));
        assert_eq!(saved("server.local:61771"), None);
    }

    #[test]
    fn a_saved_device_leaf_comes_back_as_a_detached_pane_of_that_device() {
        let state = session::parse(
            r#"{"version":4,"focused_window":0,"windows":[{"frame":null,"focused_tab":0,"floats":[],
            "tabs":[{"focused_leaf":0,"title":null,"floats":[],"split":{"type":"leaf","cwd":null,
            "remote":{"endpoint":"device:home-mini","pane_id":19,"cached_title":null},
            "scrollback":null,"floats":[]}}]}]}"#,
        )
        .unwrap();
        let mut leaves = Vec::new();
        build_split_tree(
            &state.windows[0].tabs[0].split,
            &mut PaneMinter { root: None },
            &mut leaves,
        );

        let restored = RemoteSurfaceTransport::detached(saved_identity(
            leaves.remove(0).remote.expect("a remote leaf"),
        ));

        assert_eq!(restored.identity.endpoint, "device:home-mini");
        assert_eq!(restored.identity.pane_id, 19);
        assert!(restored.identity.is_device());
        assert_eq!(
            *restored.state.lock(),
            crate::remote_attach::RemoteAttachState::Detached
        );
        assert!(restored.connection.is_none());
    }
}
