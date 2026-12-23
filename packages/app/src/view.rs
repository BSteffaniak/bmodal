//! Drawing. Pure functions of [`App`], except that they note what was drawn
//! where (`hits`) and how many rows fit (each cursor's `height`).

use std::fmt::Write as _;

use bmodal_client::format::{ago, datetime, log_time, now, span};
use bmodal_client::logs::LogSource;
use bmodal_client::models::{AppState, CallOutcome, Deployment, Failure, FunctionStats};
use bmodal_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};

use crate::keymap::{Action, Scope};
use crate::logs_view::LogView;
use crate::panes::{LayoutRow, PaneId};
use crate::state::{App, Hit, Load, Modal, Tab};
use crate::ui;

mod assistant;
pub mod panes;

/// The smallest terminal worth drawing in.
const MIN: (u16, u16) = (60, 12);

/// Draw everything.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>) {
    app.hits.clear();
    let full = cx.clip();
    let theme = app.theme;
    ui::fill(cx, full, theme.base());
    if full.width < MIN.0 || full.height < MIN.1 {
        let text = format!("bmodal needs at least {}×{}", MIN.0, MIN.1);
        ui::put_str(cx, full.x, full.y, full.width, &text, theme.muted());
        return;
    }
    header(app, cx, ui::row(full, 0));
    let body = Rect::new(full.x, full.y + 1, full.width, full.height - 3);
    panes::render(app, cx, body);
    status(app, cx, ui::row(full, full.height - 2));
    hints(app, cx, ui::row(full, full.height - 1));
    modal(app, cx, body);
}

fn header(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    ui::fill(cx, area, theme.raised());
    let bg = color(theme.raised);
    ui::put(
        cx,
        area.x + 1,
        area.y,
        8,
        &theme.gradient_text("bmodal", Style::new().bg(bg).add_modifier(Modifier::BOLD)),
    );
    let mut x = area.x + 9;
    for (tab, name, action) in Tab::ALL {
        let key = app.keymap.key(action).unwrap_or_default();
        let text = format!(" {key} {name} ");
        let style = if tab == app.tab {
            theme.selected()
        } else {
            theme.muted().bg(bg)
        };
        let width = ui::width_of(&text);
        ui::put_str(cx, x, area.y, width, &text, style);
        app.hits
            .push((Rect::new(x, area.y, width, 1), Hit::Run(action)));
        x += width + 1;
    }

    let mut spans = Vec::new();
    if app.target.read_only {
        spans.push(ui::badge("read-only", theme.badge(Tone::Info)));
        spans.push(Span::styled(" ", Style::new().bg(bg)));
    }
    let tone = if app.is_protected() {
        Tone::Warning
    } else {
        Tone::Success
    };
    if let Some(workspace) = &app.workspace {
        spans.push(Span::styled(format!("{workspace} "), theme.muted().bg(bg)));
    }
    spans.push(ui::badge(app.env_name(), theme.badge(tone)));
    let line = Line::from_spans(spans);
    let width = ui::line_width(&line);
    // The tabs matter more than a long workspace name.
    if x + width < area.right() {
        let at = area.right() - width - 1;
        ui::put(cx, at, area.y, width, &line);
        app.hits
            .push((Rect::new(at, area.y, width, 1), Hit::Run(Action::Env)));
    }
}

/// The bar above the hints: a passing message, the filter, or a summary.
fn status(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = color(theme.bg);
    let (x, width) = (area.x + 1, area.width - 2);
    if let Some((text, tone, _)) = &app.toast {
        let line = Line::from_spans(vec![
            Span::styled("▎ ", theme.tone_text(*tone).bg(bg)),
            Span::styled(text.clone(), theme.text().bg(bg)),
        ]);
        return ui::put(cx, x, area.y, width, &line);
    }
    let field = match (app.pane, &app.log) {
        (PaneId::Log, Some(log)) => Some(&log.filter),
        (PaneId::Traceback | PaneId::Assistant, _) => None,
        _ => Some(&app.screen().filter),
    };
    if let Some(field) = field.filter(|f| app.filtering || !f.is_empty()) {
        let mut spans = vec![Span::styled("filter ", theme.accent().bg(bg))];
        spans.extend(field_spans(field, app.filtering, &theme, bg));
        return ui::put(cx, x, area.y, width, &Line::from_spans(spans));
    }
    ui::put_str(cx, x, area.y, width, &summary(app), theme.muted().bg(bg));
}

