use anyhow::{anyhow, Context, Result};
use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, EventStream, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, size as term_size};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::Clear;
use ratatui::{Terminal, TerminalOptions, Viewport};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use unicode_width::UnicodeWidthChar;

use crate::agent_loop::{Agent, ProgressEvent, StatsSnapshot};
use crate::goal::{self, GoalSpec};
use crate::paths::XdgPaths;
use crate::session::{self, SessionLog};
use crate::util::canonical_or_normalized;

const VIEW_H: u16 = 6;
const INPUT_H: u16 = 4;
const TUI_HELP: &str = "Commands: /help /model /stats /goal /resume /new /compact /config /quit\nKeys: Enter send · Ctrl+J/Alt+Enter newline · Up/Down history or lines · Ctrl+C cancel/clear · Ctrl+D exit";

enum UiCommand {
    Submit(String),
    Compact,
    Model(String),
    Stats,
    Config,
    Resume(String),
    New,
    Goal(Option<String>),
    Quit,
}

enum WorkerMsg {
    Output {
        text: String,
    },
    Done {
        stats: Option<StatsSnapshot>,
        model: Option<String>,
    },
}

struct TuiGuard {
    raw: bool,
    paste: bool,
}

impl TuiGuard {
    fn new() -> Result<Self> {
        enable_raw_mode().context("enabling raw mode")?;
        let mut out = std::io::stdout();
        execute!(out, EnableBracketedPaste).ok();
        Ok(Self {
            raw: true,
            paste: true,
        })
    }
    fn cleanup(&mut self) {
        if self.paste {
            let _ = execute!(std::io::stdout(), DisableBracketedPaste);
            self.paste = false;
        }
        if self.raw {
            let _ = disable_raw_mode();
            self.raw = false;
        }
        let _ = execute!(std::io::stdout(), Show);
    }
}

impl Drop for TuiGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub async fn run_tui(
    mut agent: Agent,
    paths: XdgPaths,
    config_path: PathBuf,
    extra_shell_env: Vec<(String, String)>,
) -> Result<()> {
    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel::<ProgressEvent>();
    agent.set_progress(Some(progress_tx));
    let cancel_handle = agent.shell.cancel_handle();
    let cancel_flag = agent.cancel_flag.clone();
    let shared_tmp = agent.shared_tmp.clone();
    let concurrency = agent.config.agent.concurrency;
    let context_limit = agent.model.context_limit;
    let initial_model = agent.model.full_id.clone();
    let initial_session = agent.session_id().to_string();
    let initial_stats = agent.snapshot();

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<UiCommand>();
    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<WorkerMsg>();
    let worker = tokio::spawn(worker_loop(
        agent,
        cmd_rx,
        msg_tx,
        paths,
        config_path,
        extra_shell_env,
    ));

    let guard = TuiGuard::new()?;
    let size = term_size().unwrap_or((80, 24));
    let start_row = size.1.saturating_sub(VIEW_H);
    let mut out = std::io::stdout();
    let _ = execute!(out, MoveTo(0, start_row));
    let backend = CrosstermBackend::new(std::io::stdout());
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(VIEW_H),
        },
    )?;
    terminal.hide_cursor().ok();

    let mut state = UiState {
        input: Vec::new(),
        cursor: 0,
        running: false,
        quit: false,
        pending_quit: false,
        status: "Enter send · Ctrl+J/Alt+Enter newline · /quit".to_string(),
        stats: initial_stats,
        model: initial_model.clone(),
        context_limit,
        shared_tmp,
        concurrency,
        spinner: 0usize,
        assistant_buf: String::new(),
        assistant_text: String::new(),
        last_streamed: None,
        input_history: Vec::new(),
        history_pos: None,
        history_draft: String::new(),
    };
    push_lines(
        &mut terminal,
        &format!(
            "OneSH v0.1 · session {} · model {}",
            initial_session, initial_model
        ),
    );

    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(120));
    let draw_result: Result<()> = async {
        loop {
            draw(&mut terminal, &state, false)?;
            if state.quit {
                break;
            }
            tokio::select! {
                _ = tick.tick() => {
                    if state.running {
                        state.spinner = state.spinner.wrapping_add(1);
                    }
                }
                ev = events.next() => {
                    match ev {
                        Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                            handle_key(
                                &mut state,
                                key,
                                &cmd_tx,
                                &cancel_handle,
                                &cancel_flag,
                                &mut terminal,
                            )?;
                        }
                        Some(Ok(Event::Paste(text))) => {
                            if !state.running {
                                insert_str(&mut state, &text.replace("\r\n", "\n").replace('\r', "\n"));
                            }
                        }
                        Some(Ok(Event::Resize(_, _))) => {
                            // terminal.draw() calls autoresize on next loop.
                            terminal.autoresize().ok();
                        }
                        Some(Err(e)) => {
                            state.status = format!("input error: {e}");
                        }
                        None => {
                            state.quit = true;
                        }
                        _ => {}
                    }
                }
                Some(ev) = progress_rx.recv() => {
                    handle_progress(&mut state, ev, &mut terminal);
                }
                Some(msg) = msg_rx.recv() => {
                    // Worker progress events are queued before the completion message
                    // on a separate channel. Drain them first so streamed text,
                    // stats, and final-answer deduplication stay ordered.
                    while let Ok(ev) = progress_rx.try_recv() {
                        handle_progress(&mut state, ev, &mut terminal);
                    }
                    handle_worker_msg(&mut state, msg, &mut terminal, &cmd_tx);
                }
            }
        }
        Ok(())
    }
    .await;

    // Ask worker to quit and clean up shell/agent.
    let _ = cmd_tx.send(UiCommand::Quit);
    let _ = tokio::time::timeout(Duration::from_secs(3), worker).await;
    terminal.clear().ok();
    terminal.show_cursor().ok();
    drop(guard);
    // Move below the cleared inline area so the shell prompt starts cleanly.
    let _ = execute!(std::io::stdout(), MoveTo(0, 0));
    let _ = std::io::stdout().flush();
    draw_result
}

