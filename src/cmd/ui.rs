use std::io;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::Result;
use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap},
    Frame, Terminal,
};

use crate::config;
use crate::name::{tmux_session, validate_name};
use crate::sandbox::{agent, core, metadata, provider, pull, push, tmux};

// ── Data ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SandboxInfo {
    name: String,
    provider_status: String,
    agent: String,
    tmux_active: bool,
    projects: Vec<String>,
}

fn load_sandboxes() -> Vec<SandboxInfo> {
    let names = metadata::list_sandbox_names();
    let mut result = Vec::new();
    for name in names {
        let sandbox_type = metadata::read_type(&name);
        let prov = match provider::create_provider(&sandbox_type) {
            Ok(p) => p,
            Err(_) => continue,
        };
        let agent_type = metadata::read_agent(&name);
        let agent_display = agent::provider::create_agent(&agent_type)
            .map(|a| a.agent_type().to_string())
            .unwrap_or_else(|_| format!("{}(?)", agent_type));
        let prov_status = prov.status(&name).to_string();
        let session = tmux_session(&name);
        let tmux_active = tmux::has_session(&session);
        let projects = metadata::read_projects(&name);
        result.push(SandboxInfo {
            name,
            provider_status: prov_status,
            agent: agent_display,
            tmux_active,
            projects,
        });
    }
    result
}

/// Load the cached sandbox list from disk, if available.
fn load_cached_sandboxes() -> Option<Vec<SandboxInfo>> {
    let path = config::ui_cache_path();
    let data = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&data).ok()
}

/// Write the sandbox list to the disk cache.
fn save_sandbox_cache(sandboxes: &[SandboxInfo]) {
    let path = config::ui_cache_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(data) = serde_json::to_string(sandboxes) {
        let _ = std::fs::write(&path, data);
    }
}

// ── MRU / UI state persistence ────────────────────────────────────────────────

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct UiState {
    /// Sandbox names ordered most-recently-used first.
    recent: Vec<String>,
}

fn load_ui_state() -> UiState {
    let path = config::ui_state_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_ui_state(state: &UiState) {
    let path = config::ui_state_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(data) = serde_json::to_string(state) {
        let _ = std::fs::write(&path, data);
    }
}

// ── Fuzzy matching ────────────────────────────────────────────────────────────

/// Case-insensitive subsequence match: returns true if every character of
/// `query` appears in `text` in order (with arbitrary characters in between).
fn fuzzy_match(query: &str, text: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut text_chars = text.chars().flat_map(|c| c.to_lowercase());
    'outer: for qc in query.chars().flat_map(|c| c.to_lowercase()) {
        loop {
            match text_chars.next() {
                Some(tc) if tc == qc => continue 'outer,
                Some(_) => {}
                None => return false,
            }
        }
    }
    true
}

// ── MRU-first sort ────────────────────────────────────────────────────────────

/// Return `sandboxes` re-ordered so that entries in `recent` come first
/// (in MRU order), followed by all remaining entries in alphabetical order.
fn sort_by_mru(sandboxes: &[SandboxInfo], recent: &[String]) -> Vec<SandboxInfo> {
    let mut result: Vec<SandboxInfo> = Vec::new();
    for name in recent {
        if let Some(s) = sandboxes.iter().find(|s| &s.name == name) {
            result.push(s.clone());
        }
    }
    let mut rest: Vec<SandboxInfo> = sandboxes
        .iter()
        .filter(|s| !recent.contains(&s.name))
        .cloned()
        .collect();
    rest.sort_by(|a, b| a.name.cmp(&b.name));
    result.extend(rest);
    result
}

// ── Screens ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Screen {
    Dashboard,
    Create,
    Output,
    Pull,
    Push,
}

/// Sub-state for the Pull screen.
#[derive(Debug, PartialEq)]
enum PullPhase {
    /// Downloading project + computing diff in a background thread.
    Loading,
    /// Info ready — showing commits + diff stat, waiting for action key.
    Review,
    /// Running the chosen git operation in a background thread.
    Applying,
    /// A git conflict occurred; message is displayed. Press Esc to continue.
    Conflict(String),
    /// All projects processed.
    Done,
}

/// Sub-state for the Push screen.
#[derive(Debug, PartialEq)]
enum PushPhase {
    /// Inspecting host vs sandbox via SSH in a background thread.
    Loading,
    /// Info ready — showing commits to push, waiting for action key.
    Review,
    /// Bundling + uploading + rebasing in a background thread.
    Applying,
    /// Rebase conflict; message is displayed. Esc continues to next project.
    Conflict(String),
    /// All projects processed.
    Done,
}

#[derive(Debug, Clone, PartialEq)]
enum CreateField {
    Name,
    Agent,
    Projects,
    Prompt,
}

impl CreateField {
    fn next(&self) -> Self {
        match self {
            Self::Name => Self::Agent,
            Self::Agent => Self::Projects,
            Self::Projects => Self::Prompt,
            Self::Prompt => Self::Name,
        }
    }
    fn prev(&self) -> Self {
        match self {
            Self::Name => Self::Prompt,
            Self::Agent => Self::Name,
            Self::Projects => Self::Agent,
            Self::Prompt => Self::Projects,
        }
    }
}

// ── App state ─────────────────────────────────────────────────────────────────

struct App {
    // Screen
    screen: Screen,

    // Dashboard
    sandboxes: Vec<SandboxInfo>,
    dashboard_state: ListState,
    confirm_delete: Option<String>, // sandbox name awaiting confirmation
    /// Receives the initial sandbox list from the background load thread.
    loading_rx: Option<mpsc::Receiver<Vec<SandboxInfo>>>,
    /// Receives a refreshed sandbox list from a background refresh thread.
    refresh_rx: Option<mpsc::Receiver<Vec<SandboxInfo>>>,

    // Dashboard search / command mode
    /// Current fuzzy-filter query (search mode).
    dash_query: String,
    /// When Some, the user has pressed `:` and is typing a command.
    /// The string accumulates the command characters typed so far.
    dash_cmd_buf: Option<String>,
    /// MRU sandbox list (most-recently-used first), persisted to ui-state.json.
    sandbox_mru: Vec<String>,

    // Create form
    form_name: String,
    form_agent: usize,          // 0 = opencode, 1 = claude
    form_projects: Vec<(String, bool)>,
    form_project_cursor: usize,
    form_field: CreateField,
    form_prompt: String,
    form_error: Option<String>,
    /// Receives the project list from the background discovery thread.
    form_projects_rx: Option<mpsc::Receiver<Vec<(String, bool)>>>,

    // Output (create progress)
    output_lines: Vec<String>,
    output_rx: Option<mpsc::Receiver<Result<(), String>>>,
    output_log_rx: Option<mpsc::Receiver<String>>,
    output_scroll: usize,
    output_done: bool,
    output_error: Option<String>,
    output_session: String,

    // Pull screen
    pull_sandbox: String,
    pull_projects: Vec<String>,
    pull_project_idx: usize,
    pull_phase: PullPhase,
    pull_log: Vec<String>,
    /// Receives log lines from background prepare/apply threads.
    pull_log_rx: Option<mpsc::Receiver<String>>,
    /// Receives the prepared ProjectPullInfo (or None = skip) from the prepare thread.
    pull_info_rx: Option<mpsc::Receiver<anyhow::Result<Option<pull::ProjectPullInfo>>>>,
    /// Receives the PullActionResult from the apply thread.
    pull_apply_rx: Option<mpsc::Receiver<pull::PullActionResult>>,
    /// Current project info, held between Review and apply.
    pull_current_info: Option<pull::ProjectPullInfo>,
    /// Temp directory kept alive for the whole pull session.
    pull_tmpdir: Option<tempfile::TempDir>,

    // Push screen
    push_sandbox: String,
    push_projects: Vec<String>,
    push_project_idx: usize,
    push_phase: PushPhase,
    push_log: Vec<String>,
    /// When true, this push session force-replaces the sandbox's project
    /// copy with the host's version instead of rebasing.
    push_force: bool,
    /// Receives log lines from background prepare/apply threads.
    push_log_rx: Option<mpsc::Receiver<String>>,
    /// Receives the prepared ProjectPushInfo (or None = skip) from the prepare thread.
    push_info_rx: Option<mpsc::Receiver<anyhow::Result<Option<push::ProjectPushInfo>>>>,
    /// Receives the PushActionResult from the apply thread.
    push_apply_rx: Option<mpsc::Receiver<push::PushActionResult>>,
    /// Current project info, held between Review and apply.
    push_current_info: Option<push::ProjectPushInfo>,