fn field_spans(
    field: &crate::field::TextField,
    active: bool,
    theme: &Theme,
    bg: Color,
) -> Vec<Span> {
    if !active {
        return vec![Span::styled(field.value().to_owned(), theme.text().bg(bg))];
    }
    let (before, after) = field.split_at_cursor();
    let mut spans = vec![
        Span::styled(before, theme.text().bg(bg)),
        Span::styled("▏", theme.accent().bg(bg)),
    ];
    spans.push(if field.is_empty() {
        Span::styled(field.placeholder.clone(), theme.muted().bg(bg))
    } else {
        Span::styled(after, theme.text().bg(bg))
    });
    spans
}

fn summary(app: &App) -> String {
    match (app.pane, &app.log) {
        (PaneId::Log, Some(log)) => {
            let (shown, all) = log.counts();
            let lines = if shown == all {
                format!("{all} lines")
            } else {
                format!("{shown} of {all} lines")
            };
            let source = log.source.map_or("all sources", LogSource::label);
            return format!("{lines} · {source}");
        }
        (PaneId::Traceback, _) => return String::new(),
        _ => {}
    }
    match app.tab {
        Tab::Apps => {
            let apps = app.apps.data.iter().flatten();
            let containers: i32 = apps.clone().map(|a| a.containers).sum();
            format!(
                "{} apps · {containers} containers · calls over {}",
                apps.count(),
                app.window
            )
        }
        Tab::Failures => {
            let sweep = &app.sweep;
            let functions = sweep.functions.len();
            let mut text = format!("{functions} failing functions over {}", app.window);
            if sweep.running {
                let (done, all) = sweep.progress;
                let _ = write!(text, " · checking apps, {done} of {all}");
            }
            if let Some(error) = sweep.error.as_ref().filter(|_| functions > 0) {
                let _ = write!(text, " · not up to date: {error}");
            }
            if let Some(first) = sweep.errors.first() {
                let count = sweep.errors.len();
                let _ = write!(text, " · {count} apps not read ({first})");
            }
            text
        }
        Tab::Containers => format!(
            "{} containers",
            app.containers.data.as_ref().map_or(0, Vec::len)
        ),
    }
}

/// The actions worth a hint while something is on top.
const fn modal_hints(modal: &Modal) -> &'static [Action] {
    use Action as A;
    match modal {
        Modal::Confirm {
            expected: Some(_), ..
        } => &[A::InputSubmit, A::InputCancel],
        Modal::Confirm { .. } => &[A::Yes, A::No],
        Modal::Envs(_) | Modal::Layout(_) | Modal::Models(_) => &[A::Open, A::Back],
        Modal::Chats(_) => &[A::Open, A::DeleteChat, A::Back],
        Modal::Help(_) => &[A::Back, A::Down, A::PageDown],
    }
}

/// The actions worth a hint now, most useful first.
const fn hinted(app: &App) -> &'static [Action] {
    use Action as A;
    if let Some(modal) = &app.modal {
        return modal_hints(modal);
    }
    if app.filtering {
        return &[A::InputSubmit, A::InputCancel];
    }
    pane_hints(app.pane)
}