fn flush_assistant_lines(
    state: &mut UiState,
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    include_tail: bool,
) {
    loop {
        if let Some(pos) = state.assistant_buf.find('\n') {
            let line: String = state.assistant_buf.drain(..=pos).collect();
            let line = line.trim_end_matches(['\r', '\n']);
            if !line.is_empty() {
                push_lines(terminal, line);
            }
        } else if include_tail || state.assistant_buf.chars().count() >= 160 {
            if !state.assistant_buf.is_empty() {
                let line = std::mem::take(&mut state.assistant_buf);
                push_lines(terminal, &line);
            }
            break;
        } else {
            break;
        }
    }
}

fn handle_progress(
    state: &mut UiState,
    ev: ProgressEvent,
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
) {
    match ev {
        ProgressEvent::UserMessage(_) => {}
        ProgressEvent::AssistantReset => {
            state.assistant_buf.clear();
            state.assistant_text.clear();
            state.last_streamed = None;
        }
        ProgressEvent::AssistantDelta { text } => {
            state.assistant_text.push_str(&text);
            state.assistant_buf.push_str(&text);
            flush_assistant_lines(state, terminal, false);
        }
        ProgressEvent::AssistantEnd => {
            flush_assistant_lines(state, terminal, true);
            if !state.assistant_text.is_empty() {
                state.last_streamed = Some(std::mem::take(&mut state.assistant_text));
            }
        }
        ProgressEvent::ToolStart { command } => {
            flush_assistant_lines(state, terminal, true);
            push_lines(terminal, &format!("$ {command}"));
        }
        ProgressEvent::ToolEnd {
            exit_code,
            duration_ms,
            truncated,
            note,
            summary,
            ..
        } => {
            flush_assistant_lines(state, terminal, true);
            let mut line = format!(
                "  exit={} ({duration_ms}ms){}",
                exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "none".into()),
                if truncated { " [truncated]" } else { "" }
            );
            if let Some(n) = note {
                line.push_str(&format!(" — {}", one_line(&n, 120)));
            }
            push_lines(terminal, &line);
            if !summary.trim().is_empty() {
                push_lines(terminal, &format!("  {}", one_line(&summary, 240)));
            }
        }
        ProgressEvent::Info(text) => {
            push_lines(terminal, &format!("[info] {}", text));
        }
        ProgressEvent::Compaction {
            trigger,
            pre_tokens,
            post_tokens,
            summary_calls,
            summarized_groups,
            kept_groups,
        } => {
            push_lines(
                terminal,
                &format!(
                    "[compact] {trigger}: groups {summarized_groups}->{kept_groups}, ~{pre_tokens}->~{post_tokens} tokens, summary_calls={summary_calls}"
                ),
            );
        }
        ProgressEvent::Stats(stats) => {
            state.stats = stats;
        }
    }
}