    // Background operation (delete / save / recreate / resume)
    /// Short description shown in the working overlay, e.g. "Deleting 'foo'..."
    working_message: Option<String>,
    /// Signals completion of the background op: Ok(session) to switch to, Err(msg) on failure.
    working_done_rx: Option<mpsc::Receiver<Result<Option<String>, String>>>,
}

impl App {
    fn new() -> Self {
        // Load MRU state first so we can sort the cached list correctly.
        let ui_state = load_ui_state();
        let sandbox_mru = ui_state.recent;

        // Seed with the on-disk cache so the list is visible immediately,
        // sorted in MRU order.
        let cached_raw = load_cached_sandboxes().unwrap_or_default();
        let cached = sort_by_mru(&cached_raw, &sandbox_mru);
        let mut dashboard_state = ListState::default();
        if !cached.is_empty() {
            dashboard_state.select(Some(0));
        }

        // Kick off a fresh load in the background to replace the cached data.
        let (load_tx, load_rx) = mpsc::channel::<Vec<SandboxInfo>>();
        thread::spawn(move || {
            let _ = load_tx.send(load_sandboxes());
        });

        // Discover projects in the background as well.
        let form_name = core::default_name_from_pwd();
        let form_name_clone = form_name.clone();
        let (proj_tx, proj_rx) = mpsc::channel::<Vec<(String, bool)>>();
        thread::spawn(move || {
            let all_projects = core::discover_projects();
            let projects = all_projects.into_iter().map(|p| {
                let selected = p == form_name_clone;
                (p, selected)
            }).collect();
            let _ = proj_tx.send(projects);
        });

        App {
            screen: Screen::Dashboard,
            sandboxes: cached,
            dashboard_state,
            confirm_delete: None,
            loading_rx: Some(load_rx),
            refresh_rx: None,
            dash_query: String::new(),
            dash_cmd_buf: None,
            sandbox_mru,
            form_name,
            form_agent: 0,
            form_projects: Vec::new(),
            form_project_cursor: 0,
            form_field: CreateField::Name,
            form_prompt: String::new(),
            form_error: None,
            form_projects_rx: Some(proj_rx),
            output_lines: Vec::new(),
            output_rx: None,
            output_log_rx: None,
            output_scroll: 0,
            output_done: false,
            output_error: None,
            output_session: String::new(),
            pull_sandbox: String::new(),
            pull_projects: Vec::new(),
            pull_project_idx: 0,
            pull_phase: PullPhase::Done,
            pull_log: Vec::new(),
            pull_log_rx: None,
            pull_info_rx: None,
            pull_apply_rx: None,
            pull_current_info: None,
            pull_tmpdir: None,
            push_sandbox: String::new(),
            push_projects: Vec::new(),
            push_project_idx: 0,
            push_phase: PushPhase::Done,
            push_log: Vec::new(),
            push_force: false,
            push_log_rx: None,
            push_info_rx: None,
            push_apply_rx: None,
            push_current_info: None,
            working_message: None,
            working_done_rx: None,
        }
    }

    fn selected_sandbox(&self) -> Option<&SandboxInfo> {
        let indices = self.filtered_indices();
        self.dashboard_state
            .selected()
            .and_then(|i| indices.get(i))
            .and_then(|&si| self.sandboxes.get(si))
    }

    /// Return the indices into `self.sandboxes` that match the current query,
    /// in display order (which is already MRU-sorted via `apply_sandboxes`).
    fn filtered_indices(&self) -> Vec<usize> {
        self.sandboxes
            .iter()
            .enumerate()
            .filter(|(_, s)| fuzzy_match(&self.dash_query, &s.name))
            .map(|(i, _)| i)
            .collect()
    }

    /// Reset the list selection to the first visible entry after a query change.
    fn reset_selection(&mut self) {
        let has_results = self.sandboxes.iter().any(|s| fuzzy_match(&self.dash_query, &s.name));
        self.dashboard_state.select(if has_results { Some(0) } else { None });
    }

    /// Move the selected sandbox to the front of the MRU list and persist it.
    fn update_mru(&mut self, name: &str) {
        self.sandbox_mru.retain(|n| n != name);
        self.sandbox_mru.insert(0, name.to_string());
        save_ui_state(&UiState { recent: self.sandbox_mru.clone() });
    }

    /// Start an async refresh of the sandbox list in the background.
    fn start_refresh(&mut self) {
        if self.refresh_rx.is_some() {
            return; // already refreshing
        }
        let (tx, rx) = mpsc::channel::<Vec<SandboxInfo>>();
        thread::spawn(move || { let _ = tx.send(load_sandboxes()); });
        self.refresh_rx = Some(rx);
    }

    /// Apply a newly loaded sandbox list, preserving the current selection by name,
    /// and re-sorting in MRU order.
    fn apply_sandboxes(&mut self, new_sandboxes: Vec<SandboxInfo>) {
        let sel_name = self.selected_sandbox().map(|s| s.name.clone());
        self.sandboxes = sort_by_mru(&new_sandboxes, &self.sandbox_mru);
        // Re-apply the current filter to find where the previously-selected
        // sandbox ended up, and restore selection to it.
        if let Some(name) = sel_name {
            let indices = self.filtered_indices();
            let pos = indices.iter().position(|&i| {
                self.sandboxes.get(i).map_or(false, |s| s.name == name)
            });
            self.dashboard_state.select(
                pos.or_else(|| if indices.is_empty() { None } else { Some(0) }),
            );
        } else {
            let has = self.sandboxes.iter().any(|s| fuzzy_match(&self.dash_query, &s.name));
            self.dashboard_state.select(if has { Some(0) } else { None });
        }
    }

    /// Poll the initial load channel and refresh channel; apply results when ready.
    fn poll_loading(&mut self) {
        if let Some(rx) = &self.loading_rx {
            if let Ok(sandboxes) = rx.try_recv() {
                self.loading_rx = None;
                save_sandbox_cache(&sandboxes);
                self.apply_sandboxes(sandboxes);
            }
        }
        if let Some(rx) = &self.refresh_rx {
            if let Ok(sandboxes) = rx.try_recv() {
                self.refresh_rx = None;
                save_sandbox_cache(&sandboxes);
                self.apply_sandboxes(sandboxes);
            }
        }
        // Poll form projects background load
        if let Some(rx) = &self.form_projects_rx {
            if let Ok(projects) = rx.try_recv() {
                self.form_projects_rx = None;
                self.form_projects = projects;
            }
        }
    }

    fn refresh_sandboxes(&mut self) {
        self.start_refresh();
    }

    fn open_create_screen(&mut self) {
        self.screen = Screen::Create;
        self.form_field = CreateField::Name;
        self.form_error = None;
        // Re-discover projects in the background in case they changed.
        let form_name = self.form_name.clone();
        let (tx, rx) = mpsc::channel::<Vec<(String, bool)>>();
        thread::spawn(move || {
            let all_projects = core::discover_projects();
            let projects = all_projects.into_iter().map(|p| {
                let selected = p == form_name;
                (p, selected)
            }).collect();
            let _ = tx.send(projects);
        });
        self.form_projects_rx = Some(rx);
        self.form_project_cursor = 0;
    }

    fn start_create(&mut self) {
        // Validate
        if let Err(e) = validate_name(&self.form_name) {
            self.form_error = Some(e.to_string());
            return;
        }

        let selected_projects: Vec<String> = self
            .form_projects
            .iter()
            .filter(|(_, sel)| *sel)
            .map(|(n, _)| n.clone())
            .collect();

        if selected_projects.is_empty() {
            self.form_error = Some("Select at least one project.".into());
            return;
        }

        let agents = ["opencode", "claude"];
        let agent_type = agents[self.form_agent].to_string();
        let params = core::CreateParams {
            name: self.form_name.clone(),
            agent_type,
            projects: selected_projects,
            prompt: self.form_prompt.clone(),
            headroom: false,
        };

        let session = tmux_session(&params.name);
        self.output_session = session;
        self.output_lines = Vec::new();
        self.output_scroll = 0;
        self.output_done = false;
        self.output_error = None;
        self.screen = Screen::Output;

        let (log_tx, log_rx) = mpsc::channel::<String>();
        let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();

        thread::spawn(move || {
            let result = core::create_sandbox(&params, |msg| {
                let _ = log_tx.send(msg.to_string());
            });
            match result {
                Ok(()) => { let _ = done_tx.send(Ok(())); }
                Err(e) => { let _ = done_tx.send(Err(e.to_string())); }
            }
        });

        self.output_log_rx = Some(log_rx);
        self.output_rx = Some(done_rx);
    }

