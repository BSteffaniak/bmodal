//! Painting panes: BMUX's `PanelLayoutComponent` draws the borders, titles,
//! tabs and window controls, the views the bodies.

use bmodal_theme::{Theme, Tone, color};
use bmux_tui::chrome::BorderSet;
use bmux_tui::geometry::Rect;
use bmux_tui::paint::PaintCx;
use bmux_tui::style::{Modifier, Style};
use bmux_tui::text::{Line, Span};
use bmux_tui_components::pane::PaneStyles;
use bmux_tui_components::panel_layout::{
    PanelChrome, PanelContent, PanelKeymap, PanelLayoutComponent,
};
use bmux_tui_components::theme::ComponentChrome;

use crate::panes::PaneId;
use crate::state::App;

/// Lay out and paint every pane in `area`.
pub fn render(app: &mut App, cx: &mut PaintCx<'_, '_>, area: Rect) {
    app.layout_panes(area);
    let frame = component(app).paint_at(cx, area);
    for (pane, body) in frame.bodies {
        // A cell of air beside the borders, and no body to speak of without.
        let body = Rect::new(
            body.x + 1,
            body.y,
            body.width.saturating_sub(2),
            body.height,
        );
        if body.width > 0 && body.height > 1 {
            paint(app, cx, pane, body);
        }
    }
    component(app).paint_overlays_at(cx, area);
}

fn paint(app: &mut App, cx: &mut PaintCx<'_, '_>, pane: PaneId, area: Rect) {
    match pane {
        PaneId::Apps | PaneId::Failures | PaneId::Containers => {
            super::main_list(app, cx, pane, area);
        }
        PaneId::Functions => super::functions(app, cx, area),
        PaneId::Deployments => super::deployments(app, cx, area),
        PaneId::Calls => super::calls(app, cx, area),
        PaneId::Traceback => super::traceback(app, cx, area),
        PaneId::Log => super::log(app, cx, area),
        PaneId::Assistant => super::assistant::render(app, cx, area),
    }
}

/// The panes as a component, for painting and for the pointer. It has no
/// keys: those are the app's, so they can be configured with the rest.
pub fn component(app: &App) -> PanelLayoutComponent<'_, PaneId> {
    PanelLayoutComponent::new("bmodal.panes", &app.panes.layout)
        .contents(|pane| PanelContent::painted_by_app(title(app, *pane)).tab(pane.name()))
        .chrome(chrome(&app.theme))
        .keymap(PanelKeymap::empty())
}

/// What a pane is showing.
fn title(app: &App, pane: PaneId) -> Line {
    let theme = &app.theme;
    let bg = color(theme.surface);
    let subject = match pane {
        PaneId::Apps | PaneId::Failures | PaneId::Containers => None,
        PaneId::Functions | PaneId::Deployments => app.selected_app().map(|a| a.name.clone()),
        PaneId::Calls => app
            .selected_function()
            .map(|f| format!("{} › {}", f.app, f.function)),
        PaneId::Traceback => app.traceback.as_ref().map(|t| {
            let (app, function) = (&t.stats.app, &t.stats.function);
            format!("{app} › {function}")
        }),
        PaneId::Log => app.log.as_ref().map(|l| l.title.clone()),
        PaneId::Assistant => {
            let transcript = app.assistant.transcript.as_ref();
            transcript.and_then(|t| t.title.clone())
        }
    };
    let mut spans = vec![Span::styled(
        format!(" {} ", pane.name()),
        theme.title().bg(bg),
    )];
    if let Some(log) = app.log.as_ref().filter(|_| pane == PaneId::Log) {
        let (state, tone) = super::log_state(log);
        let style = theme.tone_text(tone).bg(bg);
        spans.push(Span::styled(format!("● {state} "), style));
    }
    if let Some(subject) = subject {
        spans.push(Span::styled(format!("{subject} "), theme.muted().bg(bg)));
    }
    Line::from_spans(spans)
}

/// The chrome in the theme's colors.
fn chrome(theme: &Theme) -> PanelChrome {
    let bg = color(theme.surface);
    PanelChrome {
        pane: PaneStyles {
            background: Some(theme.panel()),
            border: theme.border().bg(bg),
            focused_border: theme.accent().bg(bg),
            title: Style::new().bg(bg),
            focused_title: Style::new().bg(bg),
        },
        control: theme.muted().bg(bg),
        control_hover: theme.title().bg(bg),
        close_hover: theme.tone_text(Tone::Error).bg(bg),
        tab: theme.muted().bg(bg),
        active_tab: theme.title().bg(bg),
        divider: theme.border(),
        divider_hover: theme.accent(),
        divider_active: theme.accent().add_modifier(Modifier::BOLD),
        drop: Style::new().bg(color(theme.selection)),
        minimized_name: theme.muted().bg(bg).add_modifier(Modifier::BOLD),
        borders: ComponentChrome {
            border_set: Some(BorderSet::ROUNDED),
            focus_gradient: Some(theme.gradient()),
        },
        ..PanelChrome::default()
    }
}