fn handle_worker_msg(
    state: &mut UiState,
    msg: WorkerMsg,
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    cmd_tx: &UnboundedSender<UiCommand>,
) {
    match msg {
        WorkerMsg::Output { text, .. } => {
            if text.is_empty() {
                return;
            }
            if state
                .last_streamed
                .as_deref()
                .map(|s| s.trim_end() == text.trim_end())
                .unwrap_or(false)
            {
                state.last_streamed = None;
                return;
            }
            state.last_streamed = None;
            for line in text.lines() {
                push_lines(terminal, line);
            }
        }
        WorkerMsg::Done { stats, model } => {
            if let Some(s) = stats {
                state.stats = s;
            }
            if let Some(m) = model {
                state.model = m;
            }
            state.running = false;
            state.status = "Enter send · Ctrl+J/Alt+Enter newline · /quit".to_string();
            // Reset the interrupt flag for the next turn.
            // (cancel_flag is reset by worker too; see worker_loop)
            if state.pending_quit {
                let _ = cmd_tx.send(UiCommand::Quit);
                state.quit = true;
            }
        }
    }
}

fn handle_key(
    state: &mut UiState,
    key: KeyEvent,
    cmd_tx: &UnboundedSender<UiCommand>,
    cancel_handle: &crate::shell::CancelHandle,
    cancel_flag: &Arc<std::sync::atomic::AtomicBool>,
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
) -> Result<()> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    if state.running {
        if (ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('d')))
            || matches!(key.code, KeyCode::Esc)
        {
            cancel_flag.store(true, Ordering::SeqCst);
            cancel_handle.cancel();
            state.status = "cancelling…".to_string();
        } else if matches!(key.code, KeyCode::Char('q')) && ctrl {
            cancel_flag.store(true, Ordering::SeqCst);
            cancel_handle.cancel();
            state.pending_quit = true;
            state.status = "quitting after cancel…".to_string();
        }
        return Ok(());
    }

    match key.code {
        KeyCode::Enter if !alt && !shift => {
            let text: String = state.input.iter().collect();
            if text.trim().is_empty() {
                return Ok(());
            }
            if state
                .input_history
                .last()
                .map(|last| last != &text)
                .unwrap_or(true)
            {
                state.input_history.push(text.clone());
                if state.input_history.len() > 200 {
                    state.input_history.remove(0);
                }
            }
            state.history_pos = None;
            state.history_draft.clear();
            state.input.clear();
            state.cursor = 0;
            push_user_echo(terminal, &text);
            let trimmed = text.trim().to_string();
            if trimmed.starts_with('/') {
                handle_slash(state, &trimmed, cmd_tx, terminal);
            } else {
                state.running = true;
                state.status = "running… (Ctrl+C to cancel)".to_string();
                let _ = cmd_tx.send(UiCommand::Submit(text));
            }
        }
        KeyCode::Enter if alt || shift => {
            insert_char(state, '\n');
        }
        KeyCode::Char('j') | KeyCode::Char('J') if ctrl => {
            insert_char(state, '\n');
        }
        KeyCode::Char('c') if ctrl => {
            if state.input.is_empty() {
                state.quit = true;
            } else {
                state.input.clear();
                state.cursor = 0;
                state.history_pos = None;
            }
        }
        KeyCode::Char('d') if ctrl => {
            if state.input.is_empty() {
                state.quit = true;
            }
        }
        KeyCode::Char(c) if !ctrl => {
            insert_char(state, c);
        }
        KeyCode::Backspace => {
            state.history_pos = None;
            if state.cursor > 0 {
                state.cursor -= 1;
                state.input.remove(state.cursor);
            }
        }
        KeyCode::Delete => {
            state.history_pos = None;
            if state.cursor < state.input.len() {
                state.input.remove(state.cursor);
            }
        }
        KeyCode::Left => {
            if state.cursor > 0 {
                state.cursor -= 1;
            }
        }
        KeyCode::Right => {
            if state.cursor < state.input.len() {
                state.cursor += 1;
            }
        }
        KeyCode::Home => state.cursor = 0,
        KeyCode::End => state.cursor = state.input.len(),
        KeyCode::Up => {
            let text: String = state.input.iter().collect();
            if text.contains('\n') {
                // Move to the previous line (same column where possible).
                move_cursor_line(state, -1);
            } else {
                history_up(state);
            }
        }
        KeyCode::Down => {
            let text: String = state.input.iter().collect();
            if text.contains('\n') {
                move_cursor_line(state, 1);
            } else {
                history_down(state);
            }
        }
        _ => {}
    }
    Ok(())
}