/// The actions worth a hint in a pane.
const fn pane_hints(pane: PaneId) -> &'static [Action] {
    use Action as A;
    match pane {
        PaneId::Apps => &[
            A::Open,
            A::AppLogs,
            A::Filter,
            A::Window,
            A::Env,
            A::Assistant,
            A::StopApp,
            A::NextPane,
            A::PaneLayout,
            A::Help,
            A::Quit,
        ],
        PaneId::Functions => &[
            A::Back,
            A::AppLogs,
            A::Copy,
            A::Window,
            A::NextPane,
            A::PaneMaximize,
            A::Help,
        ],
        PaneId::Deployments => &[
            A::Back,
            A::RollBack,
            A::Copy,
            A::NextPane,
            A::PaneMaximize,
            A::Help,
        ],
        PaneId::Failures => &[
            A::Open,
            A::FailureLogs,
            A::Filter,
            A::Window,
            A::Refresh,
            A::Env,
            A::Assistant,
            A::NextPane,
            A::PaneLayout,
            A::Help,
            A::Quit,
        ],
        PaneId::Calls => &[
            A::Back,
            A::Open,
            A::FailureLogs,
            A::Copy,
            A::NextPane,
            A::PaneMaximize,
            A::Help,
        ],
        PaneId::Containers => &[
            A::ContainerLogs,
            A::Filter,
            A::StopContainer,
            A::Copy,
            A::Env,
            A::Assistant,
            A::NextPane,
            A::Help,
            A::Quit,
        ],
        PaneId::Traceback => &[
            A::Back,
            A::FailureLogs,
            A::Copy,
            A::Assistant,
            A::Browse,
            A::PaneMaximize,
            A::Help,
        ],
        PaneId::Log => &[
            A::Back,
            A::PaneMaximize,
            A::Filter,
            A::PreviousError,
            A::NextError,
            A::Source,
            A::Follow,
            A::Timestamps,
            A::Assistant,
            A::Help,
        ],
        PaneId::Assistant => &[
            A::AssistantSend,
            A::AssistantLeave,
            A::AssistantNew,
            A::AssistantChats,
            A::AssistantModel,
            A::AssistantThinking,
            A::AssistantClose,
            A::NextPane,
        ],
    }
}

fn hints(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let bound: Vec<(Action, String)> = if app.pending.is_empty() {
        hinted(app)
            .iter()
            .filter_map(|a| app.keymap.key(*a).map(|key| (*a, key.to_owned())))
            .collect()
    } else {
        // Halfway through a longer binding: what can come next.
        let following = app.keymap.following(&app.pending, app.scopes());
        following.into_iter().map(|(k, a)| (a, k)).collect()
    };
    let labels: Vec<(&str, &str)> = bound.iter().map(|(a, k)| (k.as_str(), a.hint())).collect();
    let theme = app.theme;
    let rects = ui::key_hints(cx, area, &labels, &theme, color(theme.bg));
    for ((action, _), rect) in bound.iter().zip(rects) {
        app.hits.push((rect, Hit::Run(*action)));
    }
}

/// A cell: its text, width (`0`: whatever is left) and style.
type Cell = (String, u16, Style);

/// Draw cells side by side; numbers and times are padded by the caller.
fn cells(cx: &mut PaintCx<'_, '_>, area: Rect, bg: Color, cells: &[Cell]) {
    let fixed: u16 = cells.iter().map(|c| c.1).sum();
    let gaps = u16::try_from(cells.len().saturating_sub(1)).unwrap_or(0);
    let rest = area.width.saturating_sub(fixed + gaps);
    let mut x = area.x;
    for (text, width, style) in cells {
        let width = if *width == 0 { rest } else { *width };
        let width = width.min(area.right().saturating_sub(x));
        let text = ui::ellipsize(text, usize::from(width));
        ui::put_str(cx, x, area.y, width, &text, style.bg(bg));
        x += width + 1;
    }
}

const fn row_bg(theme: &Theme, selected: bool, focused: bool) -> Color {
    match (selected, focused) {
        (true, true) => color(theme.selection),
        (true, false) => color(theme.raised),
        _ => color(theme.surface),
    }
}

/// A count, loud when it is bad news.
const fn bad(theme: &Theme, count: u64) -> Style {
    if count > 0 {
        theme.tone_text(Tone::Error)
    } else {
        theme.muted()
    }
}