    /// Drain any pending log lines and check for completion.
    /// Returns Some(session) if creation succeeded and we should switch.
    fn poll_output(&mut self) -> Option<String> {
        // Drain log lines
        if let Some(rx) = &self.output_log_rx {
            loop {
                match rx.try_recv() {
                    Ok(line) => {
                        self.output_lines.push(line);
                        // Auto-scroll
                        self.output_scroll = self.output_lines.len().saturating_sub(1);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        }

        // Check for completion
        if !self.output_done {
            if let Some(rx) = &self.output_rx {
                match rx.try_recv() {
                    Ok(Ok(())) => {
                        self.output_done = true;
                        self.output_lines.push(String::new());
                        self.output_lines
                            .push("Done! Switching to sandbox session...".into());
                        self.output_scroll = self.output_lines.len().saturating_sub(1);
                        return Some(self.output_session.clone());
                    }
                    Ok(Err(e)) => {
                        self.output_done = true;
                        self.output_error = Some(e);
                        self.output_lines.push(String::new());
                        self.output_lines
                            .push("Creation failed. Press Esc to return to dashboard.".into());
                        self.output_scroll = self.output_lines.len().saturating_sub(1);
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {}
                }
            }
        }

        None
    }

    // ── Pull screen methods ───────────────────────────────────────────────────

    /// Enter the Pull screen for a given sandbox, starting with the first project.
    fn open_pull_screen(&mut self, sandbox_name: &str) {
        let projects = metadata::read_projects(sandbox_name);
        if projects.is_empty() {
            return;
        }
        self.pull_sandbox = sandbox_name.to_string();
        self.pull_projects = projects;
        self.pull_project_idx = 0;
        self.pull_log = Vec::new();
        self.pull_log_rx = None;
        self.pull_info_rx = None;
        self.pull_apply_rx = None;
        self.pull_current_info = None;
        self.pull_tmpdir = tempfile::tempdir().ok();
        self.screen = Screen::Pull;
        self.start_pull_prepare();
    }

    /// Spawn a background thread to prepare (download + diff) the current project.
    fn start_pull_prepare(&mut self) {
        self.pull_phase = PullPhase::Loading;
        self.pull_log.clear();

        let sandbox_name = self.pull_sandbox.clone();
        let project = match self.pull_projects.get(self.pull_project_idx) {
            Some(p) => p.clone(),
            None => {
                self.pull_phase = PullPhase::Done;
                return;
            }
        };
        let tmpdir_path = match &self.pull_tmpdir {
            Some(d) => d.path().to_path_buf(),
            None => {
                self.pull_phase = PullPhase::Done;
                return;
            }
        };

        let (log_tx, log_rx) = mpsc::channel::<String>();
        let (info_tx, info_rx) =
            mpsc::channel::<anyhow::Result<Option<pull::ProjectPullInfo>>>();

        thread::spawn(move || {
            let sandbox_type = metadata::read_type(&sandbox_name);
            let result = provider::create_provider(&sandbox_type).and_then(|prov| {
                pull::prepare_project(
                    &*prov,
                    &sandbox_name,
                    &project,
                    &tmpdir_path,
                    |msg| { let _ = log_tx.send(msg.to_string()); },
                )
            });
            let _ = info_tx.send(result);
        });

        self.pull_log_rx = Some(log_rx);
        self.pull_info_rx = Some(info_rx);
        self.pull_apply_rx = None;
    }

    /// Spawn a background thread to apply the chosen action to the current project.
    fn start_pull_apply(&mut self, action: pull::PullAction) {
        self.pull_phase = PullPhase::Applying;
        self.pull_log.clear();

        // Take ownership of the info (we'll put it back if needed for cleanup).
        let info = match self.pull_current_info.take() {
            Some(i) => i,
            None => {
                self.advance_pull_project();
                return;
            }
        };

        let (log_tx, log_rx) = mpsc::channel::<String>();
        let (apply_tx, apply_rx) = mpsc::channel::<pull::PullActionResult>();

        thread::spawn(move || {
            let result = pull::apply_action(&info, action, |msg| {
                let _ = log_tx.send(msg.to_string());
            });
            pull::cleanup_project(&info);
            let _ = apply_tx.send(result);
        });

        self.pull_log_rx = Some(log_rx);
        self.pull_apply_rx = Some(apply_rx);
        self.pull_info_rx = None;
    }

    /// Move to the next project, or Done if all processed.
    fn advance_pull_project(&mut self) {
        self.pull_project_idx += 1;
        if self.pull_project_idx >= self.pull_projects.len() {
            self.pull_phase = PullPhase::Done;
        } else {
            self.start_pull_prepare();
        }
    }

    /// Drain channel messages and react to thread completion.
    /// Call every event-loop tick when on the Pull screen.
    fn poll_pull(&mut self) {
        // Drain log lines (used in Loading and Applying phases)
        if let Some(rx) = &self.pull_log_rx {
            loop {
                match rx.try_recv() {
                    Ok(line) => self.pull_log.push(line),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        }

        // Check prepare completion (Loading phase)
        if self.pull_phase == PullPhase::Loading {
            if let Some(rx) = &self.pull_info_rx {
                match rx.try_recv() {
                    Ok(Ok(Some(info))) => {
                        self.pull_current_info = Some(info);
                        self.pull_phase = PullPhase::Review;
                    }
                    Ok(Ok(None)) => {
                        // No changes for this project — skip automatically
                        self.advance_pull_project();
                    }
                    Ok(Err(e)) => {
                        self.pull_log.push(format!("Error: {}", e));
                        self.advance_pull_project();
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.advance_pull_project();
                    }
                }
            }
        }

        // Check apply completion (Applying phase)
        if self.pull_phase == PullPhase::Applying {
            if let Some(rx) = &self.pull_apply_rx {
                match rx.try_recv() {
                    Ok(pull::PullActionResult::Ok) => {
                        self.advance_pull_project();
                    }
                    Ok(pull::PullActionResult::Conflict(msg)) => {
                        self.pull_phase = PullPhase::Conflict(msg);
                    }
                    Ok(pull::PullActionResult::Error(e)) => {
                        self.pull_log.push(format!("Error: {}", e));
                        self.advance_pull_project();
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.advance_pull_project();
                    }
                }
            }
        }
    }

    // ── Background operations (delete / save / recreate / resume) ────────────

    /// Spawn a background thread for an operation that must not block the TUI
    /// and must not write to stdout/stderr (which would corrupt the terminal).
    ///
    /// `message` is shown in the working overlay while the thread runs.
    /// `f` does the actual work; it returns `Ok(Some(session))` to switch to a
    /// tmux session on completion, `Ok(None)` to just refresh, or `Err(msg)`.
    fn spawn_working_op(
        &mut self,
        message: impl Into<String>,
        f: impl FnOnce() -> Result<Option<String>, String> + Send + 'static,
    ) {
        self.working_message = Some(message.into());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || { let _ = tx.send(f()); });
        self.working_done_rx = Some(rx);
    }

    /// Poll the working op channel; returns Some(session) if we should switch sessions.
    fn poll_working_op(&mut self) -> Option<String> {
        if let Some(rx) = &self.working_done_rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.working_message = None;
                    self.working_done_rx = None;
                    self.refresh_sandboxes();
                    if let Ok(Some(session)) = result {
                        return Some(session);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.working_message = None;
                    self.working_done_rx = None;
                    self.refresh_sandboxes();
                }
            }
        }
        None
    }

    // ── Push screen methods ───────────────────────────────────────────────────

    fn open_push_screen(&mut self, sandbox_name: &str, force: bool) {
        let projects = metadata::read_projects(sandbox_name);
        if projects.is_empty() {
            return;
        }
        self.push_sandbox = sandbox_name.to_string();
        self.push_projects = projects;
        self.push_project_idx = 0;
        self.push_log = Vec::new();
        self.push_force = force;
        self.push_log_rx = None;
        self.push_info_rx = None;
        self.push_apply_rx = None;
        self.push_current_info = None;
        self.screen = Screen::Push;
        self.start_push_prepare();
    }

    fn start_push_prepare(&mut self) {
        self.push_phase = PushPhase::Loading;
        self.push_log.clear();

        let sandbox_name = self.push_sandbox.clone();
        let force = self.push_force;
        let project = match self.push_projects.get(self.push_project_idx) {
            Some(p) => p.clone(),
            None => {
                self.push_phase = PushPhase::Done;
                return;
            }
        };

        let (log_tx, log_rx) = mpsc::channel::<String>();
        let (info_tx, info_rx) =
            mpsc::channel::<anyhow::Result<Option<push::ProjectPushInfo>>>();

        thread::spawn(move || {
            let sandbox_type = metadata::read_type(&sandbox_name);
            let result = provider::create_provider(&sandbox_type).and_then(|prov| {
                push::prepare_push(
                    &*prov,
                    &sandbox_name,
                    &project,
                    force,
                    |msg| { let _ = log_tx.send(msg.to_string()); },
                )
            });
            let _ = info_tx.send(result);
        });

        self.push_log_rx = Some(log_rx);
        self.push_info_rx = Some(info_rx);
        self.push_apply_rx = None;
    }

    fn start_push_apply(&mut self) {
        self.push_phase = PushPhase::Applying;
        self.push_log.clear();

        let info = match self.push_current_info.take() {
            Some(i) => i,
            None => {
                self.advance_push_project();
                return;
            }
        };
        let sandbox_name = self.push_sandbox.clone();
        let force = self.push_force;

        let (log_tx, log_rx) = mpsc::channel::<String>();
        let (apply_tx, apply_rx) = mpsc::channel::<push::PushActionResult>();

        thread::spawn(move || {
            let sandbox_type = metadata::read_type(&sandbox_name);
            let result = match provider::create_provider(&sandbox_type) {
                Ok(prov) if force => push::apply_force_push(
                    &*prov,
                    &sandbox_name,
                    &info,
                    |msg| { let _ = log_tx.send(msg.to_string()); },
                ),
                Ok(prov) => push::apply_push(
                    &*prov,
                    &sandbox_name,
                    &info,
                    |msg| { let _ = log_tx.send(msg.to_string()); },
                ),
                Err(e) => push::PushActionResult::Error(e.to_string()),
            };
            let _ = apply_tx.send(result);
        });

        self.push_log_rx = Some(log_rx);
        self.push_apply_rx = Some(apply_rx);
        self.push_info_rx = None;
    }

    fn advance_push_project(&mut self) {
        self.push_project_idx += 1;
        if self.push_project_idx >= self.push_projects.len() {
            self.push_phase = PushPhase::Done;
        } else {
            self.start_push_prepare();
        }
    }

    fn poll_push(&mut self) {
        // Drain log lines
        if let Some(rx) = &self.push_log_rx {
            loop {
                match rx.try_recv() {
                    Ok(line) => self.push_log.push(line),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            }
        }

        // Check prepare completion (Loading phase)
        if self.push_phase == PushPhase::Loading {
            if let Some(rx) = &self.push_info_rx {
                match rx.try_recv() {
                    Ok(Ok(Some(info))) => {
                        self.push_current_info = Some(info);
                        self.push_phase = PushPhase::Review;
                    }
                    Ok(Ok(None)) => {
                        self.advance_push_project();
                    }
                    Ok(Err(e)) => {
                        self.push_log.push(format!("Error: {}", e));
                        self.advance_push_project();
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.advance_push_project();
                    }
                }
            }
        }

        // Check apply completion (Applying phase)
        if self.push_phase == PushPhase::Applying {
            if let Some(rx) = &self.push_apply_rx {
                match rx.try_recv() {
                    Ok(push::PushActionResult::Ok) => {
                        self.advance_push_project();
                    }
                    Ok(push::PushActionResult::Conflict(msg)) => {
                        self.push_phase = PushPhase::Conflict(msg);
                    }
                    Ok(push::PushActionResult::Error(e)) => {
                        self.push_log.push(format!("Error: {}", e));
                        self.advance_push_project();
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.advance_push_project();
                    }
                }
            }
        }
    }
}

// ── Helpers (rendering) ───────────────────────────────────────────────────────

/// Truncate a string to `max` visible chars, appending "..." if truncated.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        let cut = s.char_indices().nth(max - 3).map(|(i, _)| i).unwrap_or(s.len());
        format!("{}...", &s[..cut])
    } else {
        s.to_string()
    }
}

// ── Rendering ─────────────────────────────────────────────────────────────────

fn render(f: &mut Frame, app: &mut App) {
    match app.screen {
        Screen::Dashboard => render_dashboard(f, app),
        Screen::Create => render_create(f, app),
        Screen::Output => render_output(f, app),
        Screen::Pull => render_pull(f, app),
        Screen::Push => render_push(f, app),
    }
}

fn render_dashboard(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title bar
            Constraint::Min(0),    // list + filter
            Constraint::Length(1), // help bar
        ])
        .split(area);