fn move_cursor_line(state: &mut UiState, delta: i32) {
    let text: String = state.input.iter().collect();
    let chars: Vec<char> = text.chars().collect();
    let mut line_start = 0usize;
    let mut line_idx = 0usize;
    for (i, ch) in chars.iter().enumerate() {
        if i == state.cursor {
            break;
        }
        if *ch == '\n' {
            line_start = i + 1;
            line_idx += 1;
        }
    }
    let col = state.cursor - line_start;
    // Compute target line boundaries.
    let mut starts = vec![0usize];
    for (i, ch) in chars.iter().enumerate() {
        if *ch == '\n' {
            starts.push(i + 1);
        }
    }
    let target_idx = (line_idx as i32 + delta).clamp(0, starts.len() as i32 - 1) as usize;
    let t_start = starts[target_idx];
    let t_end = if target_idx + 1 < starts.len() {
        starts[target_idx + 1] - 1
    } else {
        chars.len()
    };
    state.cursor = (t_start + col).min(t_end);
}

fn insert_char(state: &mut UiState, c: char) {
    state.history_pos = None;
    state.input.insert(state.cursor, c);
    state.cursor += 1;
}

fn history_up(state: &mut UiState) {
    if state.input_history.is_empty() {
        return;
    }
    if state.history_pos.is_none() {
        state.history_draft = state.input.iter().collect();
        state.history_pos = Some(state.input_history.len() - 1);
    } else if let Some(pos) = state.history_pos {
        if pos > 0 {
            state.history_pos = Some(pos - 1);
        }
    }
    if let Some(pos) = state.history_pos {
        state.input = state.input_history[pos].chars().collect();
        state.cursor = state.input.len();
    }
}

fn history_down(state: &mut UiState) {
    let Some(pos) = state.history_pos else {
        return;
    };
    if pos + 1 < state.input_history.len() {
        state.history_pos = Some(pos + 1);
        state.input = state.input_history[pos + 1].chars().collect();
        state.cursor = state.input.len();
    } else {
        state.history_pos = None;
        state.input = state.history_draft.chars().collect();
        state.cursor = state.input.len();
    }
}

fn insert_str(state: &mut UiState, s: &str) {
    for ch in s.chars() {
        if ch == '\r' {
            continue;
        }
        insert_char(state, ch);
    }
}

fn handle_slash(
    state: &mut UiState,
    line: &str,
    cmd_tx: &UnboundedSender<UiCommand>,
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
) {
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim().to_string();
    match cmd {
        "/help" | "/h" => {
            push_lines(terminal, TUI_HELP);
        }
        "/quit" => {
            state.quit = true;
        }
        "/new" => {
            state.running = true;
            state.status = "starting new session…".into();
            let _ = cmd_tx.send(UiCommand::New);
        }
        "/stats" => {
            state.running = true;
            let _ = cmd_tx.send(UiCommand::Stats);
        }
        "/config" => {
            state.running = true;
            let _ = cmd_tx.send(UiCommand::Config);
        }
        "/compact" => {
            state.running = true;
            state.status = "compacting…".into();
            let _ = cmd_tx.send(UiCommand::Compact);
        }
        "/model" => {
            state.running = true;
            let _ = cmd_tx.send(UiCommand::Model(arg));
        }
        "/resume" => {
            state.running = true;
            let _ = cmd_tx.send(UiCommand::Resume(arg));
        }
        "/goal" => {
            state.running = true;
            let _ = cmd_tx.send(UiCommand::Goal(if arg.is_empty() {
                None
            } else {
                Some(arg)
            }));
        }
        other => {
            push_lines(
                terminal,
                &format!("Unknown command {other}. Use /help for commands and keys."),
            );
        }
    }
}

struct UiState {
    input: Vec<char>,
    cursor: usize,
    running: bool,
    quit: bool,
    pending_quit: bool,
    status: String,
    stats: StatsSnapshot,
    model: String,
    context_limit: usize,
    shared_tmp: PathBuf,
    concurrency: usize,
    spinner: usize,
    assistant_buf: String,
    assistant_text: String,
    last_streamed: Option<String>,
    input_history: Vec<String>,
    history_pos: Option<usize>,
    history_draft: String,
}