/// The screen's column names, and its rows.
fn main_rows(app: &App) -> (Vec<Cell>, Vec<Vec<Cell>>) {
    let theme = app.theme;
    let now = now();
    match app.tab {
        Tab::Apps => (
            header_cells(
                &theme,
                &[("", 1), ("APP", 0), ("RUNNING", 7), ("CREATED", 8)],
            ),
            app.shown_apps()
                .iter()
                .map(|a| {
                    let (glyph, tone) = app_mark(a.state);
                    let running = if a.containers > 0 {
                        theme.tone_text(Tone::Info)
                    } else {
                        theme.muted()
                    };
                    vec![
                        (glyph.to_owned(), 1, theme.tone_text(tone)),
                        (a.name.clone(), 0, theme.text()),
                        (format!("{:>7}", a.containers), 7, running),
                        (format!("{:>8}", ago(a.created_at, now)), 8, theme.muted()),
                    ]
                })
                .collect(),
        ),
        Tab::Failures => (
            header_cells(
                &theme,
                &[
                    ("FUNCTION", 0),
                    ("APP", 16),
                    (" FAILED", 7),
                    ("  CALLS", 7),
                    (" CRASH", 6),
                ],
            ),
            app.shown_functions()
                .iter()
                .map(|f| {
                    let errors = f.container_errors;
                    vec![
                        (f.function.clone(), 0, theme.text()),
                        (f.app.clone(), 16, theme.muted()),
                        (format!("{:>7}", f.failed), 7, bad(&theme, f.failed)),
                        (format!("{:>7}", f.calls), 7, theme.muted()),
                        (format!("{errors:>6}"), 6, bad(&theme, errors)),
                    ]
                })
                .collect(),
        ),
        Tab::Containers => (
            header_cells(&theme, &[("CONTAINER", 30), ("APP", 0), ("     UP", 7)]),
            app.shown_containers()
                .iter()
                .map(|c| {
                    let (up, style) = if c.started_at > 0.0 {
                        (span(now - c.started_at), theme.muted())
                    } else {
                        ("pending".to_owned(), theme.tone_text(Tone::Warning))
                    };
                    vec![
                        (c.id.clone(), 30, theme.muted()),
                        (c.app.clone(), 0, theme.text()),
                        (format!("{up:>7}"), 7, style),
                    ]
                })
                .collect(),
        ),
    }
}

/// Why there are no rows.
fn no_rows(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let filtered = !app.screen().filter.is_empty();
    let (loading, error, empty) = match app.tab {
        Tab::Containers => (
            app.containers.loading,
            &app.containers.error,
            "Nothing is running",
        ),
        Tab::Apps => (app.apps.loading, &app.apps.error, "No apps"),
        Tab::Failures => (app.sweep.running, &app.sweep.error, "Nothing failed"),
    };
    // Without an environment nothing else could load.
    let waiting = app.target.environment.is_none();
    let error = app
        .environments
        .error
        .as_ref()
        .filter(|_| waiting)
        .or(error.as_ref());
    let loading = loading || (waiting && error.is_none());
    let empty = if filtered {
        "Nothing matches the filter"
    } else {
        empty
    };
    placeholder(app, cx, area, loading, error, empty);
}

/// The screen's own list.
fn main_list(app: &mut App, cx: &mut PaintCx<'_, '_>, pane: PaneId, area: Rect) {
    let theme = app.theme;
    let (head, rows) = main_rows(app);
    if rows.is_empty() {
        return no_rows(app, cx, area);
    }
    cells(cx, ui::row(area, 0), color(theme.surface), &head);
    let below = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    list(app, cx, pane, below, &rows);
}

/// Rows that can be selected, scrolled to show the one that is.
fn list(app: &mut App, cx: &mut PaintCx<'_, '_>, pane: PaneId, area: Rect, rows: &[Vec<Cell>]) {
    let theme = app.theme;
    let focused = app.pane == pane;
    let cursor = app.cursor_mut(pane);
    cursor.height = usize::from(area.height);
    cursor.reveal(cursor.selected, rows.len());
    let cursor = *cursor;
    let visible = rows.iter().enumerate().skip(cursor.top);
    for (y, (i, row)) in (0..area.height).zip(visible) {
        let line = ui::row(area, y);
        let bg = row_bg(&theme, i == cursor.selected, focused);
        ui::fill(cx, line, Style::new().bg(bg));
        cells(cx, line, bg, row);
        app.hits.push((line, Hit::Row(pane, i)));
    }
}

fn header_cells(theme: &Theme, names: &[(&str, u16)]) -> Vec<Cell> {
    names
        .iter()
        .map(|(name, width)| ((*name).to_owned(), *width, theme.muted()))
        .collect()
}

const fn app_mark(state: AppState) -> (&'static str, Tone) {
    match state {
        AppState::Deployed => ("●", Tone::Success),
        AppState::Ephemeral | AppState::Detached => ("●", Tone::Info),
        AppState::Initializing => ("◌", Tone::Special),
        AppState::Stopping => ("◌", Tone::Warning),
        AppState::Stopped | AppState::Disabled | AppState::Unknown => ("○", Tone::Muted),
    }
}

