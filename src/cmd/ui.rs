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

use crate::name::{tmux_session, validate_name};
use crate::sandbox::{agent, core, metadata, provider, tmux};

// ── Data ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct SandboxInfo {
    name: String,
    provider_status: &'static str,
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
        let prov_status = prov.status(&name);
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

// ── Screens ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Screen {
    Dashboard,
    Create,
    Output,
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

    // Create form
    form_name: String,
    form_agent: usize,          // 0 = opencode, 1 = claude
    form_projects: Vec<(String, bool)>,
    form_project_cursor: usize,
    form_field: CreateField,
    form_prompt: String,
    form_error: Option<String>,

    // Output (create progress)
    output_lines: Vec<String>,
    output_rx: Option<mpsc::Receiver<Result<(), String>>>,
    output_log_rx: Option<mpsc::Receiver<String>>,
    output_scroll: usize,
    output_done: bool,
    output_error: Option<String>,
    output_session: String,
}

impl App {
    fn new() -> Self {
        let sandboxes = load_sandboxes();
        let mut dashboard_state = ListState::default();
        if !sandboxes.is_empty() {
            dashboard_state.select(Some(0));
        }

        let all_projects = core::discover_projects();
        let form_projects: Vec<(String, bool)> =
            all_projects.into_iter().map(|p| (p, false)).collect();

        // Pre-fill name from $PWD
        let form_name = core::default_name_from_pwd();

        // Pre-select the current project if present
        let mut form_projects_with_sel = form_projects;
        if !form_name.is_empty() {
            for (name, selected) in &mut form_projects_with_sel {
                if name == &form_name {
                    *selected = true;
                }
            }
        }

        App {
            screen: Screen::Dashboard,
            sandboxes,
            dashboard_state,
            confirm_delete: None,
            form_name,
            form_agent: 0,
            form_projects: form_projects_with_sel,
            form_project_cursor: 0,
            form_field: CreateField::Name,
            form_prompt: String::new(),
            form_error: None,
            output_lines: Vec::new(),
            output_rx: None,
            output_log_rx: None,
            output_scroll: 0,
            output_done: false,
            output_error: None,
            output_session: String::new(),
        }
    }

    fn selected_sandbox(&self) -> Option<&SandboxInfo> {
        self.dashboard_state
            .selected()
            .and_then(|i| self.sandboxes.get(i))
    }

    fn refresh_sandboxes(&mut self) {
        let sel_name = self
            .selected_sandbox()
            .map(|s| s.name.clone());
        self.sandboxes = load_sandboxes();
        // Restore selection by name if possible
        if let Some(name) = sel_name {
            let idx = self.sandboxes.iter().position(|s| s.name == name);
            self.dashboard_state.select(idx.or(if self.sandboxes.is_empty() { None } else { Some(0) }));
        } else if !self.sandboxes.is_empty() {
            self.dashboard_state.select(Some(0));
        } else {
            self.dashboard_state.select(None);
        }
    }

    fn open_create_screen(&mut self) {
        self.screen = Screen::Create;
        self.form_field = CreateField::Name;
        self.form_error = None;
        // Reset project selections; re-discover in case projects changed
        let all_projects = core::discover_projects();
        self.form_projects = all_projects.into_iter().map(|p| {
            let selected = p == self.form_name;
            (p, selected)
        }).collect();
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
    }
}