fn draw(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    state: &UiState,
    _force: bool,
) -> Result<()> {
    terminal.draw(|frame| {
        let area = frame.area();
        frame.render_widget(Clear, area);
        let width = area.width.max(1) as usize;
        let style = Style::default();
        let dim = Style::default().add_modifier(Modifier::DIM);
        // Input lines (4 lines window).
        let text: String = state.input.iter().collect();
        let lines: Vec<&str> = text.split('\n').collect();
        // Find cursor line and column.
        let mut cursor_line = 0usize;
        let mut cursor_col = 0usize;
        let mut seen = 0usize;
        for (i, ch) in state.input.iter().enumerate() {
            if i == state.cursor {
                break;
            }
            if *ch == '\n' {
                cursor_line += 1;
                cursor_col = 0;
            } else {
                cursor_col += ch.width().unwrap_or(1);
            }
            seen += 1;
        }
        let _ = seen;
        let scroll = if cursor_line >= INPUT_H as usize {
            cursor_line + 1 - INPUT_H as usize
        } else {
            0
        };
        for row in 0..INPUT_H as usize {
            let idx = scroll + row;
            let y = area.y + row as u16;
            let prefix = if idx == 0 { "> " } else { "  " };
            let line_text = lines.get(idx).copied().unwrap_or("");
            let rendered = truncate_width(&format!("{prefix}{line_text}"), width);
            frame.buffer_mut().set_string(area.x, y, rendered, style);
        }
        let cursor_y =
            area.y + (cursor_line.saturating_sub(scroll)).min(INPUT_H as usize - 1) as u16;
        let cursor_x = area.x + ((2 + cursor_col).min(width.saturating_sub(1))) as u16;
        frame.set_cursor_position((cursor_x, cursor_y));
        // Status line
        let status_y = area.y + INPUT_H;
        let status = if state.running {
            let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            format!("{} {}", frames[state.spinner % frames.len()], state.status)
        } else {
            state.status.clone()
        };
        frame
            .buffer_mut()
            .set_string(area.x, status_y, truncate_width(&status, width), dim);
        // Stats line
        let stats_y = area.y + INPUT_H + 1;
        let kids = crate::runtime::count_active_slots(&state.shared_tmp, state.concurrency);
        let line = build_stats_line(state, kids);
        frame
            .buffer_mut()
            .set_string(area.x, stats_y, truncate_width(&line, width), dim);
    })?;
    Ok(())
}

fn build_stats_line(state: &UiState, kids: usize) -> String {
    let model = truncate_width(&state.model, 34);
    let ctx = match state.stats.last_input_tokens {
        Some(t) => format!("{}/{}", t, state.context_limit),
        None => "—".to_string(),
    };
    let cache = match (state.stats.cache_hit_tokens, state.stats.cache_miss_tokens) {
        (Some(h), Some(m)) if h + m > 0 => format!("{:.1}%", 100.0 * h as f64 / (h + m) as f64),
        _ => "—".to_string(),
    };
    let speed = match state.stats.last_gen_tps {
        Some(v) => format!("{v:.1}tok/s"),
        None => "—".to_string(),
    };
    let cost = match state.stats.estimated_cost_usd {
        Some(c) => format!("${c:.6}"),
        None => "—".to_string(),
    };
    let mut s = format!("{model} │ ctx {ctx} │ cache {cache} │ gen {speed} │ est {cost}");
    if kids > 0 {
        s.push_str(&format!(" │ kids {kids}"));
    }
    s
}

fn format_stats_detail(agent: &Agent) -> String {
    let s = agent.snapshot();
    let hit_rate = match (s.cache_hit_tokens, s.cache_miss_tokens) {
        (Some(h), Some(m)) if h + m > 0 => {
            format!("{:.2}%", 100.0 * h as f64 / (h + m) as f64)
        }
        _ => "—".to_string(),
    };
    let cost = s
        .estimated_cost_usd
        .map(|c| format!("${c:.6}"))
        .unwrap_or_else(|| "—".into());
    format!(
        "session={} model={}\nrequests={} compactions={} usage_missing={}\ninput_tokens={:?} output_tokens={:?}\ncache_hit={:?} cache_miss={:?} hit_rate={}\nlast_context_tokens={:?}/{}\nlast_gen_tps={}\nestimated_cost={}",
        agent.session_id(),
        agent.model.full_id,
        s.requests,
        s.compactions,
        s.usage_missing_responses,
        s.input_tokens,
        s.output_tokens,
        s.cache_hit_tokens,
        s.cache_miss_tokens,
        hit_rate,
        s.last_input_tokens,
        agent.model.context_limit,
        s.last_gen_tps
            .map(|v| format!("{v:.1} tok/s"))
            .unwrap_or_else(|| "—".into()),
        cost
    )
}