/// A centered loading, error or empty message.
fn placeholder(
    app: &App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    loading: bool,
    error: Option<&String>,
    empty: &str,
) {
    let theme = &app.theme;
    let bg = color(theme.surface);
    let mut lines: Vec<(String, Style)> = Vec::new();
    if loading {
        lines.push((
            format!("{} Loading…", ui::spinner(app.tick)),
            theme.accent(),
        ));
    } else if let Some(error) = error {
        let width = usize::from(area.width.saturating_sub(4));
        for line in ui::wrap(error, width) {
            lines.push((line, theme.tone_text(Tone::Error)));
        }
        if let Some(key) = app.keymap.key(Action::Refresh) {
            lines.push((format!("{key} tries again"), theme.muted()));
        }
    } else {
        lines.push((empty.to_owned(), theme.muted()));
    }
    let height = u16::try_from(lines.len()).unwrap_or(area.height);
    let top = area.y + area.height.saturating_sub(height) / 2;
    for (y, (text, style)) in (top..area.bottom()).zip(lines) {
        let r = ui::center(Rect::new(area.x, y, area.width, 1), ui::width_of(&text), 1);
        ui::put_str(cx, r.x, y, r.width, &text, style.bg(bg));
    }
}

/// Whether a list is loading, and why it could not be.
fn list_state<T>(load: &Load<T>) -> (bool, Option<String>) {
    (load.loading, load.error.clone())
}

/// A detail list: column names, then its rows, or why there are none.
fn detail_list(
    app: &mut App,
    cx: &mut PaintCx<'_, '_>,
    pane: PaneId,
    area: Rect,
    columns: &[(&str, u16)],
    rows: &[Vec<Cell>],
    state: Option<(bool, Option<String>)>,
) {
    if rows.is_empty() {
        // Nothing selected, so nothing to say.
        if let Some((loading, error)) = state {
            placeholder(app, cx, area, loading, error.as_ref(), "None");
        }
        return;
    }
    let theme = app.theme;
    let head = header_cells(&theme, columns);
    cells(cx, ui::row(area, 0), color(theme.surface), &head);
    let below = Rect::new(area.x, area.y + 1, area.width, area.height - 1);
    list(app, cx, pane, below, rows);
}

fn functions(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let columns = [
        ("FUNCTION", 0),
        ("  CALLS", 7),
        (" FAILED", 7),
        (" CONTS", 6),
        (" CRASH", 6),
    ];
    let row = |f: &FunctionStats| {
        let errors = f.container_errors;
        vec![
            (f.function.clone(), 0, theme.text()),
            (format!("{:>7}", f.calls), 7, theme.muted()),
            (format!("{:>7}", f.failed), 7, bad(&theme, f.failed)),
            (format!("{:>6}", f.containers), 6, theme.muted()),
            (format!("{errors:>6}"), 6, bad(&theme, errors)),
        ]
    };
    let rows: Vec<_> = app.functions().iter().map(row).collect();
    let state = app.detail.as_ref().map(|d| list_state(&d.functions));
    detail_list(app, cx, PaneId::Functions, area, &columns, &rows, state);
}

fn deployments(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let columns = [("DEPLOYED", 8), ("WHEN", 19), ("COMMIT", 11), ("BY", 0)];
    let offset = app.offset;
    let row = |d: &Deployment| {
        let commit = d.commit.as_deref().unwrap_or_default();
        let mut commit: String = commit.chars().take(10).collect();
        if d.dirty {
            commit.push('*');
        }
        let by = d.rolled_back_to.map_or_else(
            || d.deployed_by.clone(),
            |v| format!("{} (rollback to v{v})", d.deployed_by),
        );
        vec![
            (format!("v{}", d.version), 8, theme.text()),
            (datetime(d.deployed_at, offset), 19, theme.muted()),
            (commit, 11, theme.muted()),
            (by, 0, theme.muted()),
        ]
    };
    let rows: Vec<_> = app.deployments().iter().map(row).collect();
    let state = app.detail.as_ref().map(|d| list_state(&d.deployments));
    detail_list(app, cx, PaneId::Deployments, area, &columns, &rows, state);
}

