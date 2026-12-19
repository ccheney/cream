use crate::admin_client::send_admin_command;
use cream_core::policy::{AdminCommand, AdminResponse, FeedHealth, PolicyConfig, RouteCheckResult};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

struct TuiState {
    health: Option<FeedHealth>,
    policy: Option<PolicyConfig>,
    routes: Vec<RouteCheckResult>,
    status_line: String,
    gap_active: bool,
    last_refresh: Instant,
}

pub async fn run_admin_tui(
    socket_path: &Path,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut state = TuiState {
        health: None,
        policy: None,
        routes: Vec::new(),
        status_line: format!("Connected to {}", socket_path.display()),
        gap_active: false,
        last_refresh: Instant::now(),
    };

    refresh_state(socket_path, &mut state, true).await;

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_loop(&mut terminal, socket_path, &mut state).await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    res
}

async fn refresh_state(socket_path: &Path, state: &mut TuiState, include_routes: bool) {
    let cmd = if include_routes {
        AdminCommand::TestRoutes
    } else {
        AdminCommand::Status
    };
    match send_admin_command(socket_path, &cmd).await {
        Ok(AdminResponse::Ok {
            message,
            health,
            policy,
            routes,
        }) => {
            if let Some(h) = health {
                state.gap_active = matches!(
                    h.overall_coverage,
                    cream_core::policy::CoverageLevel::DegradedGap
                );
                state.health = Some(h);
            }
            if let Some(p) = policy {
                state.policy = Some(p);
            }
            if let Some(r) = routes {
                state.routes = r;
            }
            state.status_line = message;
            state.last_refresh = Instant::now();
        }
        Ok(AdminResponse::Error { code, message }) => {
            state.status_line = format!("Error [{code}]: {message}");
        }
        Err(err) => {
            state.status_line = format!("Socket error: {err}");
        }
    }
}

async fn apply_command(socket_path: &Path, state: &mut TuiState, cmd: AdminCommand) {
    match send_admin_command(socket_path, &cmd).await {
        Ok(AdminResponse::Ok {
            message,
            health,
            policy,
            routes,
        }) => {
            if let Some(h) = health {
                state.gap_active = matches!(
                    h.overall_coverage,
                    cream_core::policy::CoverageLevel::DegradedGap
                );
                state.health = Some(h);
            }
            if let Some(p) = policy {
                state.policy = Some(p);
            }
            if let Some(r) = routes {
                state.routes = r;
            }
            state.status_line = message;
        }
        Ok(AdminResponse::Error { code, message }) => {
            state.status_line = format!("Error [{code}]: {message}");
        }
        Err(err) => {
            state.status_line = format!("Socket error: {err}");
        }
    }
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    socket_path: &Path,
    state: &mut TuiState,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    loop {
        terminal.draw(|frame| draw_ui(frame, socket_path, state))?;

        if event::poll(Duration::from_millis(200))?
            && let Event::Key(key) = event::read()?
        {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => break,
                KeyCode::Char('r') => refresh_state(socket_path, state, false).await,
                KeyCode::Char('t') => refresh_state(socket_path, state, true).await,
                KeyCode::Char('p') => {
                    let paused = state
                        .policy
                        .as_ref()
                        .map(|p| p.entries_paused)
                        .unwrap_or(false);
                    let cmd = if paused {
                        AdminCommand::ResumeEntries {
                            actor: "cream-admin-tui".into(),
                        }
                    } else {
                        AdminCommand::PauseEntries {
                            actor: "cream-admin-tui".into(),
                            reason: "Operator paused from local TUI".into(),
                        }
                    };
                    apply_command(socket_path, state, cmd).await;
                }
                KeyCode::Char('g') => {
                    let next = !state.gap_active;
                    apply_command(
                        socket_path,
                        state,
                        AdminCommand::SimulateFeedGap { active: next },
                    )
                    .await;
                }
                KeyCode::Char('+') | KeyCode::Char('=') => {
                    apply_command(
                        socket_path,
                        state,
                        AdminCommand::InjectSyntheticTick {
                            symbol: "NVDA".into(),
                            delta_cents: 4,
                        },
                    )
                    .await;
                }
                KeyCode::Char('-') => {
                    apply_command(
                        socket_path,
                        state,
                        AdminCommand::InjectSyntheticTick {
                            symbol: "NVDA".into(),
                            delta_cents: -4,
                        },
                    )
                    .await;
                }
                _ => {}
            }
        }

        if state.last_refresh.elapsed() >= Duration::from_secs(3) {
            refresh_state(socket_path, state, false).await;
        }
    }
    Ok(())
}