async fn worker_loop(
    mut agent: Agent,
    mut cmd_rx: UnboundedReceiver<UiCommand>,
    msg_tx: UnboundedSender<WorkerMsg>,
    paths: XdgPaths,
    config_path: PathBuf,
    extra_shell_env: Vec<(String, String)>,
) {
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            UiCommand::Quit => break,
            UiCommand::Submit(text) => {
                let res = agent.run_turn(Some(&text)).await;
                agent.cancel_flag.store(false, Ordering::SeqCst);
                match res {
                    Ok(outcome) => {
                        let _ = msg_tx.send(WorkerMsg::Output {
                            text: outcome.final_answer.clone(),
                        });
                        let _ = msg_tx.send(WorkerMsg::Done {
                            stats: Some(outcome.stats),
                            model: Some(agent.model.full_id.clone()),
                        });
                    }
                    Err(e) => {
                        let text = if agent.cancel_flag.load(Ordering::SeqCst) {
                            "cancelled".to_string()
                        } else {
                            format!("{e:#}")
                        };
                        let _ = msg_tx.send(WorkerMsg::Output { text });
                        let _ = msg_tx.send(WorkerMsg::Done {
                            stats: Some(agent.snapshot()),
                            model: Some(agent.model.full_id.clone()),
                        });
                    }
                }
            }
            UiCommand::Compact => {
                let res = agent.compact_manual().await;
                match res {
                    Ok(out) => {
                        let _ = msg_tx.send(WorkerMsg::Output {
                            text: format!(
                                "[compact] summarized {} group(s), kept {}; ~{} -> ~{} tokens ({} summary call(s))",
                                out.summarized_groups, out.kept_groups, out.pre_tokens, out.post_tokens, out.summary_calls
                            ),
                        });
                    }
                    Err(e) => {
                        let _ = msg_tx.send(WorkerMsg::Output {
                            text: format!("compact failed: {e:#}"),
                        });
                    }
                }
                let _ = msg_tx.send(WorkerMsg::Done {
                    stats: Some(agent.snapshot()),
                    model: Some(agent.model.full_id.clone()),
                });
            }
            UiCommand::Model(arg) => {
                if arg.trim().is_empty() {
                    let _ = msg_tx.send(WorkerMsg::Output {
                        text: format!(
                            "current model: {}\nusage: /model <provider/model>",
                            agent.model.full_id
                        ),
                    });
                } else {
                    match agent.switch_model(arg.trim()).await {
                        Ok(()) => {
                            let _ = msg_tx.send(WorkerMsg::Output {
                                text: format!("model switched to {}", agent.model.full_id),
                            });
                        }
                        Err(e) => {
                            let _ = msg_tx.send(WorkerMsg::Output {
                                text: format!("model switch failed: {e:#}"),
                            });
                        }
                    }
                }
                let _ = msg_tx.send(WorkerMsg::Done {
                    stats: Some(agent.snapshot()),
                    model: Some(agent.model.full_id.clone()),
                });
            }
            UiCommand::Stats => {
                let _ = msg_tx.send(WorkerMsg::Output {
                    text: format_stats_detail(&agent),
                });
                let _ = msg_tx.send(WorkerMsg::Done {
                    stats: Some(agent.snapshot()),
                    model: None,
                });
            }
            UiCommand::Config => {
                let toml = toml::to_string_pretty(&agent.config)
                    .unwrap_or_else(|e| format!("<error: {e}>"));
                let _ = msg_tx.send(WorkerMsg::Output {
                    text: format!("config file: {}\n{toml}", config_path.display()),
                });
                let _ = msg_tx.send(WorkerMsg::Done {
                    stats: None,
                    model: None,
                });
            }
            UiCommand::Resume(arg) => {
                let res = resume_in_tui(&mut agent, &paths, &arg, &extra_shell_env).await;
                match res {
                    Ok(text) => {
                        let _ = msg_tx.send(WorkerMsg::Output { text });
                    }
                    Err(e) => {
                        let _ = msg_tx.send(WorkerMsg::Output {
                            text: format!("resume failed: {e:#}"),
                        });
                    }
                }
                let _ = msg_tx.send(WorkerMsg::Done {
                    stats: Some(agent.snapshot()),
                    model: Some(agent.model.full_id.clone()),
                });
            }
            UiCommand::New => {
                let res = new_session_in_tui(&mut agent, &extra_shell_env).await;
                match res {
                    Ok(text) => {
                        let _ = msg_tx.send(WorkerMsg::Output { text });
                    }
                    Err(e) => {
                        let _ = msg_tx.send(WorkerMsg::Output {
                            text: format!("new session failed: {e:#}"),
                        });
                    }
                }
                let _ = msg_tx.send(WorkerMsg::Done {
                    stats: Some(agent.snapshot()),
                    model: Some(agent.model.full_id.clone()),
                });
            }
            UiCommand::Goal(arg) => {
                let res = goal_in_tui(&mut agent, arg).await;
                agent.cancel_flag.store(false, Ordering::SeqCst);
                match res {
                    Ok((text, _)) => {
                        let _ = msg_tx.send(WorkerMsg::Output { text });
                    }
                    Err(e) => {
                        let _ = msg_tx.send(WorkerMsg::Output {
                            text: format!("goal failed: {e:#}"),
                        });
                    }
                }
                let _ = msg_tx.send(WorkerMsg::Done {
                    stats: Some(agent.snapshot()),
                    model: Some(agent.model.full_id.clone()),
                });
            }
        }
    }
}