const fn outcome_tone(outcome: CallOutcome) -> Tone {
    match outcome {
        CallOutcome::Succeeded => Tone::Success,
        CallOutcome::Failed => Tone::Error,
        CallOutcome::TimedOut | CallOutcome::Canceled => Tone::Warning,
        CallOutcome::Running => Tone::Info,
    }
}

/// The selected function's failed calls.
fn calls(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let (Some(function), Some((_, load))) = (app.selected_function(), &app.calls) else {
        return;
    };
    let Some(report) = &load.data else {
        return placeholder(app, cx, area, load.loading, load.error.as_ref(), "");
    };
    let now = now();
    let row = |failure: &Failure| {
        let call = &failure.call;
        let when = format!("{:>8}", ago(call.finished_at, now));
        let tone = theme.tone_text(outcome_tone(call.outcome));
        vec![
            (when, 8, theme.muted()),
            (call.outcome.label().to_owned(), 9, tone),
            (failure.error.clone(), 0, theme.text()),
        ]
    };
    let rows: Vec<Vec<Cell>> = report.failures.iter().map(row).collect();
    let found = u64::try_from(rows.len()).unwrap_or(u64::MAX);
    let note = if function.failed == 0 {
        format!(
            "No failed calls, but {} containers ended with an error. Its log may say why.",
            function.container_errors
        )
    } else if found >= function.failed {
        String::new()
    } else if report.truncated {
        format!("The newest {found} of {} failed calls.", function.failed)
    } else {
        format!(
            "{} more failed without a traceback in their logs (killed, or out of time).",
            function.failed - found
        )
    };
    let mut note = ui::wrap(&note, usize::from(area.width));
    note.retain(|line| !line.is_empty());
    // The note keeps its place at the bottom while the calls scroll.
    let below = u16::try_from(note.len()).unwrap_or(0).min(area.height);
    let above = area.height - below;
    list(
        app,
        cx,
        PaneId::Calls,
        Rect::new(area.x, area.y, area.width, above),
        &rows,
    );
    let style = theme.muted().bg(color(theme.surface));
    for (y, line) in (area.y + above..area.bottom()).zip(note) {
        ui::put_str(cx, area.x, y, area.width, &line, style);
    }
}

/// A failed call's traceback.
fn traceback(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let surface = color(theme.surface);
    let offset = app.offset;
    let Some(failure) = app.traceback.as_ref().map(|t| &t.failure) else {
        return;
    };
    let call = &failure.call;
    let took = if call.started_at > 0.0 && call.finished_at > 0.0 {
        format!(" after {}", span(call.finished_at - call.started_at))
    } else {
        String::new()
    };
    let mut lines = vec![
        (
            format!(
                "{} {}{took}, {} of {} inputs",
                datetime(call.finished_at, offset),
                call.outcome.label(),
                call.failed_inputs,
                call.inputs
            ),
            theme.tone_text(outcome_tone(call.outcome)),
        ),
        (format!("{}  {}", call.id, call.container_id), theme.muted()),
        (String::new(), theme.text()),
    ];
    let width = usize::from(area.width);
    for text in &failure.traceback {
        let style = if *text == failure.error {
            theme.tone_text(Tone::Error).add_modifier(Modifier::BOLD)
        } else if text.trim_start().starts_with("File ") {
            theme.accent()
        } else {
            theme.text()
        };
        lines.extend(ui::wrap_code(text, width).into_iter().map(|l| (l, style)));
    }
    // `selected` is the first line shown; stop at a full last page.
    let cursor = app.cursor_mut(PaneId::Traceback);
    cursor.height = usize::from(area.height);
    cursor.selected = cursor
        .selected
        .min(lines.len().saturating_sub(cursor.height));
    let visible = lines.iter().skip(cursor.selected);
    for (y, (text, style)) in (area.y..area.bottom()).zip(visible) {
        ui::put_str(cx, area.x, y, area.width, text, style.bg(surface));
    }
}

/// What the open log is doing.
const fn log_state(log: &LogView) -> (&'static str, Tone) {
    if log.loading {
        ("loading", Tone::Muted)
    } else if log.error.is_some() {
        ("stopped", Tone::Error)
    } else if !log.live {
        ("finished", Tone::Muted)
    } else if log.follow {
        ("following", Tone::Success)
    } else {
        ("live, paused", Tone::Warning)
    }
}