    // Title bar — show a refreshing indicator while the background load is in flight
    let refreshing = app.loading_rx.is_some() || app.refresh_rx.is_some();
    let title = Paragraph::new(Line::from(vec![
        Span::styled(" Sandboxes", Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(
            if refreshing { "  refreshing..." } else { "" },
            Style::default().fg(Color::DarkGray),
        ),
    ]))
    .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(title, chunks[0]);

    // Split the middle area into: header row, filter bar, list
    let inner_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // column header
            Constraint::Length(1), // filter / command bar
            Constraint::Min(0),    // sandbox list
        ])
        .split(chunks[1]);

    let header_area  = inner_chunks[0];
    let filter_area  = inner_chunks[1];
    let list_area    = inner_chunks[2];

    // Column header
    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            format!(" {:<32}", "NAME"),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:<12}", "PROVIDER"),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:<12}", "AGENT"),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{:<8}", "TMUX"),
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " PROJECTS",
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        ),
    ]))
    .style(Style::default().bg(Color::Black));
    f.render_widget(header, header_area);

    // Filter / command bar
    let filter_widget = if let Some(ref cmd) = app.dash_cmd_buf {
        // Command mode: show ": <cmd>_"
        Paragraph::new(Line::from(vec![
            Span::styled(" : ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled(format!("{}_", cmd), Style::default().fg(Color::White)),
        ]))
    } else {
        // Search mode: show "> <query>_" or placeholder
        let (prefix, text) = if app.dash_query.is_empty() {
            (
                Span::styled(" > ", Style::default().fg(Color::DarkGray)),
                Span::styled("type to filter...", Style::default().fg(Color::DarkGray)),
            )
        } else {
            (
                Span::styled(" > ", Style::default().fg(Color::Green)),
                Span::styled(format!("{}_", app.dash_query), Style::default().fg(Color::White)),
            )
        };
        Paragraph::new(Line::from(vec![prefix, text]))
    };
    f.render_widget(filter_widget, filter_area);

    // Build the filtered sandbox list
    let indices = app.filtered_indices();

    if app.sandboxes.is_empty() {
        let empty = Paragraph::new("\n  No sandboxes found.\n\n  Press :n to create one.")
            .block(Block::default().borders(Borders::ALL));
        f.render_widget(empty, list_area);
    } else if indices.is_empty() {
        let no_match = Paragraph::new(format!("\n  No results for '{}'.", app.dash_query))
            .block(Block::default().borders(Borders::ALL))
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(no_match, list_area);
    } else {
        let items: Vec<ListItem> = indices
            .iter()
            .map(|&i| {
                let s = &app.sandboxes[i];
                let prov_style = match s.provider_status.as_str() {
                    "running" => Style::default().fg(Color::Green),
                    "exists"  => Style::default().fg(Color::Yellow),
                    _         => Style::default().fg(Color::DarkGray),
                };
                let tmux_style = if s.tmux_active {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                let projects_str = s.projects.join(" ");
                Line::from(vec![
                    Span::styled(
                        format!(" {:<32}", truncate(&s.name, 31)),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{:<12}", s.provider_status), prov_style),
                    Span::styled(format!("{:<12}", s.agent), Style::default().fg(Color::Cyan)),
                    Span::styled(
                        format!("{:<8}", if s.tmux_active { "active" } else { "none" }),
                        tmux_style,
                    ),
                    Span::styled(
                        format!(" {}", projects_str),
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
            })
            .map(ListItem::new)
            .collect();

        let list = List::new(items)
            .highlight_style(Style::default().bg(Color::Blue).add_modifier(Modifier::BOLD))
            .highlight_symbol("▶");
        f.render_stateful_widget(list, list_area, &mut app.dashboard_state);
    }

    // Help bar — changes based on whether we're in search or command mode
    let help = if app.dash_cmd_buf.is_some() {
        Paragraph::new(Line::from(vec![
            Span::styled(" : ", Style::default().fg(Color::Cyan)),
            Span::styled("n=new", Style::default().fg(Color::Green)),
            Span::styled("  d=delete", Style::default().fg(Color::Red)),
            Span::styled("  s=save", Style::default().fg(Color::DarkGray)),
            Span::styled("  r=recreate", Style::default().fg(Color::Yellow)),
            Span::styled("  p=pull", Style::default().fg(Color::Cyan)),
            Span::styled("  P=push", Style::default().fg(Color::Green)),
            Span::styled("  fp=force-push", Style::default().fg(Color::Red)),
            Span::styled("  R=refresh", Style::default().fg(Color::DarkGray)),
            Span::styled("  q=quit", Style::default().fg(Color::DarkGray)),
            Span::styled("  esc=cancel", Style::default().fg(Color::DarkGray)),
        ]))
    } else {
        Paragraph::new(Line::from(vec![
            Span::styled(" ↑↓/ctrl+n/p navigate", Style::default().fg(Color::DarkGray)),
            Span::styled("  enter switch", Style::default().fg(Color::DarkGray)),
            Span::styled("  : command", Style::default().fg(Color::Cyan)),
            Span::styled("  esc clear/quit", Style::default().fg(Color::DarkGray)),
            Span::styled("  ctrl+c quit", Style::default().fg(Color::DarkGray)),
        ]))
    }
    .style(Style::default().bg(Color::DarkGray));
    f.render_widget(help, chunks[2]);

    // Confirm-delete overlay
    if let Some(ref name) = app.confirm_delete.clone() {
        let popup = centered_rect(50, 6, area);
        f.render_widget(Clear, popup);
        let text = format!(
            "\n  Delete sandbox '{}'?\n\n  y = yes    n / Esc = cancel",
            name
        );
        let block = Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Red))
                    .title(" Confirm Delete "),
            )
            .style(Style::default().fg(Color::White));
        f.render_widget(block, popup);
    }

    // Working overlay (delete / save / recreate / resume in progress)
    if let Some(ref msg) = app.working_message {
        let popup = centered_rect(55, 5, area);
        f.render_widget(Clear, popup);
        let text = format!("\n  {}\n  Please wait...", msg);
        let block = Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Yellow)),
            )
            .style(Style::default().fg(Color::White));
        f.render_widget(block, popup);
    }
}