async fn resume_in_tui(
    agent: &mut Agent,
    paths: &XdgPaths,
    selector: &str,
    extra_shell_env: &[(String, String)],
) -> Result<String> {
    if selector.trim().is_empty() {
        let sessions = session::list_sessions(paths, Some(&agent.workspace_root), false)?;
        let mut s = String::from("Available sessions (use /resume <id>):\n");
        for sess in sessions {
            s.push_str(&format!(
                "  {}  {}  {}  {} events\n",
                sess.session_id,
                sess.started_ts.as_deref().unwrap_or("-"),
                sess.first_user_preview.as_deref().unwrap_or(""),
                sess.event_count
            ));
        }
        if s.lines().count() == 1 {
            s.push_str("  (none)\n");
        }
        return Ok(s.trim_end().to_string());
    }
    let path =
        match session::resolve_session_path(paths, Some(&agent.workspace_root), selector, false) {
            Ok(p) => p,
            Err(_) => session::resolve_session_path(paths, None, selector, true)?,
        };
    let (log, recovery) = SessionLog::open(paths, &path)?;
    if canonical_or_normalized(&log.workspace_root)
        != canonical_or_normalized(&agent.workspace_root)
    {
        return Err(anyhow!(
            "session {} belongs to workspace {}; /new or restart onesh -C there",
            log.session_id,
            log.workspace_root.display()
        ));
    }
    let last_cwd = log_events_last_cwd(&log);
    let initial_cwd = match last_cwd {
        Some(p) if p.is_dir() => Some(p),
        _ if agent.workspace_root.is_dir() => None,
        _ => return Err(anyhow!("workspace root and last shell CWD are missing")),
    };
    let session_id = log.session_id.clone();
    let session_dir = paths
        .session_dir_for_workspace(&log.workspace_root)
        .join("work")
        .join(&session_id);
    let count = log.events.len();
    let model = last_model_in_log(&log);
    agent
        .replace_session(log, session_dir, initial_cwd.as_deref(), extra_shell_env)
        .await?;
    if let Some(m) = model {
        if m != agent.model.full_id {
            if let Err(e) = agent.switch_model(&m).await {
                agent.emit(ProgressEvent::Info(format!(
                    "could not restore session model {m}: {e:#}"
                )));
            }
        }
    }
    Ok(format!(
        "resumed session {session_id} ({count} events, truncated_tail={} bytes, model={})",
        recovery.truncated_tail_bytes, agent.model.full_id
    ))
}

async fn new_session_in_tui(
    agent: &mut Agent,
    extra_shell_env: &[(String, String)],
) -> Result<String> {
    let id = SessionLog::new_id();
    let log = SessionLog::create(
        Some(&agent.paths),
        &agent.workspace_root,
        Some(id.clone()),
        false,
    )?;
    let session_dir = agent
        .paths
        .session_dir_for_workspace(&agent.workspace_root)
        .join("work")
        .join(&id);
    agent
        .replace_session(log, session_dir, None, extra_shell_env)
        .await?;
    Ok(format!(
        "started new session {id} (model={})",
        agent.model.full_id
    ))
}

