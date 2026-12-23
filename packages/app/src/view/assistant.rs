//! The assistant's pane: the conversation above, the text box below.

use bmodal_assistant_models::{ModelChoice, Transcript, TranscriptItem};
use bmodal_theme::{Theme, Tone, color};
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};

use crate::assistant::Status;
use crate::keymap::Action;
use crate::state::{App, Hit};
use crate::ui;

/// Most rows of the text box.
const BOX: usize = 6;

/// What to ask, for someone who has not yet.
const IDEAS: [&str; 3] = [
    "Why is this failing?",
    "What changed since it last worked?",
    "Which apps need attention?",
];

pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let width = usize::from(area.width);
    let typed = text_box(app, width);
    let rows = u16::try_from(typed.len()).unwrap_or(1);
    // A line above the text box, and one below for buttons.
    let below = (rows + 2).min(area.height);
    let body = Rect::new(area.x, area.y, area.width, area.height - below);
    conversation(app, cx, body);

    let theme = app.theme;
    let bg = color(theme.surface);
    let line = "─".repeat(width);
    let style = theme.border().bg(bg);
    ui::put_str(cx, area.x, body.bottom(), area.width, &line, style);
    for (y, line) in (body.bottom() + 1..area.bottom()).zip(&typed) {
        ui::put(cx, area.x, y, area.width, line);
    }
    if below == rows + 2 {
        buttons(app, cx, ui::row(area, area.height - 1));
    }
}

/// The message being typed, wrapped, with its cursor; the rows around the
/// cursor when it is long.
fn text_box(app: &App, width: usize) -> Vec<Line> {
    let theme = &app.theme;
    let bg = color(theme.surface);
    let field = &app.assistant.field;
    let text = theme.text().bg(bg);
    let cursor = Span::styled("▏", theme.accent().bg(bg));
    if field.is_empty() {
        let mut spans = vec![Span::styled("› ", theme.accent().bg(bg))];
        if app.is_asking() {
            spans.push(cursor);
        }
        let hint = field.placeholder.clone();
        spans.push(Span::styled(hint, theme.muted().bg(bg)));
        return vec![Line::from_spans(spans)];
    }
    // By character: what was typed is kept as typed, and the cursor's place
    // follows from its position.
    let room = width.saturating_sub(3).max(1);
    let (before, _) = field.split_at_cursor();
    let mut rows = vec![String::new()];
    let (mut at, mut seen) = ((0, 0), 0);
    for c in field.value().chars() {
        let mut row = rows.pop().unwrap_or_default();
        if usize::from(ui::width_of(&row) + ui::width_of(&c.to_string())) > room {
            rows.push(row);
            row = String::new();
        }
        if seen == before.len() {
            at = (rows.len(), row.len());
        }
        seen += c.len_utf8();
        row.push(c);
        rows.push(row);
    }
    if before.len() == field.value().len() {
        at = (rows.len() - 1, rows.last().map_or(0, String::len));
    }
    let first = (at.0 + 1).saturating_sub(BOX);
    let shown = rows.iter().enumerate().skip(first).take(BOX);
    shown
        .map(|(i, row)| {
            let lead = if i == 0 { "› " } else { "  " };
            let mut spans = vec![Span::styled(lead, theme.accent().bg(bg))];
            if i == at.0 && app.is_asking() {
                let (left, right) = row.split_at(at.1);
                spans.push(Span::styled(left.to_owned(), text));
                spans.push(cursor.clone());
                spans.push(Span::styled(right.to_owned(), text));
            } else {
                spans.push(Span::styled(row.clone(), text));
            }
            Line::from_spans(spans)
        })
        .collect()
}