fn render_dashboard(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // title bar
            Constraint::Min(0),    // list
            Constraint::Length(1), // help bar
        ])
        .split(area);

    // Title bar
    let title = Paragraph::new(Line::from(vec![
        Span::styled(" Sandboxes", Style::default().add_modifier(Modifier::BOLD)),
    ]))
    .style(Style::default().bg(Color::DarkGray).fg(Color::White));
    f.render_widget(title, chunks[0]);

    // Sandbox list
    if app.sandboxes.is_empty() {
        let empty = Paragraph::new("\n  No sandboxes found.\n\n  Press n to create one.")
            .block(Block::default().borders(Borders::ALL));
        f.render_widget(empty, chunks[1]);
    } else {
        let items: Vec<ListItem> = app
            .sandboxes
            .iter()
            .map(|s| {
                let prov_style = match s.provider_status {
                    "running" => Style::default().fg(Color::Green),
                    "exists" => Style::default().fg(Color::Yellow),
                    _ => Style::default().fg(Color::DarkGray),
                };
                let tmux_style = if s.tmux_active {
                    Style::default().fg(Color::Green)
                } else {
                    Style::default().fg(Color::DarkGray)
                };

                let projects_str = s.projects.join(" ");

                let line = Line::from(vec![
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
                ]);
                ListItem::new(line)
            })
            .collect();

        // Header line above the list
        let header_area = Rect {
            y: chunks[1].y,
            height: 1,
            ..chunks[1]
        };
        let list_area = Rect {
            y: chunks[1].y + 1,
            height: chunks[1].height.saturating_sub(1),
            ..chunks[1]
        };

        let header = Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {:<32}", "NAME"),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:<12}", "PROVIDER"),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:<12}", "AGENT"),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:<8}", "TMUX"),
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " PROJECTS",
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(Style::default().bg(Color::Black));
        f.render_widget(header, header_area);

        let list = List::new(items)
            .highlight_style(
                Style::default()
                    .bg(Color::Blue)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("▶");
        f.render_stateful_widget(list, list_area, &mut app.dashboard_state);
    }

    // Help bar
    let help = Paragraph::new(Line::from(vec![
        Span::styled(" ↑↓/jk navigate", Style::default().fg(Color::DarkGray)),
        Span::styled("  enter switch", Style::default().fg(Color::DarkGray)),
        Span::styled("  n new", Style::default().fg(Color::Green)),
        Span::styled("  d delete", Style::default().fg(Color::Red)),
        Span::styled("  r recreate", Style::default().fg(Color::Yellow)),
        Span::styled("  s save", Style::default().fg(Color::DarkGray)),
        Span::styled("  R refresh", Style::default().fg(Color::DarkGray)),
        Span::styled("  q quit", Style::default().fg(Color::DarkGray)),
    ]))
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

/// Returns Some(session) if we should switch to a tmux session and exit.
fn handle_dashboard_key(app: &mut App, key: KeyCode, mods: KeyModifiers) -> Option<String> {
    let _ = mods;

    // Delete confirmation active
    if let Some(name) = app.confirm_delete.clone() {
        match key {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                app.confirm_delete = None;
                // Run delete in-process
                let args = vec![name];
                let _ = crate::cmd::delete::cmd_delete(&args);
                app.refresh_sandboxes();
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                app.confirm_delete = None;
            }
            _ => {}
        }
        return None;
    }

    match key {
        KeyCode::Char('q') | KeyCode::Esc => return Some(String::new()), // empty = just quit
        KeyCode::Up | KeyCode::Char('k') => {
            let n = app.sandboxes.len();
            if n > 0 {
                let i = app.dashboard_state.selected().unwrap_or(0);
                app.dashboard_state.select(Some(if i == 0 { n - 1 } else { i - 1 }));
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            let n = app.sandboxes.len();
            if n > 0 {
                let i = app.dashboard_state.selected().unwrap_or(0);
                app.dashboard_state.select(Some((i + 1) % n));
            }
        }
        KeyCode::Enter => {
            if let Some(sb) = app.selected_sandbox() {
                let name = sb.name.clone();
                let session = tmux_session(&name);
                if sb.tmux_active {
                    return Some(session);
                } else {
                    // Resume the sandbox in-process
                    let _ = core::resume_sandbox(&name, |_| {});
                    app.refresh_sandboxes();
                    return Some(session);
                }
            }
        }
        KeyCode::Char('n') => {
            app.open_create_screen();
        }
        KeyCode::Char('d') => {
            if let Some(sb) = app.selected_sandbox() {
                app.confirm_delete = Some(sb.name.clone());
            }
        }
        KeyCode::Char('s') => {
            if let Some(sb) = app.selected_sandbox() {
                let args = vec![sb.name.clone()];
                let _ = crate::cmd::save::cmd_save(&args);
            }
        }
        KeyCode::Char('r') => {
            if let Some(sb) = app.selected_sandbox() {
                let args = vec![sb.name.clone()];
                let _ = crate::cmd::recreate::cmd_recreate(&args);
                app.refresh_sandboxes();
            }
        }
        KeyCode::Char('R') => {
            app.refresh_sandboxes();
        }
        _ => {}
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
        // Poll output channel if on Output screen
        let switch_target = if app.screen == Screen::Output {
            app.poll_output()
        } else {
            None
        };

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
                }
            }
        }
    }
}