fn draw_ui(frame: &mut ratatui::Frame, socket_path: &Path, state: &TuiState) {
    let amber = Color::Rgb(217, 119, 6);
    let gain = Color::Rgb(32, 134, 84);
    let loss = Color::Rgb(198, 77, 64);
    let muted = Color::DarkGray;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(8),
            Constraint::Min(8),
            Constraint::Length(3),
        ])
        .split(frame.area());

    let mode_label = state
        .health
        .as_ref()
        .map(|h| h.mode.badge())
        .unwrap_or("DISCONNECTED");
    let header_text = Line::from(vec![
        Span::styled(
            " CREAM ADMIN ",
            Style::default()
                .fg(Color::Black)
                .bg(amber)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(mode_label, Style::default().fg(amber).add_modifier(Modifier::BOLD)),
        Span::raw("  ·  Unix socket: "),
        Span::styled(socket_path.display().to_string(), Style::default().fg(muted)),
    ]);
    let header = Paragraph::new(header_text)
        .block(Block::default().borders(Borders::ALL).title("Local Operator Console (0600)"));
    frame.render_widget(header, chunks[0]);

    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(chunks[1]);

    let summary_lines = if let (Some(h), Some(p)) = (&state.health, &state.policy) {
        vec![
            Line::from(vec![
                Span::raw("Entries: "),
                Span::styled(
                    if p.entries_paused { "PAUSED" } else { "ACTIVE" },
                    Style::default()
                        .fg(if p.entries_paused { loss } else { gain })
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(format!("   Policy v{}  ({})", p.version, p.strategy_version)),
            ]),
            Line::from(format!(
                "Coverage: {}   Lease: {}",
                h.overall_coverage.label(),
                if h.exclusive_lease_held { "HELD" } else { "LOST" }
            )),
            Line::from(format!(
                "Journal cursor: #{}   Dashboard WS clients: {}",
                h.durable_cursor, h.active_ws_clients
            )),
            Line::from(format!(
                "Risk caps: quote <= {} ms · spread <= {} bps · max pos {}",
                p.risk.max_quote_age_ms, p.risk.max_spread_bps, p.risk.max_open_positions
            )),
            Line::from(format!(
                "OPRA slots: {} / {}   Daily OpenRouter cap: ${:.2}",
                h.opra_slots_used, h.opra_slots_limit, p.daily_inference_budget_usd
            )),
        ]
    } else {
        vec![Line::from("Awaiting engine status...")]
    };
    let summary_box = Paragraph::new(summary_lines)
        .block(Block::default().borders(Borders::ALL).title("Engine & Policy"));
    frame.render_widget(summary_box, top_cols[0]);

    let voter_rows: Vec<Row> = state
        .policy
        .as_ref()
        .map(|p| {
            p.core_voters
                .iter()
                .chain(p.shadow_voters.iter())
                .map(|v| {
                    Row::new(vec![
                        Cell::from(v.display_name.clone()),
                        Cell::from(v.model_id.clone()),
                        Cell::from(if v.is_shadow { "Shadow 5" } else { "Core 3" }),
                        Cell::from(if v.live_eligible { "Yes" } else { "Paper" }),
                    ])
                })
                .collect()
        })
        .unwrap_or_default();
    let voter_table = Table::new(
        voter_rows,
        [
            Constraint::Length(18),
            Constraint::Min(22),
            Constraint::Length(10),
            Constraint::Length(7),
        ],
    )
    .header(
        Row::new(["Voter", "OpenRouter Model", "Panel", "Live"])
            .style(Style::default().fg(amber).add_modifier(Modifier::BOLD)),
    )
    .block(Block::default().borders(Borders::ALL).title("Pinned Voter Roster"));
    frame.render_widget(voter_table, top_cols[1]);

    let bottom_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(chunks[2]);

    let chan_rows: Vec<Row> = state
        .health
        .as_ref()
        .map(|h| {
            h.channels
                .iter()
                .map(|c| {
                    Row::new(vec![
                        Cell::from(c.name.clone()),
                        Cell::from(if c.connected { "UP" } else { "GAP" }).style(Style::default().fg(
                            if c.connected { gain } else { loss },
                        )),
                        Cell::from(format!("{} ms", c.queue_lag_ms)),
                        Cell::from(c.gaps_detected.to_string()),
                    ])
                })
                .collect()
        })
        .unwrap_or_default();
    let chan_table = Table::new(
        chan_rows,
        [
            Constraint::Min(22),
            Constraint::Length(6),
            Constraint::Length(9),
            Constraint::Length(6),
        ],
    )
    .header(
        Row::new(["Feed Channel", "State", "Lag", "Gaps"])
            .style(Style::default().fg(amber).add_modifier(Modifier::BOLD)),
    )
    .block(Block::default().borders(Borders::ALL).title("Feeds & Entitlements"));
    frame.render_widget(chan_table, bottom_cols[0]);

    let route_rows: Vec<Row> = state
        .routes
        .iter()
        .map(|r| {
            Row::new(vec![
                Cell::from(r.name.clone()),
                Cell::from(if r.configured { "OK" } else { "OFF" }).style(Style::default().fg(
                    if r.configured { gain } else { muted },
                )),
                Cell::from(r.status.clone()),
            ])
        })
        .collect();
    let route_table = Table::new(
        route_rows,
        [Constraint::Length(22), Constraint::Length(5), Constraint::Min(18)],
    )
    .header(
        Row::new(["Integration", "Env", "Status"])
            .style(Style::default().fg(amber).add_modifier(Modifier::BOLD)),
    )
    .block(Block::default().borders(Borders::ALL).title("Route Capability Checks"));
    frame.render_widget(route_table, bottom_cols[1]);

    let footer = Paragraph::new(Line::from(vec![
        Span::styled("[p]", Style::default().fg(amber).add_modifier(Modifier::BOLD)),
        Span::raw(" Pause/Resume  "),
        Span::styled("[g]", Style::default().fg(amber).add_modifier(Modifier::BOLD)),
        Span::raw(" Feed gap  "),
        Span::styled("[+/-]", Style::default().fg(amber).add_modifier(Modifier::BOLD)),
        Span::raw(" NVDA tick  "),
        Span::styled("[t]", Style::default().fg(amber).add_modifier(Modifier::BOLD)),
        Span::raw(" Routes  "),
        Span::styled("[r]", Style::default().fg(amber).add_modifier(Modifier::BOLD)),
        Span::raw(" Refresh  "),
        Span::styled("[q]", Style::default().fg(amber).add_modifier(Modifier::BOLD)),
        Span::raw(" Quit   │   "),
        Span::raw(&state.status_line),
    ]))
    .block(Block::default().borders(Borders::ALL).title("Controls & Audit"));
    frame.render_widget(footer, chunks[3]);
}