/// What it is doing, and buttons: answers to a question, or the model and
/// earlier conversations.
fn buttons(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let bg = color(theme.surface);
    let panel = &app.assistant;
    let key = |action| app.keymap.key(action).unwrap_or_default();
    let spinner = ui::spinner(app.tick);
    let (status, tone, buttons) = if panel.permission().is_some() {
        let allow = format!(" {} allow ", key(Action::AssistantAllow));
        let deny = format!(" {} deny ", key(Action::AssistantDeny));
        let buttons = vec![
            (Action::AssistantAllow, allow, theme.badge(Tone::Success)),
            (Action::AssistantDeny, deny, theme.badge(Tone::Error)),
        ];
        ("Waiting for you".to_owned(), Tone::Warning, buttons)
    } else {
        let used = panel.transcript.as_ref();
        let model = app.assistant_model().map(|m| m.label.clone());
        let model = model
            .or_else(|| used.and_then(|t| t.model.clone()))
            .unwrap_or_else(|| "default model".to_owned());
        let buttons = vec![
            (
                Action::AssistantModel,
                format!(" {} ", ui::ellipsize(&model, 24)),
                theme.key(),
            ),
            (Action::AssistantChats, " chats ".to_owned(), theme.key()),
        ];
        let cost = used.and_then(|t| t.cost.clone()).unwrap_or_default();
        let (status, tone) = if panel.status == Status::Connecting {
            (format!("{spinner} Starting…"), Tone::Muted)
        } else if panel.is_busy() {
            let stop = key(Action::AssistantLeave);
            (format!("{spinner} Working… {stop} stops"), Tone::Info)
        } else {
            (cost, Tone::Muted)
        };
        (status, tone, buttons)
    };
    let wide: u16 = buttons.iter().map(|(_, t, _)| ui::width_of(t) + 1).sum();
    let room = area.width.saturating_sub(wide);
    let status = ui::ellipsize(&status, usize::from(room));
    let style = theme.tone_text(tone).bg(bg);
    ui::put_str(cx, area.x, area.y, room, &status, style);
    if wide > area.width {
        return;
    }
    let mut x = area.right() + 1 - wide;
    for (action, text, style) in buttons {
        let width = ui::width_of(&text);
        ui::put_str(cx, x, area.y, width, &text, style);
        app.hits
            .push((Rect::new(x, area.y, width, 1), Hit::Run(action)));
        x += width + 1;
    }
}

fn conversation(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    let theme = app.theme;
    let width = usize::from(area.width);
    app.assistant.height = usize::from(area.height);
    if let Status::Unavailable(why) = &app.assistant.status {
        let mut lines = vec![(why.as_str(), Tone::Error)];
        let again = app
            .keymap
            .key(Action::AssistantSend)
            .map(|key| format!("{key} on a message tries again."));
        lines.extend(again.as_deref().map(|text| (text, Tone::Muted)));
        let mut out = Vec::new();
        for (text, tone) in lines {
            wrapped(&mut out, Span::raw(""), text, theme.tone_text(tone), width);
        }
        return draw(cx, &theme, area, &out);
    }
    let thinking = app.assistant.thinking;
    let mut lines = app
        .assistant
        .transcript
        .as_ref()
        .map_or_default(|t| transcript(&theme, t, thinking, width));
    if let Some(text) = &app.assistant.waiting {
        said(&mut lines, &theme, text, width);
    }
    if lines.is_empty() {
        let intro = "Reads your Modal apps, failures and logs, and asks you before it changes \
                     anything. What it reads goes to the model you choose.";
        wrapped(&mut lines, Span::raw(""), intro, theme.muted(), width);
        lines.push(Line::from_spans(Vec::new()));
        for idea in IDEAS {
            let lead = Span::styled("✦ ", theme.accent());
            wrapped(&mut lines, lead, idea, theme.text(), width);
        }
        return draw(cx, &theme, area, &lines);
    }
    let height = usize::from(area.height);
    let scroll = &mut app.assistant.scroll;
    *scroll = (*scroll).min(lines.len().saturating_sub(height));
    let end = lines.len() - *scroll;
    draw(cx, &theme, area, &lines[end.saturating_sub(height)..end]);
}

fn draw(cx: &mut PaintCx<'_, '_>, theme: &Theme, area: Rect, lines: &[Line]) {
    let bg = color(theme.surface);
    for (y, line) in (area.y..area.bottom()).zip(lines) {
        let spans = line.spans.iter().cloned().map(|mut span| {
            // Keep a background of its own (code), fill in the pane's.
            span.style = Style::new().bg(bg).patch(span.style);
            span
        });
        let line = Line::from_spans(spans.collect::<Vec<_>>());
        ui::put(cx, area.x, y, area.width, &line);
    }
}