fn render_create(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title
            Constraint::Min(0),    // form
            Constraint::Length(1), // help
        ])
        .split(area);

    // Title
    let title = Paragraph::new(Line::from(vec![
        Span::styled(" New Sandbox", Style::default().add_modifier(Modifier::BOLD)),
    ]))
    .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(title, chunks[0]);

    // Form layout: label column + value column
    let form_area = chunks[1];
    let form_chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3), // Name
            Constraint::Length(3), // Agent
            Constraint::Min(4),    // Projects
            Constraint::Length(3), // Prompt
        ])
        .split(form_area);

    // ── Name field ──
    let name_active = app.form_field == CreateField::Name;
    let name_border_style = if name_active {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let name_text = format!("{}_", app.form_name);
    let name_widget = Paragraph::new(name_text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(name_border_style)
                .title(" Name "),
        );
    f.render_widget(name_widget, form_chunks[0]);

    // ── Agent field ──
    let agent_active = app.form_field == CreateField::Agent;
    let agent_border_style = if agent_active {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let agents = ["opencode", "claude"];
    let agent_line = Line::from(
        agents
            .iter()
            .enumerate()
            .flat_map(|(i, name)| {
                let selected = i == app.form_agent;
                let s = if selected {
                    Span::styled(
                        format!(" [{}] ", name),
                        Style::default()
                            .fg(Color::Green)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::styled(
                        format!("  {}  ", name),
                        Style::default().fg(Color::DarkGray),
                    )
                };
                vec![s]
            })
            .collect::<Vec<_>>(),
    );
    let agent_widget = Paragraph::new(agent_line)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(agent_border_style)
                .title(" Agent (← →) "),
        );
    f.render_widget(agent_widget, form_chunks[1]);

    // ── Projects field ──
    let proj_active = app.form_field == CreateField::Projects;
    let proj_border_style = if proj_active {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let proj_items: Vec<ListItem> = app
        .form_projects
        .iter()
        .enumerate()
        .map(|(i, (name, sel))| {
            let checkbox = if *sel { "[x]" } else { "[ ]" };
            let cursor = if proj_active && i == app.form_project_cursor {
                "▶"
            } else {
                " "
            };
            let style = if *sel {
                Style::default().fg(Color::Green)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(vec![
                Span::raw(format!("{} {} ", cursor, checkbox)),
                Span::styled(name.clone(), style),
            ]))
        })
        .collect();
    let mut proj_state = ListState::default();
    if proj_active {
        proj_state.select(Some(app.form_project_cursor));
    }
    let proj_widget = List::new(proj_items)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(proj_border_style)
                .title(" Projects (Space toggle, ↑↓ move) "),
        )
        .highlight_style(Style::default().add_modifier(Modifier::BOLD));
    f.render_stateful_widget(proj_widget, form_chunks[2], &mut proj_state);

    // ── Prompt field ──
    let prompt_active = app.form_field == CreateField::Prompt;
    let prompt_border_style = if prompt_active {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let prompt_text = format!("{}_", app.form_prompt);
    let prompt_widget = Paragraph::new(prompt_text)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(prompt_border_style)
                .title(" Initial Prompt (optional) "),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(prompt_widget, form_chunks[3]);

    // Error overlay (if any)
    if let Some(ref err) = app.form_error.clone() {
        let popup = centered_rect(60, 5, area);
        f.render_widget(Clear, popup);
        let widget = Paragraph::new(format!("\n  {}", err))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(Color::Red))
                    .title(" Error "),
            )
            .style(Style::default().fg(Color::Red));
        f.render_widget(widget, popup);
    }

    // Help bar
    let help = Paragraph::new(Line::from(vec![
        Span::styled(" Tab next field", Style::default().fg(Color::DarkGray)),
        Span::styled("  Shift-Tab prev", Style::default().fg(Color::DarkGray)),
        Span::styled("  Enter create", Style::default().fg(Color::Green)),
        Span::styled("  Esc back", Style::default().fg(Color::DarkGray)),
    ]))
    .style(Style::default().bg(Color::DarkGray));
    f.render_widget(help, chunks[2]);
}

fn render_output(f: &mut Frame, app: &App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);

    let title_text = format!(" Creating: {}", app.output_session.trim_start_matches("sandbox/"));
    let title = Paragraph::new(Line::from(vec![
        Span::styled(title_text, Style::default().add_modifier(Modifier::BOLD)),
    ]))
    .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(title, chunks[0]);

    // Output log
    let visible_height = chunks[1].height.saturating_sub(2) as usize;
    let total = app.output_lines.len();
    let start = if total > visible_height {
        total - visible_height
    } else {
        0
    };
    let visible_lines: Vec<Line> = app.output_lines[start..]
        .iter()
        .map(|l| {
            let style = if l.contains("failed") || l.contains("Error") || l.contains("error") {
                Style::default().fg(Color::Red)
            } else if l.contains("Done!") || l.contains("created") || l.contains("Switching") {
                Style::default().fg(Color::Green)
            } else {
                Style::default()
            };
            Line::from(Span::styled(format!(" {}", l), style))
        })
        .collect();

    let border_style = if app.output_error.is_some() {
        Style::default().fg(Color::Red)
    } else if app.output_done {
        Style::default().fg(Color::Green)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let log_widget = Paragraph::new(visible_lines)
        .block(Block::default().borders(Borders::ALL).border_style(border_style))
        .wrap(Wrap { trim: false });
    f.render_widget(log_widget, chunks[1]);

    // Help bar
    let help = if app.output_done && app.output_error.is_none() {
        Paragraph::new(Line::from(vec![
            Span::styled(" Switching to sandbox session...", Style::default().fg(Color::Green)),
        ]))
        .style(Style::default().bg(Color::DarkGray))
    } else if app.output_error.is_some() {
        Paragraph::new(Line::from(vec![
            Span::styled(" Esc back to dashboard", Style::default().fg(Color::Red)),
        ]))
        .style(Style::default().bg(Color::DarkGray))
    } else {
        Paragraph::new(Line::from(vec![
            Span::styled(" Creating sandbox... please wait", Style::default().fg(Color::Yellow)),
        ]))
        .style(Style::default().bg(Color::DarkGray))
    };
    f.render_widget(help, chunks[2]);
}

