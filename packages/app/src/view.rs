//! Drawing. Pure functions of [`App`], except that they note what was drawn
//! where (`hits`) and how many rows fit (each cursor's `height`).

use std::fmt::Write as _;

use bmodal_client::format::{ago, datetime, log_time, now, span};
use bmodal_client::logs::LogSource;
use bmodal_client::models::{AppState, CallOutcome, Deployment, FunctionStats};
use bmodal_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Color, Modifier, Style};
use bmux_tui::text::{Line, Span};

use crate::keymap::{Action, Scope};
use crate::state::{App, DetailRow, Hit, Load, Modal, Page, Pane, Tab};
use crate::ui;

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
    match app.pages.last() {
        Some(Page::Logs(_)) => log(app, cx, body),
        Some(Page::Failure { .. }) => failure(app, cx, body),
        None => screen(app, cx, body),
    }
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
    let field = match app.pages.last() {
        Some(Page::Logs(log)) => Some(&log.filter),
        Some(Page::Failure { .. }) => None,
        None => Some(&app.screen().filter),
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
    match app.pages.last() {
        Some(Page::Logs(log)) => {
            let (shown, all) = log.counts();
            let lines = if shown == all {
                format!("{all} lines")
            } else {
                format!("{shown} of {all} lines")
            };
            let source = log.source.map_or("all sources", LogSource::label);
            return format!("{lines} · {source}");
        }
        Some(Page::Failure { .. }) => return String::new(),
        None => {}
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

/// The actions worth a hint now, most useful first.
fn hinted(app: &App) -> &'static [Action] {
    use Action as A;
    match &app.modal {
        Some(Modal::Confirm {
            expected: Some(_), ..
        }) => return &[A::InputSubmit, A::InputCancel],
        Some(Modal::Confirm { .. }) => return &[A::Yes, A::No],
        Some(Modal::Envs(_)) => return &[A::Open, A::Back],
        Some(Modal::Help(_)) => return &[A::Back, A::Down, A::PageDown],
        None => {}
    }
    if app.filtering {
        return &[A::InputSubmit, A::InputCancel];
    }
    match (app.pages.last(), app.tab, app.pane) {
        (Some(Page::Logs(_)), ..) => &[
            A::Back,
            A::Filter,
            A::PreviousError,
            A::NextError,
            A::Source,
            A::Follow,
            A::Timestamps,
            A::Copy,
            A::Help,
        ],
        (Some(Page::Failure { .. }), ..) => &[A::Back, A::FailureLogs, A::Copy, A::Browse, A::Help],
        (None, Tab::Apps, Pane::Main) => &[
            A::Open,
            A::AppLogs,
            A::Filter,
            A::Window,
            A::Env,
            A::StopApp,
            A::Browse,
            A::Help,
            A::Quit,
        ],
        (None, Tab::Apps, Pane::Detail) => &[
            A::Back,
            A::AppLogs,
            A::RollBack,
            A::Copy,
            A::Window,
            A::Help,
        ],
        (None, Tab::Failures, Pane::Main) => &[
            A::Open,
            A::FailureLogs,
            A::Filter,
            A::Window,
            A::Refresh,
            A::Env,
            A::Help,
            A::Quit,
        ],
        (None, Tab::Failures, Pane::Detail) => {
            &[A::Back, A::Open, A::FailureLogs, A::Copy, A::Help]
        }
        (None, Tab::Containers, _) => &[
            A::ContainerLogs,
            A::Filter,
            A::StopContainer,
            A::Copy,
            A::Env,
            A::Help,
            A::Quit,
        ],
    }
}

fn hints(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let bound: Vec<(Action, String)> = hinted(app)
        .iter()
        .filter_map(|a| app.keymap.key(*a).map(|key| (*a, key.to_owned())))
        .collect();
    let labels: Vec<(&str, &str)> = bound.iter().map(|(a, k)| (k.as_str(), a.hint())).collect();
    let theme = app.theme;
    let rects = ui::key_hints(cx, area, &labels, &theme, color(theme.bg));
    for ((action, _), rect) in bound.iter().zip(rects) {
        app.hits.push((rect, Hit::Run(*action)));
    }
}

/// A list on the left, details of its selection on the right.
fn screen(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    if app.tab == Tab::Containers {
        return main_list(app, cx, area);
    }
    let left = (area.width * 9 / 20).clamp(28, 90);
    main_list(app, cx, Rect::new(area.x, area.y, left, area.height));
    let right = Rect::new(area.x + left, area.y, area.width - left, area.height);
    match app.tab {
        Tab::Apps => app_detail(app, cx, right),
        _ => calls(app, cx, right),
    }
}

fn title(app: &App, text: &str) -> Line {
    let style = app.theme.title().bg(color(app.theme.surface));
    Line::from_spans(vec![Span::styled(text.to_owned(), style)])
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
        Tab::Failures => (
            app.apps.loading || app.sweep.running,
            &app.apps.error,
            "Nothing failed",
        ),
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

fn main_list(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let focused = app.pane == Pane::Main;
    let name = Tab::ALL[app.tab.index()].1;
    let surface = color(theme.surface);
    let inner = ui::panel(cx, area, &theme, Some(&title(app, name)), focused, surface);
    let (head, rows) = main_rows(app);
    if rows.is_empty() {
        return no_rows(app, cx, inner);
    }
    cells(cx, ui::row(inner, 0), surface, &head);
    let cursor = &mut app.screens[app.tab.index()].cursor;
    cursor.height = usize::from(inner.height.saturating_sub(1));
    cursor.reveal(cursor.selected, rows.len());
    let cursor = *cursor;
    let visible = rows.iter().enumerate().skip(cursor.top).take(cursor.height);
    for (y, (i, row)) in (1u16..).zip(visible) {
        let line = ui::row(inner, y);
        let bg = row_bg(&theme, i == cursor.selected, focused);
        ui::fill(cx, line, Style::new().bg(bg));
        cells(cx, line, bg, row);
        app.hits.push((line, Hit::Main(i)));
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

/// A line of the details: cells, and which row it is if it can be selected.
type DetailLine = (Vec<Cell>, Option<usize>);

/// What to say below a list that is loading, failed, or empty.
fn list_state<T>(app: &App, load: &Load<Vec<T>>) -> Option<DetailLine> {
    let theme = app.theme;
    let (text, style) = if let Some(error) = &load.error {
        (error.clone(), theme.tone_text(Tone::Error))
    } else if load.loading {
        let text = format!("{} Loading…", ui::spinner(app.tick));
        (text, theme.accent())
    } else if load.data.as_ref().is_some_and(Vec::is_empty) {
        ("none".to_owned(), theme.muted())
    } else {
        return None;
    };
    Some((vec![(text, 0, style)], None))
}

fn function_lines(app: &App, load: &Load<Vec<FunctionStats>>) -> Vec<DetailLine> {
    let theme = app.theme;
    let columns = [
        ("FUNCTION", 0),
        ("  CALLS", 7),
        (" FAILED", 7),
        (" CONTS", 6),
        (" CRASH", 6),
    ];
    let mut lines = vec![(header_cells(&theme, &columns), None)];
    for (i, row) in app.detail_rows().into_iter().enumerate() {
        let DetailRow::Function(f) = row else {
            continue;
        };
        let errors = f.container_errors;
        lines.push((
            vec![
                (f.function.clone(), 0, theme.text()),
                (format!("{:>7}", f.calls), 7, theme.muted()),
                (format!("{:>7}", f.failed), 7, bad(&theme, f.failed)),
                (format!("{:>6}", f.containers), 6, theme.muted()),
                (format!("{errors:>6}"), 6, bad(&theme, errors)),
            ],
            Some(i),
        ));
    }
    lines.extend(list_state(app, load));
    lines
}

fn deployment_lines(app: &App, load: &Load<Vec<Deployment>>) -> Vec<DetailLine> {
    let theme = app.theme;
    let columns = [("DEPLOYED", 8), ("WHEN", 19), ("COMMIT", 11), ("BY", 0)];
    let mut lines = vec![(header_cells(&theme, &columns), None)];
    for (i, row) in app.detail_rows().into_iter().enumerate() {
        let DetailRow::Deployment(d) = row else {
            continue;
        };
        let commit = d.commit.as_deref().unwrap_or_default();
        let mut commit: String = commit.chars().take(10).collect();
        if d.dirty {
            commit.push('*');
        }
        let by = d.rolled_back_to.map_or_else(
            || d.deployed_by.clone(),
            |v| format!("{} (rollback to v{v})", d.deployed_by),
        );
        lines.push((
            vec![
                (format!("v{}", d.version), 8, theme.text()),
                (datetime(d.deployed_at, app.offset), 19, theme.muted()),
                (commit, 11, theme.muted()),
                (by, 0, theme.muted()),
            ],
            Some(i),
        ));
    }
    lines.extend(list_state(app, load));
    lines
}

fn app_detail(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let surface = color(theme.surface);
    let focused = app.pane == Pane::Detail;
    let (Some(selected), Some(detail)) = (app.selected_app(), &app.detail) else {
        ui::panel(cx, area, &theme, None, focused, surface);
        return;
    };
    let heading = title(app, &selected.name);
    let mut lines: Vec<DetailLine> = vec![
        (
            vec![
                (selected.id.clone(), 26, theme.muted()),
                (
                    selected.state.label().to_owned(),
                    0,
                    theme.tone_text(app_mark(selected.state).1),
                ),
            ],
            None,
        ),
        (Vec::new(), None),
    ];
    lines.extend(function_lines(app, &detail.functions));
    lines.push((Vec::new(), None));
    lines.extend(deployment_lines(app, &detail.deployments));
    let inner = ui::panel(cx, area, &theme, Some(&heading), focused, surface);
    detail_lines(app, cx, inner, &lines);
}

/// Draw detail lines, scrolled to show the selected one.
fn detail_lines(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect, lines: &[DetailLine]) {
    let theme = app.theme;
    let focused = app.pane == Pane::Detail;
    let cursor = &mut app.detail_cursor;
    cursor.height = usize::from(area.height);
    let at = lines.iter().position(|l| l.1 == Some(cursor.selected));
    // The first row brings what is above it into view.
    let line = if cursor.selected == 0 { None } else { at };
    cursor.reveal(line.unwrap_or(0), lines.len());
    let cursor = *cursor;
    let visible = lines.iter().skip(cursor.top).take(cursor.height);
    for (y, (row, index)) in (0u16..).zip(visible) {
        let line = ui::row(area, y);
        let selected = focused && *index == Some(cursor.selected);
        let bg = row_bg(&theme, selected, true);
        ui::fill(cx, line, Style::new().bg(bg));
        cells(cx, line, bg, row);
        if let Some(i) = index {
            app.hits.push((line, Hit::Detail(*i)));
        }
    }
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
    let surface = color(theme.surface);
    let focused = app.pane == Pane::Detail;
    let heading = app
        .selected_function()
        .map(|f| title(app, &format!("{} › {}", f.app, f.function)));
    let inner = ui::panel(cx, area, &theme, heading.as_ref(), focused, surface);
    let (Some(function), Some((_, load))) = (app.selected_function(), &app.calls) else {
        return;
    };
    let Load {
        data: Some(report), ..
    } = load
    else {
        return placeholder(app, cx, inner, load.loading, load.error.as_ref(), "");
    };
    let mut lines: Vec<DetailLine> = Vec::new();
    let now = now();
    for (i, failure) in report.failures.iter().enumerate() {
        let call = &failure.call;
        lines.push((
            vec![
                (
                    format!("{:>8}", ago(call.finished_at, now)),
                    8,
                    theme.muted(),
                ),
                (
                    call.outcome.label().to_owned(),
                    9,
                    theme.tone_text(outcome_tone(call.outcome)),
                ),
                (failure.error.clone(), 0, theme.text()),
            ],
            Some(i),
        ));
    }
    let found = u64::try_from(report.failures.len()).unwrap_or(u64::MAX);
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
    if !lines.is_empty() {
        lines.push((Vec::new(), None));
    }
    for line in ui::wrap(&note, usize::from(inner.width)) {
        lines.push((vec![(line, 0, theme.muted())], None));
    }
    detail_lines(app, cx, inner, &lines);
}

/// A failed call's traceback.
fn failure(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let surface = color(theme.surface);
    let offset = app.offset;
    let Some(Page::Failure {
        failure,
        stats,
        cursor,
    }) = app.pages.last_mut()
    else {
        return;
    };
    let heading = Line::from_spans(vec![Span::styled(
        format!("{} › {}", stats.app, stats.function),
        theme.title().bg(surface),
    )]);
    let inner = ui::panel(cx, area, &theme, Some(&heading), true, surface);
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
    let width = usize::from(inner.width);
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
    cursor.height = usize::from(inner.height);
    cursor.selected = cursor
        .selected
        .min(lines.len().saturating_sub(cursor.height));
    let visible = lines.iter().skip(cursor.selected);
    for (y, (text, style)) in (inner.y..inner.bottom()).zip(visible) {
        ui::put_str(cx, inner.x, y, inner.width, text, style.bg(surface));
    }
}

fn log(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let surface = color(theme.surface);
    let Some(log) = app.log() else {
        return;
    };
    let (state, tone) = if log.loading {
        ("loading", Tone::Muted)
    } else if log.error.is_some() {
        ("stopped", Tone::Error)
    } else if !log.live {
        ("finished", Tone::Muted)
    } else if log.follow {
        ("following", Tone::Success)
    } else {
        ("live, paused", Tone::Warning)
    };
    let heading = Line::from_spans(vec![
        Span::styled(format!("{} ", log.title), theme.title().bg(surface)),
        Span::styled(format!("● {state}"), theme.tone_text(tone).bg(surface)),
    ]);
    let mut inner = ui::panel(cx, area, &theme, Some(&heading), true, surface);
    let empty = log.counts().0 == 0;
    if let Some(error) = log.error.clone().filter(|_| !empty) {
        // Keep the lines that did arrive.
        inner.height -= 1;
        let y = inner.bottom();
        let style = theme.tone_text(Tone::Error).bg(surface);
        ui::put_str(cx, inner.x, y, inner.width, &error, style);
    }
    let Some(log) = app.log_mut() else {
        return;
    };
    log.height = usize::from(inner.height);
    log.settle();
    let Some(log) = app.log() else {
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
        return placeholder(app, cx, inner, log.loading, log.error.as_ref(), text);
    }
    let mut hits = Vec::new();
    for (y, i) in (inner.y..inner.bottom()).zip(log.top..) {
        let Some(line) = log.line(i) else {
            break;
        };
        let bg = row_bg(&theme, i == log.selected, true);
        let row = Rect::new(inner.x, y, inner.width, 1);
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
        ui::put(cx, inner.x, y, inner.width, &Line::from_spans(spans));
        hits.push((row, Hit::LogLine(i)));
    }
    app.hits.extend(hits);
}

fn modal(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    match app.modal {
        Some(Modal::Help(_)) => help(app, cx, area),
        Some(Modal::Envs(_)) => envs(app, cx, area),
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
    let theme = app.theme;
    let bg = color(theme.overlay);
    let names = app.env_choices();
    let height = u16::try_from(names.len().max(1)).unwrap_or(u16::MAX);
    let rect = ui::center(area, 44, height.saturating_add(2));
    let heading = Line::from_spans(vec![Span::styled("Environment", theme.title().bg(bg))]);
    let inner = ui::panel(cx, rect, &theme, Some(&heading), true, bg);
    if names.is_empty() {
        let error = app.environments.error.as_deref();
        let text = error.unwrap_or("Loading…");
        let style = theme.muted().bg(bg);
        ui::put_str(cx, inner.x, inner.y, inner.width, text, style);
        return;
    }
    let current = app.env_name().to_owned();
    let Some(Modal::Envs(cursor)) = &mut app.modal else {
        return;
    };
    cursor.height = usize::from(inner.height);
    cursor.reveal(cursor.selected, names.len());
    let cursor = *cursor;
    let visible = names.iter().enumerate().skip(cursor.top);
    for (y, (i, name)) in (inner.y..inner.bottom()).zip(visible) {
        let row = Rect::new(inner.x, y, inner.width, 1);
        let bg = if i == cursor.selected {
            color(theme.selection)
        } else {
            bg
        };
        ui::fill(cx, row, Style::new().bg(bg));
        let mark = if *name == current { "● " } else { "  " };
        let line = Line::from_spans(vec![
            Span::styled(mark, theme.accent().bg(bg)),
            Span::styled(name.clone(), theme.text().bg(bg)),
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
    let details = format!("{} in {}", write.id(), app.env_name());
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