fn wrapped(out: &mut Vec<Line>, lead: Span, text: &str, style: Style, width: usize) {
    let hang = usize::from(ui::width_of(&lead.content));
    let mut lead = Some(lead);
    let room = width.saturating_sub(hang).max(8);
    for line in text
        .trim_end()
        .lines()
        .flat_map(|line| ui::wrap(line, room))
    {
        let first = lead.take().unwrap_or_else(|| Span::raw(" ".repeat(hang)));
        out.push(Line::from_spans(vec![first, Span::styled(line, style)]));
    }
}

/// What the user said.
fn said(out: &mut Vec<Line>, theme: &Theme, text: &str, width: usize) {
    if !out.is_empty() {
        out.push(Line::from_spans(Vec::new()));
    }
    let style = theme.text().add_modifier(Modifier::BOLD);
    let lead = Span::styled("› ", theme.accent());
    wrapped(out, lead, text, style, width);
}

/// Whether a failure was not reported yet; remembers it.
fn is_news<'a>(failures: &mut Vec<&'a str>, text: &'a str) -> bool {
    let text = text.trim();
    let known = failures
        .iter()
        .any(|known| known.contains(text) || text.contains(known));
    if !known {
        failures.push(text);
    }
    !known
}

fn transcript(theme: &Theme, transcript: &Transcript, thinking: bool, width: usize) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    let mut in_tools = false;
    // Bcode reports one failure up to three times, in different words.
    let mut failures: Vec<&str> = Vec::new();
    for item in &transcript.items {
        match item {
            TranscriptItem::User { text } => {
                failures.clear();
                in_tools = false;
                said(&mut out, theme, text, width);
                continue;
            }
            TranscriptItem::Notice { text, error: true } if !is_news(&mut failures, text) => {
                continue;
            }
            TranscriptItem::Reasoning { .. } if !thinking => continue,
            _ => {}
        }
        let tool = matches!(item, TranscriptItem::Tool { .. });
        if !(tool && in_tools || out.is_empty()) {
            out.push(Line::from_spans(Vec::new()));
        }
        in_tools = tool;
        self::item(&mut out, theme, item, width);
    }
    if let Some(error) = &transcript.error
        && is_news(&mut failures, error)
    {
        let style = theme.tone_text(Tone::Error);
        wrapped(&mut out, Span::raw(""), error, style, width);
    }
    out
}

fn item(out: &mut Vec<Line>, theme: &Theme, item: &TranscriptItem, width: usize) {
    match item {
        TranscriptItem::User { text } => said(out, theme, text, width),
        TranscriptItem::Assistant { text, streaming } => {
            markdown(out, theme, text, width, *streaming);
        }
        TranscriptItem::Reasoning { text } => {
            let style = theme.muted().add_modifier(Modifier::ITALIC);
            wrapped(out, Span::raw("  "), text, style, width);
        }
        TranscriptItem::Tool {
            name,
            status,
            summary,
            result,
        } => {
            let (glyph, tone) = match status.as_str() {
                "done" => ("✓", Tone::Success),
                "error" => ("✗", Tone::Error),
                "denied" => ("⊘", Tone::Warning),
                "waiting" => ("?", Tone::Warning),
                _ => ("●", Tone::Info),
            };
            let name = name.trim_start_matches("bmodal.").replace('_', " ");
            let room = width.saturating_sub(name.len() + 4);
            out.push(Line::from_spans(vec![
                Span::styled(format!("{glyph} "), theme.tone_text(tone)),
                Span::styled(name, theme.text()),
                Span::styled(format!("  {}", ui::ellipsize(summary, room)), theme.muted()),
            ]));
            if matches!(status.as_str(), "error" | "denied")
                && let Some(why) = result.as_ref().and_then(|r| r.lines().next())
            {
                wrapped(out, Span::raw("  "), why, theme.muted(), width);
            }
        }
        TranscriptItem::Permission { tool, summary, .. } => {
            let text = format!("May it use {tool}? {summary}");
            let lead = Span::styled("? ", theme.tone_text(Tone::Warning));
            wrapped(out, lead, &text, theme.text(), width);
        }
        TranscriptItem::Notice { text, error } => {
            let tone = if *error { Tone::Error } else { Tone::Muted };
            wrapped(out, Span::raw(""), text, theme.tone_text(tone), width);
        }
    }
}