async fn goal_in_tui(agent: &mut Agent, arg: Option<String>) -> Result<(String, bool)> {
    let existing = goal::existing_goal(&agent.session.events);
    match arg {
        None => {
            if let Some(g) = existing {
                let last = agent
                    .session
                    .events
                    .iter()
                    .rev()
                    .find(|e| e.kind == "goal_status");
                let status = last
                    .and_then(|e| e.get_str("status"))
                    .unwrap_or("no attempts yet");
                let attempt = last.and_then(|e| e.get_u64("attempt")).unwrap_or(0);
                return Ok((
                    format!(
                        "goal: {} (sha256:{})\ncheck: {:?}\njudge: {:?}\nlast status: {} (attempt {})",
                        g.path.as_deref().unwrap_or("<inline>"),
                        g.content_hash,
                        g.check,
                        g.judge,
                        status,
                        attempt
                    ),
                    false,
                ));
            }
            Ok(("no goal set; usage: /goal <GOAL.md>".to_string(), false))
        }
        Some(path_arg) => {
            let raw = PathBuf::from(&path_arg);
            let p = if raw.is_absolute() {
                raw
            } else {
                agent.workspace_root.join(raw)
            };
            let content = std::fs::read_to_string(&p)
                .with_context(|| format!("reading goal file {}", p.display()))?;
            let judge = if agent.config.goal.judge.trim().is_empty() {
                Some("inherit".into())
            } else {
                Some(agent.config.goal.judge.clone())
            };
            let spec = GoalSpec::new(Some(p.to_string_lossy().into_owned()), content, None, judge);
            let effective = goal::prepare_goal(agent, Some(spec)).await?;
            let result = goal::run_goal(agent, &effective).await?;
            let mut text = result.final_answer.clone();
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!(
                "[goal] status={} attempts={} missing={}",
                result.status,
                result.attempts,
                result.missing.len()
            ));
            Ok((text, result.exit_code != 0))
        }
    }
}

fn log_events_last_cwd(log: &SessionLog) -> Option<PathBuf> {
    log.events.iter().rev().find_map(|e| {
        if e.kind == "tool_result" {
            e.get_str("cwd")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        } else {
            None
        }
    })
}

fn last_model_in_log(log: &SessionLog) -> Option<String> {
    for ev in log.events.iter().rev() {
        match ev.kind.as_str() {
            "session" => return ev.get_str("model").map(|s| s.to_string()),
            "model_switch" => {
                return ev
                    .get_str("model")
                    .or_else(|| ev.get_str("to"))
                    .map(|s| s.to_string())
            }
            _ => {}
        }
    }
    None
}

fn push_user_echo(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>, text: &str) {
    for (i, line) in text.split('\n').enumerate() {
        let prefix = if i == 0 { "> " } else { "  " };
        push_lines(terminal, &format!("{prefix}{line}"));
    }
}

fn one_line(s: &str, max_chars: usize) -> String {
    let flat: String = s
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let mut out: String = flat.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// Insert wrapped lines above the inline viewport (preserving terminal scrollback).
fn push_lines(terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>, text: &str) {
    let width = terminal
        .size()
        .map(|s| s.width as usize)
        .unwrap_or(80)
        .max(4);
    let wrapped = wrap_text(text, width);
    if wrapped.is_empty() {
        return;
    }
    let height = wrapped.len().min(u16::MAX as usize) as u16;
    let _ = terminal.insert_before(height, |buf: &mut Buffer| {
        let style = Style::default();
        for (i, line) in wrapped.iter().enumerate().take(height as usize) {
            buf.set_string(0, i as u16, line, style);
        }
    });
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for ch in raw_line.chars() {
            let cw = ch.width().unwrap_or(0);
            if cur_w + cw > width && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            cur.push(ch);
            cur_w += cw;
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

fn truncate_width(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if w + cw > width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> UiState {
        UiState {
            input: Vec::new(),
            cursor: 0,
            running: false,
            quit: false,
            pending_quit: false,
            status: String::new(),
            stats: StatsSnapshot::default(),
            model: "mock/mock".into(),
            context_limit: 64000,
            shared_tmp: PathBuf::new(),
            concurrency: 1,
            spinner: 0,
            assistant_buf: String::new(),
            assistant_text: String::new(),
            last_streamed: None,
            input_history: vec!["first".into(), "second".into()],
            history_pos: None,
            history_draft: String::new(),
        }
    }

    #[test]
    fn input_history_recall_and_draft_restore() {
        let mut state = test_state();
        state.input = "draft".chars().collect();
        state.cursor = state.input.len();
        history_up(&mut state);
        assert_eq!(state.input.iter().collect::<String>(), "second");
        history_up(&mut state);
        assert_eq!(state.input.iter().collect::<String>(), "first");
        history_up(&mut state);
        assert_eq!(state.input.iter().collect::<String>(), "first");
        history_down(&mut state);
        assert_eq!(state.input.iter().collect::<String>(), "second");
        history_down(&mut state);
        assert_eq!(state.input.iter().collect::<String>(), "draft");
        assert!(state.history_pos.is_none());
    }
}