fn log(app: &mut App, cx: &mut PaintCx<'_, '_>, mut area: Rect) {
    let theme = app.theme;
    let surface = color(theme.surface);
    let focused = app.pane == PaneId::Log;
    let Some(log) = &mut app.log else {
        return;
    };
    let empty = log.counts().0 == 0;
    if let Some(error) = log.error.as_ref().filter(|_| !empty && area.height > 1) {
        // Keep the lines that did arrive.
        area.height -= 1;
        let style = theme.tone_text(Tone::Error).bg(surface);
        ui::put_str(cx, area.x, area.bottom(), area.width, error, style);
    }
    log.height = usize::from(area.height);
    log.settle();
    let Some(log) = &app.log else {
        return;
    };
    if empty {
        let text = if log.counts().1 > 0 {
            "Nothing matches the filter"
        } else if log.live {
            "Nothing logged in the last 30 days; waiting for more"
        } else {
            "Nothing logged in the last 30 days"
        };
        return placeholder(app, cx, area, log.loading, log.error.as_ref(), text);
    }
    for (y, i) in (area.y..area.bottom()).zip(log.top..) {
        let Some(line) = log.line(i) else {
            break;
        };
        let bg = row_bg(&theme, i == log.selected, focused);
        let row = Rect::new(area.x, y, area.width, 1);
        ui::fill(cx, row, Style::new().bg(bg));
        let mut spans = Vec::new();
        if log.timestamps {
            let time = log_time(line.time, app.offset);
            spans.push(Span::styled(format!("{time} "), theme.muted().bg(bg)));
        }
        let style = match line.source {
            LogSource::Stdout => theme.text(),
            LogSource::Stderr => theme.tone_text(Tone::Warning),
            LogSource::System => theme.tone_text(Tone::Special),
        };
        let text: String = line.text.chars().skip(log.left).collect();
        spans.push(Span::styled(text, style.bg(bg)));
        ui::put(cx, area.x, y, area.width, &Line::from_spans(spans));
        app.hits.push((row, Hit::Row(PaneId::Log, i)));
    }
}

fn modal(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    match app.modal {
        Some(Modal::Help(_)) => help(app, cx, area),
        Some(Modal::Envs(_)) => envs(app, cx, area),
        Some(Modal::Layout(_)) => layout_menu(app, cx, area),
        Some(Modal::Models(_)) => menu(app, cx, area, "Model", &assistant::models(app)),
        Some(Modal::Chats(_)) => menu(app, cx, area, "Conversations", &assistant::chats(app)),
        Some(Modal::Confirm { .. }) => confirm(app, cx, area),
        None => {}
    }
}

fn help(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = color(theme.overlay);
    let mut lines: Vec<Line> = Vec::new();
    let list = app.keymap.list();
    for scope in Scope::ALL {
        if !lines.is_empty() {
            lines.push(Line::from_spans(Vec::new()));
        }
        lines.push(Line::from_spans(vec![Span::styled(
            scope.name().to_uppercase(),
            theme.title().bg(bg),
        )]));
        for (action, keys) in list.iter().filter(|(a, _)| a.scope() == scope) {
            lines.push(Line::from_spans(vec![
                Span::styled(ui::pad(keys, 22), theme.text().bg(bg)),
                Span::styled(action.help(), theme.muted().bg(bg)),
            ]));
        }
    }
    let rect = ui::center(area, 76, area.height);
    let heading = Line::from_spans(vec![Span::styled("Keys", theme.title().bg(bg))]);
    let inner = ui::panel(cx, rect, &theme, Some(&heading), true, bg);
    let Some(Modal::Help(cursor)) = &mut app.modal else {
        return;
    };
    cursor.height = usize::from(inner.height);
    cursor.selected = cursor
        .selected
        .min(lines.len().saturating_sub(cursor.height));
    let visible = lines.iter().skip(cursor.selected);
    for (y, line) in (inner.y..inner.bottom()).zip(visible) {
        ui::put(cx, inner.x, y, inner.width, line);
    }
}