#[cfg(feature = "assistant")]
fn markdown(out: &mut Vec<Line>, theme: &Theme, text: &str, width: usize, streaming: bool) {
    use bmux_markdown::{MarkdownRenderOptions, MarkdownTheme};
    use bmux_syntax_render::{SyntaxColor, SyntaxPalette};
    let bold = |style: Style| style.add_modifier(Modifier::BOLD);
    let ink = |rgb: bmodal_theme::Rgb| SyntaxColor::Rgb(rgb.r, rgb.g, rgb.b);
    let colors = MarkdownTheme {
        text: theme.text(),
        heading: bold(theme.accent()),
        link: theme.accent().add_modifier(Modifier::UNDERLINE),
        strong: bold(theme.text()),
        emphasis: theme.text().add_modifier(Modifier::ITALIC),
        inline_code: theme.tone_text(Tone::Special),
        code_block_text: theme.text(),
        code_block_border: theme.border(),
        blockquote_bar: theme.muted(),
        list_marker: theme.accent(),
        table_border: theme.border(),
        horizontal_rule: theme.border(),
        ..MarkdownTheme::default()
    };
    let palette = SyntaxPalette {
        text: ink(theme.text),
        comment: ink(theme.muted),
        keyword: ink(theme.accent),
        function: ink(theme.accent2),
        variable: ink(theme.text),
        string: ink(theme.success),
        number: ink(theme.warning),
        type_name: ink(theme.special),
        operator: ink(theme.muted),
        punctuation: ink(theme.muted),
        heading: ink(theme.accent),
        link: ink(theme.accent),
        raw: ink(theme.special),
        ..SyntaxPalette::default()
    };
    let mut options = MarkdownRenderOptions::new(u16::try_from(width).unwrap_or(u16::MAX))
        .with_theme(colors)
        .with_syntax_palette(palette);
    options.streaming = streaming;
    out.extend(bmux_markdown::render_markdown_lines(text, options));
}

/// Without the assistant built in there is nothing to render.
#[cfg(not(feature = "assistant"))]
fn markdown(out: &mut Vec<Line>, theme: &Theme, text: &str, width: usize, _streaming: bool) {
    wrapped(out, Span::raw(""), text, theme.text(), width);
}

/// The rows of the list of models: Bcode's default, then each.
pub fn models(app: &App) -> Vec<(bool, String)> {
    let chosen = app.assistant_model().map(ModelChoice::id);
    let each = app.assistant.models.iter().map(|m| {
        let price = match (m.input_usd_per_million, m.output_usd_per_million) {
            (Some(input), Some(output)) => format!("  ${input}/${output}"),
            _ => String::new(),
        };
        (chosen == Some(m.id()), format!("{}{price}", m.label))
    });
    let default = (chosen.is_none(), "Bcode's default".to_owned());
    std::iter::once(default).chain(each).collect()
}

/// The rows of the list of earlier conversations.
pub fn chats(app: &App) -> Vec<(bool, String)> {
    let panel = &app.assistant;
    let Some(chats) = &panel.chats else {
        return vec![(false, "Loading…".to_owned())];
    };
    if chats.is_empty() {
        return vec![(false, "None yet".to_owned())];
    }
    let now = bmodal_client::format::now();
    let open = panel.transcript.as_ref().map(|t| t.session_id.as_str());
    let key = app.keymap.key(Action::DeleteChat).unwrap_or_default();
    chats
        .iter()
        .map(|chat| {
            let text = if panel.deleting.as_ref() == Some(&chat.session_id) {
                format!("{key} again deletes {}", chat.title)
            } else {
                let ago = bmodal_client::format::ago(chat.updated, now);
                format!("{ago:>8}  {}", chat.title)
            };
            (open == Some(chat.session_id.as_str()), text)
        })
        .collect()
}