// ── Event handling ─────────────────────────────────────────────────────────────

fn render_pull(f: &mut Frame, app: &App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title bar
            Constraint::Min(0),    // body
            Constraint::Length(1), // help bar
        ])
        .split(area);

    let total = app.pull_projects.len();
    let idx = app.pull_project_idx.min(total.saturating_sub(1));
    let current_project = app.pull_projects.get(idx).map(|s| s.as_str()).unwrap_or("");

    // Title bar
    let phase_label = match &app.pull_phase {
        PullPhase::Loading => "Loading...",
        PullPhase::Review => "Review",
        PullPhase::Applying => "Applying...",
        PullPhase::Conflict(_) => "CONFLICT",
        PullPhase::Done => "Done",
    };
    let title_text = if app.pull_phase == PullPhase::Done {
        format!(" Pull: {}", app.pull_sandbox)
    } else {
        format!(
            " Pull: {}  [{}/{}] {}",
            app.pull_sandbox,
            idx + 1,
            total,
            current_project,
        )
    };
    let phase_style = match &app.pull_phase {
        PullPhase::Conflict(_) => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        PullPhase::Done => Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        PullPhase::Review => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        _ => Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
    };
    let title = Paragraph::new(Line::from(vec![
        Span::styled(title_text, Style::default().add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(phase_label, phase_style),
    ]))
    .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(title, chunks[0]);

    // Body — content depends on phase
    match &app.pull_phase {
        PullPhase::Loading | PullPhase::Applying => {
            // Scrolling log view (same as Output screen)
            let visible_height = chunks[1].height.saturating_sub(2) as usize;
            let total_lines = app.pull_log.len();
            let start = total_lines.saturating_sub(visible_height);
            let lines: Vec<Line> = app.pull_log[start..]
                .iter()
                .map(|l| Line::from(Span::styled(
                    format!(" {}", l),
                    if l.contains("Error") || l.contains("error") || l.contains("failed") {
                        Style::default().fg(Color::Red)
                    } else {
                        Style::default()
                    },
                )))
                .collect();
            let widget = Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).border_style(
                    Style::default().fg(Color::DarkGray),
                ))
                .wrap(Wrap { trim: false });
            f.render_widget(widget, chunks[1]);
        }

        PullPhase::Review => {
            if let Some(info) = &app.pull_current_info {
                // Split body into commits + diff sections
                let body_chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([
                        Constraint::Percentage(50), // commits
                        Constraint::Percentage(50), // diff stat
                    ])
                    .split(chunks[1]);

                // Commits panel
                let commit_items: Vec<Line> = info
                    .commits
                    .iter()
                    .map(|c| {
                        // Split SHA from message for colour contrast
                        let (sha, msg) = c.split_once(' ').unwrap_or(("", c.as_str()));
                        Line::from(vec![
                            Span::raw(" "),
                            Span::styled(sha, Style::default().fg(Color::Yellow)),
                            Span::raw(" "),
                            Span::styled(msg, Style::default()),
                        ])
                    })
                    .collect();
                let commits_widget = Paragraph::new(commit_items)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(Color::DarkGray))
                            .title(" New commits "),
                    )
                    .wrap(Wrap { trim: false });
                f.render_widget(commits_widget, body_chunks[0]);

                // Diff stat panel
                let diff_items: Vec<Line> = info
                    .diff_stat
                    .iter()
                    .map(|l| {
                        let style = if l.contains("insertion") || l.contains('+') {
                            Style::default().fg(Color::Green)
                        } else if l.contains("deletion") || l.contains('-') {
                            Style::default().fg(Color::Red)
                        } else {
                            Style::default().fg(Color::DarkGray)
                        };
                        Line::from(Span::styled(format!(" {}", l), style))
                    })
                    .collect();
                let diff_widget = Paragraph::new(diff_items)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(Color::DarkGray))
                            .title(" Diff summary "),
                    )
                    .wrap(Wrap { trim: false });
                f.render_widget(diff_widget, body_chunks[1]);
            }
        }

        PullPhase::Conflict(msg) => {
            let text = format!(
                "\n {}\n\n Resolve the conflict in another terminal, then press Esc\n to continue to the next project.",
                msg.replace('\n', "\n ")
            );
            let widget = Paragraph::new(text)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(Color::Red))
                        .title(" Conflict "),
                )
                .style(Style::default().fg(Color::Red))
                .wrap(Wrap { trim: false });
            f.render_widget(widget, chunks[1]);
        }

        PullPhase::Done => {
            let widget = Paragraph::new("\n All projects processed.")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(Color::Green)),
                )
                .style(Style::default().fg(Color::Green));
            f.render_widget(widget, chunks[1]);
        }
    }

    // Help bar
    let help = match &app.pull_phase {
        PullPhase::Loading => Paragraph::new(Line::from(vec![
            Span::styled(" Please wait...  Esc cancel", Style::default().fg(Color::DarkGray)),
        ])),
        PullPhase::Review => Paragraph::new(Line::from(vec![
            Span::styled(" c cherry-pick", Style::default().fg(Color::Green)),
            Span::styled("  r rebase", Style::default().fg(Color::Green)),
            Span::styled("  a apply patches", Style::default().fg(Color::Green)),
            Span::styled("  s/Esc skip", Style::default().fg(Color::DarkGray)),
        ])),
        PullPhase::Applying => Paragraph::new(Line::from(vec![
            Span::styled(" Applying... please wait", Style::default().fg(Color::Yellow)),
        ])),
        PullPhase::Conflict(_) => Paragraph::new(Line::from(vec![
            Span::styled(" Esc continue to next project", Style::default().fg(Color::Red)),
        ])),
        PullPhase::Done => Paragraph::new(Line::from(vec![
            Span::styled(" Esc back to dashboard", Style::default().fg(Color::DarkGray)),
        ])),
    }
    .style(Style::default().bg(Color::DarkGray));
    f.render_widget(help, chunks[2]);
}

fn handle_pull_key(app: &mut App, key: KeyCode) {
    match &app.pull_phase {
        PullPhase::Loading | PullPhase::Applying => {
            if key == KeyCode::Esc {
                // Cancel: go back to dashboard (background thread finishes on its own)
                app.screen = Screen::Dashboard;
                app.refresh_sandboxes();
            }
        }
        PullPhase::Review => match key {
            KeyCode::Char('c') => app.start_pull_apply(pull::PullAction::CherryPick),
            KeyCode::Char('r') => app.start_pull_apply(pull::PullAction::Rebase),
            KeyCode::Char('a') => app.start_pull_apply(pull::PullAction::ApplyPatches),
            KeyCode::Char('s') | KeyCode::Esc => {
                app.start_pull_apply(pull::PullAction::Skip);
            }
            _ => {}
        },
        PullPhase::Conflict(_) => {
            if key == KeyCode::Esc {
                app.advance_pull_project();
            }
        }
        PullPhase::Done => {
            if key == KeyCode::Esc {
                app.screen = Screen::Dashboard;
                app.refresh_sandboxes();
            }
        }
    }
}