fn envs(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let current = app.env_name();
    let names = app.env_choices().into_iter();
    let rows: Vec<(bool, String)> = names.map(|n| (n == current, n)).collect();
    if rows.is_empty() {
        let error = app.environments.error.clone();
        let text = error.unwrap_or_else(|| "Loading…".to_owned());
        return menu(app, cx, area, "Environment", &[(false, text)]);
    }
    menu(app, cx, area, "Environment", &rows);
}

fn layout_menu(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let rows = app.layout_rows().into_iter();
    let rows: Vec<(bool, String)> = rows
        .map(|row| match row {
            LayoutRow::Pane(pane) => (app.pane_open(pane), pane.name().to_owned()),
            LayoutRow::Reset => (false, "Put every pane back".to_owned()),
        })
        .collect();
    menu(app, cx, area, "Layout", &rows);
}

/// A list to choose from; marked rows have a dot.
fn menu(
    app: &mut App,
    cx: &mut PaintCx<'_, '_>,
    area: Rect,
    title: &'static str,
    rows: &[(bool, String)],
) {
    let theme = app.theme;
    let bg = color(theme.overlay);
    let height = u16::try_from(rows.len()).unwrap_or(u16::MAX);
    let widest = rows.iter().map(|(_, text)| ui::width_of(text)).max();
    let width = widest.unwrap_or(0).saturating_add(6).clamp(44, 76);
    let rect = ui::center(area, width, height.saturating_add(2));
    let heading = Line::from_spans(vec![Span::styled(title, theme.title().bg(bg))]);
    let inner = ui::panel(cx, rect, &theme, Some(&heading), true, bg);
    let Some(
        Modal::Envs(cursor) | Modal::Layout(cursor) | Modal::Models(cursor) | Modal::Chats(cursor),
    ) = &mut app.modal
    else {
        return;
    };
    cursor.height = usize::from(inner.height);
    cursor.reveal(cursor.selected, rows.len());
    let cursor = *cursor;
    let visible = rows.iter().enumerate().skip(cursor.top);
    for (y, (i, (marked, text))) in (inner.y..inner.bottom()).zip(visible) {
        let row = Rect::new(inner.x, y, inner.width, 1);
        let bg = if i == cursor.selected {
            color(theme.selection)
        } else {
            bg
        };
        ui::fill(cx, row, Style::new().bg(bg));
        let mark = if *marked { "● " } else { "  " };
        let line = Line::from_spans(vec![
            Span::styled(mark, theme.accent().bg(bg)),
            Span::styled(text.clone(), theme.text().bg(bg)),
        ]);
        ui::put(cx, row.x, y, row.width, &line);
        app.hits.push((row, Hit::Menu(i)));
    }
}

fn confirm(app: &App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = color(theme.overlay);
    let Some(Modal::Confirm {
        write,
        expected,
        typed,
        answer,
    }) = &app.modal
    else {
        return;
    };
    let width = 64.min(area.width);
    let text_width = usize::from(width.saturating_sub(4));
    let bold = theme.text().bg(bg).add_modifier(Modifier::BOLD);
    let plain = |text: String, style: Style| Line::from_spans(vec![Span::styled(text, style)]);
    let mut lines: Vec<Line> = ui::wrap(&write.question(), text_width)
        .into_iter()
        .map(|l| plain(l, bold))
        .collect();
    let who = if answer.is_some() {
        "The assistant asks: "
    } else {
        ""
    };
    let details = format!("{who}{} in {}", write.id(), app.env_name());
    lines.push(plain(details, theme.muted().bg(bg)));
    lines.push(plain(String::new(), bold));
    for line in ui::wrap(write.consequence(), text_width) {
        lines.push(plain(line, theme.text().bg(bg)));
    }
    if let Some(name) = expected {
        lines.push(plain(String::new(), bold));
        let ask = format!("Type {name} to confirm: ");
        let mut spans = vec![Span::styled(ask, theme.tone_text(Tone::Warning).bg(bg))];
        spans.extend(field_spans(typed, true, &theme, bg));
        lines.push(Line::from_spans(spans));
    }
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let rect = ui::center(area, width, height.saturating_add(2));
    let inner = ui::panel(cx, rect, &theme, None, true, bg);
    for (y, line) in (inner.y..inner.bottom()).zip(&lines) {
        ui::put(cx, inner.x, y, inner.width, line);
    }
}