fn render_push(f: &mut Frame, app: &App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);

    let total = app.push_projects.len();
    let idx = app.push_project_idx.min(total.saturating_sub(1));
    let current_project = app.push_projects.get(idx).map(|s| s.as_str()).unwrap_or("");

    // Title bar
    let phase_label = match &app.push_phase {
        PushPhase::Loading => "Loading...",
        PushPhase::Review => "Review",
        PushPhase::Applying => "Applying...",
        PushPhase::Conflict(_) => "CONFLICT",
        PushPhase::Done => "Done",
    };
    let push_label = if app.push_force { "Push [FORCE]" } else { "Push" };
    let title_text = if app.push_phase == PushPhase::Done {
        format!(" {}: {}", push_label, app.push_sandbox)
    } else {
        format!(
            " {}: {}  [{}/{}] {}",
            push_label,
            app.push_sandbox,
            idx + 1,
            total,
            current_project,
        )
    };
    let phase_style = match &app.push_phase {
        PushPhase::Conflict(_) => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        PushPhase::Done => Style::default().fg(Color::Green).add_modifier(Modifier::BOLD),
        PushPhase::Review => Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        _ => Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD),
    };
    let title = Paragraph::new(Line::from(vec![
        Span::styled(title_text, Style::default().add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(phase_label, phase_style),
    ]))
    .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(title, chunks[0]);

    // Body
    match &app.push_phase {
        PushPhase::Loading | PushPhase::Applying => {
            let visible_height = chunks[1].height.saturating_sub(2) as usize;
            let total_lines = app.push_log.len();
            let start = total_lines.saturating_sub(visible_height);
            let lines: Vec<Line> = app.push_log[start..]
                .iter()
                .map(|l| Line::from(Span::styled(
                    format!(" {}", l),
                    if l.contains("Error") || l.contains("error") {
                        Style::default().fg(Color::Red)
                    } else {
                        Style::default()
                    },
                )))
                .collect();
            let widget = Paragraph::new(lines)
                .block(Block::default().borders(Borders::ALL).border_style(
                    Style::default().fg(Color::DarkGray),
                ))
                .wrap(Wrap { trim: false });
            f.render_widget(widget, chunks[1]);
        }

        PushPhase::Review => {
            if let Some(info) = &app.push_current_info {
                let show_dirty_panel = app.push_force && !info.dirty_lines.is_empty();
                let body_chunks = if show_dirty_panel {
                    Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Percentage(34),
                            Constraint::Percentage(33),
                            Constraint::Percentage(33),
                        ])
                        .split(chunks[1])
                } else {
                    Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Percentage(50),
                            Constraint::Percentage(50),
                        ])
                        .split(chunks[1])
                };

                // Commits panel — host commits coming into sandbox
                let commits_title = if app.push_force {
                    " Host commits (sandbox will be force-reset to host) "
                } else {
                    " Commits to push into sandbox "
                };
                let commit_items: Vec<Line> = info
                    .commits
                    .iter()
                    .map(|c| {
                        let (sha, msg) = c.split_once(' ').unwrap_or(("", c.as_str()));
                        Line::from(vec![
                            Span::raw(" "),
                            Span::styled(sha, Style::default().fg(Color::Yellow)),
                            Span::raw(" "),
                            Span::styled(msg, Style::default()),
                        ])
                    })
                    .collect();
                let commits_widget = Paragraph::new(commit_items)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(Color::DarkGray))
                            .title(commits_title),
                    )
                    .wrap(Wrap { trim: false });
                f.render_widget(commits_widget, body_chunks[0]);

                // Diff stat panel
                let diff_items: Vec<Line> = info
                    .diff_stat
                    .iter()
                    .map(|l| {
                        let style = if l.contains("insertion") || l.contains('+') {
                            Style::default().fg(Color::Green)
                        } else if l.contains("deletion") || l.contains('-') {
                            Style::default().fg(Color::Red)
                        } else {
                            Style::default().fg(Color::DarkGray)
                        };
                        Line::from(Span::styled(format!(" {}", l), style))
                    })
                    .collect();
                let diff_widget = Paragraph::new(diff_items)
                    .block(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_style(Style::default().fg(Color::DarkGray))
                            .title(" Diff summary "),
                    )
                    .wrap(Wrap { trim: false });
                f.render_widget(diff_widget, body_chunks[1]);

                // Dirty-changes warning panel (force mode only)
                if show_dirty_panel {
                    let dirty_items: Vec<Line> = info
                        .dirty_lines
                        .iter()
                        .map(|l| {
                            Line::from(Span::styled(
                                format!(" {}", l),
                                Style::default().fg(Color::Red),
                            ))
                        })
                        .collect();
                    let dirty_widget = Paragraph::new(dirty_items)
                        .block(
                            Block::default()
                                .borders(Borders::ALL)
                                .border_style(Style::default().fg(Color::Red))
                                .title(" \u{26a0} Uncommitted sandbox changes — will be DISCARDED "),
                        )
                        .wrap(Wrap { trim: false });
                    f.render_widget(dirty_widget, body_chunks[2]);
                }
            }
        }

        PushPhase::Conflict(msg) => {
            let text = format!(
                "\n {}\n\n Resolve the conflict in the sandbox terminal, then press Esc\n to continue to the next project.",
                msg.replace('\n', "\n ")
            );
            let widget = Paragraph::new(text)
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(Color::Red))
                        .title(" Conflict "),
                )
                .style(Style::default().fg(Color::Red))
                .wrap(Wrap { trim: false });
            f.render_widget(widget, chunks[1]);
        }

        PushPhase::Done => {
            let widget = Paragraph::new("\n All projects processed.")
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(Color::Green)),
                )
                .style(Style::default().fg(Color::Green));
            f.render_widget(widget, chunks[1]);
        }
    }

    // Help bar
    let help = match &app.push_phase {
        PushPhase::Loading => Paragraph::new(Line::from(vec![
            Span::styled(" Please wait...  Esc cancel", Style::default().fg(Color::DarkGray)),
        ])),
        PushPhase::Review => Paragraph::new(if app.push_force {
            Line::from(vec![
                Span::styled(" f FORCE replace (discards sandbox changes)", Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)),
                Span::styled("  s/Esc skip", Style::default().fg(Color::DarkGray)),
            ])
        } else {
            Line::from(vec![
                Span::styled(" u push & rebase", Style::default().fg(Color::Green)),
                Span::styled("  s/Esc skip", Style::default().fg(Color::DarkGray)),
            ])
        }),
        PushPhase::Applying => Paragraph::new(Line::from(vec![
            Span::styled(" Applying... please wait", Style::default().fg(Color::Yellow)),
        ])),
        PushPhase::Conflict(_) => Paragraph::new(Line::from(vec![
            Span::styled(" Esc continue to next project", Style::default().fg(Color::Red)),
        ])),
        PushPhase::Done => Paragraph::new(Line::from(vec![
            Span::styled(" Esc back to dashboard", Style::default().fg(Color::DarkGray)),
        ])),
    }
    .style(Style::default().bg(Color::DarkGray));
    f.render_widget(help, chunks[2]);
}

fn handle_push_key(app: &mut App, key: KeyCode) {
    match &app.push_phase {
        PushPhase::Loading | PushPhase::Applying => {
            if key == KeyCode::Esc {
                app.screen = Screen::Dashboard;
                app.refresh_sandboxes();
            }
        }
        PushPhase::Review => match key {
            KeyCode::Char('u') if !app.push_force => app.start_push_apply(),
            KeyCode::Char('f') if app.push_force => app.start_push_apply(),
            KeyCode::Char('s') | KeyCode::Esc => {
                // Skip this project
                app.push_current_info = None;
                app.advance_push_project();
            }
            _ => {}
        },
        PushPhase::Conflict(_) => {
            if key == KeyCode::Esc {
                app.advance_push_project();
            }
        }
        PushPhase::Done => {
            if key == KeyCode::Esc {
                app.screen = Screen::Dashboard;
                app.refresh_sandboxes();
            }
        }
    }
}

fn handle_dashboard_key(app: &mut App, key: KeyCode, mods: KeyModifiers) -> Option<String> {
    // ── Delete confirmation overlay ──────────────────────────────────────────
    if let Some(name) = app.confirm_delete.clone() {
        match key {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.confirm_delete = None;
                let name = name.clone();
                app.spawn_working_op(
                    format!("Deleting sandbox '{}'...", name),
                    move || {
                        core::delete_sandbox(&name, false, |_| {})
                            .map(|()| None)
                            .map_err(|e| e.to_string())
                    },
                );
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                app.confirm_delete = None;
            }
            _ => {}
        }
        return None;
    }

    // ── Navigation helpers (shared by both modes) ─────────────────────────────
    let nav_up = key == KeyCode::Up
        || (key == KeyCode::Char('p') && mods.contains(KeyModifiers::CONTROL));
    let nav_down = key == KeyCode::Down
        || (key == KeyCode::Char('n') && mods.contains(KeyModifiers::CONTROL));

    if nav_up {
        let indices = app.filtered_indices();
        let n = indices.len();
        if n > 0 {
            let i = app.dashboard_state.selected().unwrap_or(0);
            app.dashboard_state.select(Some(if i == 0 { n - 1 } else { i - 1 }));
        }
        return None;
    }
    if nav_down {
        let indices = app.filtered_indices();
        let n = indices.len();
        if n > 0 {
            let i = app.dashboard_state.selected().unwrap_or(0);
            app.dashboard_state.select(Some((i + 1) % n));
        }
        return None;
    }

    // ── Command mode ──────────────────────────────────────────────────────────
    if let Some(ref mut buf) = app.dash_cmd_buf.clone() {
        match key {
            KeyCode::Esc => {
                app.dash_cmd_buf = None;
            }
            KeyCode::Backspace => {
                if buf.is_empty() {
                    app.dash_cmd_buf = None;
                } else {
                    buf.pop();
                    app.dash_cmd_buf = Some(buf.clone());
                }
            }
            KeyCode::Char(c) => {
                buf.push(c);
                app.dash_cmd_buf = Some(buf.clone());
            }
            KeyCode::Enter => {
                let cmd = buf.trim().to_string();
                app.dash_cmd_buf = None;
                return dispatch_command(app, &cmd);
            }
            _ => {}
        }
        return None;
    }

    // ── Search mode ───────────────────────────────────────────────────────────
    match key {
        KeyCode::Char(':') => {
            app.dash_cmd_buf = Some(String::new());
        }
        KeyCode::Char(c) => {
            app.dash_query.push(c);
            app.reset_selection();
        }
        KeyCode::Backspace => {
            app.dash_query.pop();
            app.reset_selection();
        }
        KeyCode::Esc => {
            if !app.dash_query.is_empty() {
                app.dash_query.clear();
                app.reset_selection();
            } else {
                return Some(String::new()); // empty = quit
            }
        }
        KeyCode::Enter => {
            if let Some(sb) = app.selected_sandbox() {
                let name = sb.name.clone();
                let session = tmux_session(&name);
                let tmux_active = sb.tmux_active;
                // `sb` borrow ends here; `update_mru` takes &mut app.
                app.update_mru(&name);
                if tmux_active {
                    return Some(session);
                } else {
                    app.spawn_working_op(
                        format!("Resuming sandbox '{}'...", name),
                        move || {
                            core::resume_sandbox(&name, |_| {})
                                .map(|session| Some(session))
                                .map_err(|e| e.to_string())
                        },
                    );
                }
            }
        }
        _ => {}
    }
    None
}

/// Dispatch a command entered via `:` command mode. Returns Some(session) to
/// switch to a tmux session, Some("") to quit, or None to stay on dashboard.
fn dispatch_command(app: &mut App, cmd: &str) -> Option<String> {
    match cmd {
        "n" => {
            app.open_create_screen();
        }
        "d" => {
            if let Some(sb) = app.selected_sandbox() {
                app.confirm_delete = Some(sb.name.clone());
            }
        }
        "s" => {
            if let Some(sb) = app.selected_sandbox() {
                let name = sb.name.clone();
                app.spawn_working_op(
                    format!("Saving sandbox '{}'...", name),
                    move || {
                        core::save_sandbox(&name, |_| {})
                            .map(|()| None)
                            .map_err(|e| e.to_string())
                    },
                );
            }
        }
        "r" => {
            if let Some(sb) = app.selected_sandbox() {
                let name = sb.name.clone();
                let agent_type = metadata::read_agent(&name);
                let projects = metadata::read_projects(&name);
                let headroom = metadata::read_headroom(&name);
                app.spawn_working_op(
                    format!("Recreating sandbox '{}'...", name),
                    move || {
                        core::delete_sandbox(&name, false, |_| {})
                            .and_then(|()| {
                                let params = core::CreateParams {
                                    name: name.clone(),
                                    agent_type,
                                    projects,
                                    prompt: String::new(),
                                    headroom,
                                };
                                core::create_sandbox(&params, |_| {})
                            })
                            .map(|()| None)
                            .map_err(|e| e.to_string())
                    },
                );
            }
        }
        "p" => {
            if let Some(sb) = app.selected_sandbox() {
                let name = sb.name.clone();
                app.open_pull_screen(&name);
            }
        }
        "P" => {
            if let Some(sb) = app.selected_sandbox() {
                let name = sb.name.clone();
                app.open_push_screen(&name, false);
            }
        }
        "fp" => {
            if let Some(sb) = app.selected_sandbox() {
                let name = sb.name.clone();
                app.open_push_screen(&name, true);
            }
        }
        "R" => {
            app.refresh_sandboxes();
        }
        "q" => {
            return Some(String::new()); // empty = quit
        }
        _ => {} // unknown command — ignore
    }
    None
}

fn handle_create_key(app: &mut App, key: KeyCode, _mods: KeyModifiers) {
    // Dismiss error on any key
    if app.form_error.is_some() {
        app.form_error = None;
        return;
    }

    match key {
        KeyCode::Esc => {
            app.screen = Screen::Dashboard;
        }
        KeyCode::Tab => {
            app.form_field = app.form_field.next();
        }
        KeyCode::BackTab => {
            app.form_field = app.form_field.prev();
        }
        KeyCode::Enter => {
            if app.form_field == CreateField::Prompt {
                app.start_create();
            } else {
                app.form_field = app.form_field.next();
            }
        }
        _ => match app.form_field {
            CreateField::Name => match key {
                KeyCode::Backspace => {
                    app.form_name.pop();
                }
                KeyCode::Char(c) => {
                    app.form_name.push(c);
                }
                _ => {}
            },
            CreateField::Agent => match key {
                KeyCode::Left | KeyCode::Char('h') => {
                    if app.form_agent > 0 {
                        app.form_agent -= 1;
                    }
                }
                KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ') => {
                    app.form_agent = (app.form_agent + 1).min(1);
                }
                _ => {}
            },
            CreateField::Projects => match key {
                KeyCode::Up | KeyCode::Char('k') => {
                    if app.form_project_cursor > 0 {
                        app.form_project_cursor -= 1;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if app.form_project_cursor + 1 < app.form_projects.len() {
                        app.form_project_cursor += 1;
                    }
                }
                KeyCode::Char(' ') => {
                    if let Some((_, sel)) =
                        app.form_projects.get_mut(app.form_project_cursor)
                    {
                        *sel = !*sel;
                    }
                }
                _ => {}
            },
            CreateField::Prompt => match key {
                KeyCode::Backspace => {
                    app.form_prompt.pop();
                }
                KeyCode::Char(c) => {
                    app.form_prompt.push(c);
                }
                _ => {}
            },
        },
    }
}

fn handle_output_key(app: &mut App, key: KeyCode) {
    match key {
        KeyCode::Esc => {
            if app.output_done {
                app.screen = Screen::Dashboard;
                app.refresh_sandboxes();
                // Reset form for next use
                app.form_name = core::default_name_from_pwd();
                app.form_prompt = String::new();
                app.form_agent = 0;
            }
        }
        _ => {}
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn centered_rect(percent_x: u16, height: u16, r: Rect) -> Rect {
    let popup_width = r.width * percent_x / 100;
    let x = r.x + (r.width.saturating_sub(popup_width)) / 2;
    let y = r.y + (r.height.saturating_sub(height)) / 2;
    Rect {
        x,
        y,
        width: popup_width.min(r.width),
        height: height.min(r.height),
    }
}

// ── Entry point ───────────────────────────────────────────────────────────────

pub fn cmd_ui() -> Result<()> {
    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new();
    let result = run_app(&mut terminal, &mut app);

    // Restore terminal
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    // Propagate any internal error
    let switch_to = result?;

    // Switch tmux session if requested
    if let Some(session) = switch_to {
        if !session.is_empty() {
            tmux::switch_or_attach(&session);
        }
    }

    Ok(())
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> Result<Option<String>> {
    loop {
        // Poll background loads / refreshes
        app.poll_loading();

        // Poll output channel if on Output screen
        let switch_target = if app.screen == Screen::Output {
            app.poll_output()
        } else {
            None
        };

        // Poll pull channels if on Pull screen
        if app.screen == Screen::Pull {
            app.poll_pull();
        }

        // Poll push channels if on Push screen
        if app.screen == Screen::Push {
            app.poll_push();
        }

        // Poll background working op (delete / save / recreate / resume)
        if let Some(session) = app.poll_working_op() {
            terminal.draw(|f| render(f, app))?;
            return Ok(Some(session));
        }

        terminal.draw(|f| render(f, app))?;

        // If create succeeded, exit immediately to switch
        if let Some(session) = switch_target {
            // Brief pause to let user read the "Done!" message
            std::thread::sleep(Duration::from_millis(800));
            return Ok(Some(session));
        }

        if event::poll(Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                let code = key.code;
                let mods = key.modifiers;

                // Global: Ctrl-C always quits
                if code == KeyCode::Char('c') && mods.contains(KeyModifiers::CONTROL) {
                    return Ok(None);
                }

                match app.screen {
                    Screen::Dashboard => {
                        if let Some(target) = handle_dashboard_key(app, code, mods) {
                            return Ok(if target.is_empty() { None } else { Some(target) });
                        }
                    }
                    Screen::Create => handle_create_key(app, code, mods),
                    Screen::Output => handle_output_key(app, code),
                    Screen::Pull => handle_pull_key(app, code),
                    Screen::Push => handle_push_key(app, code),
                }
            }
        }
    }
}

