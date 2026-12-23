//! Panes: everything on screen is a panel of one BMUX [`PanelLayout`].
//!
//! Every screen shares the layout, keyed by [`PaneId`]; each makes its own
//! panes present, plus the traceback and the log while those are open. Panes
//! can be resized, dragged anywhere (beside another, onto another to share
//! its place behind tabs, along an edge), minimized, maximized and closed.
//! The layout keeps all of that, and is saved between runs.
//!
//! `view::panes` paints the chrome with `PanelLayoutComponent` and the
//! bodies with the views; the same component takes the pointer first.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use bmodal_theme::Tone;
use bmux_tui::geometry::Rect;
use bmux_tui_components::panel_chrome::PanelShape;
use bmux_tui_components::panel_group::PanelDividerMode;
use bmux_tui_components::panel_layout::{
    CloseBehavior, Member, PanelCommand, PanelEvent, PanelLayout, PanelLayoutOptions, PanelRefusal,
    PanelSnapshot, PanelSpec, Size, column, panel, row,
};
use bmux_tui_runtime::Update;
use serde::{Deserialize, Serialize};

use crate::msg::Msg;
use crate::state::{App, Tab};

/// Narrower or shorter than this, only the focused pane is shown.
const ALONE_BELOW: (u16, u16) = (96, 18);
/// Cells a resize key moves a divider, across and down.
pub const RESIZE: (u16, u16) = (4, 2);

/// A pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneId {
    /// The apps.
    Apps,
    /// The selected app's functions.
    Functions,
    /// The selected app's deployments.
    Deployments,
    /// The failing functions.
    Failures,
    /// The selected function's failed calls.
    Calls,
    /// The running containers.
    Containers,
    /// A failed call's traceback.
    Traceback,
    /// The open log.
    Log,
    /// The assistant.
    Assistant,
}

impl PaneId {
    /// Every pane.
    pub const ALL: [Self; 9] = [
        Self::Apps,
        Self::Functions,
        Self::Deployments,
        Self::Failures,
        Self::Calls,
        Self::Containers,
        Self::Traceback,
        Self::Log,
        Self::Assistant,
    ];

    /// Its index in per-pane state.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Its name: on tabs, strips and in the layout menu.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Apps => "Apps",
            Self::Functions => "Functions",
            Self::Deployments => "Deployments",
            Self::Failures => "Failures",
            Self::Calls => "Failed calls",
            Self::Containers => "Containers",
            Self::Traceback => "Traceback",
            Self::Log => "Log",
            Self::Assistant => "Assistant",
        }
    }

    /// Whether this is a screen's own list, which cannot be closed.
    pub const fn is_main(self) -> bool {
        matches!(self, Self::Apps | Self::Failures | Self::Containers)
    }

    fn spec(self) -> PanelSpec {
        let spec = PanelSpec::new()
            .closable(!self.is_main())
            .min_width(28)
            .min_height(4);
        match self {
            // Closing these closes what they show.
            Self::Traceback | Self::Log | Self::Assistant => spec.on_close(CloseBehavior::Request),
            _ => spec,
        }
    }
}

impl Tab {
    /// The screen's own list.
    pub const fn main(self) -> PaneId {
        match self {
            Self::Apps => PaneId::Apps,
            Self::Failures => PaneId::Failures,
            Self::Containers => PaneId::Containers,
        }
    }

    /// The panes with the details of what is selected in it.
    pub const fn details(self) -> &'static [PaneId] {
        match self {
            Self::Apps => &[PaneId::Functions, PaneId::Deployments],
            Self::Failures => &[PaneId::Calls],
            Self::Containers => &[],
        }
    }
}

/// The lists side by side, with what is opened from them below, and the
/// assistant beside it all.
fn default_root() -> Member<PaneId> {
    let half = |pane| panel(pane).size(Size::weight(1));
    let work = column([
        row([
            half(PaneId::Apps),
            column([half(PaneId::Functions), half(PaneId::Deployments)]).size(Size::weight(1)),
            half(PaneId::Failures),
            half(PaneId::Calls),
            half(PaneId::Containers),
        ])
        .size(Size::weight(2))
        .keep_one_expanded(),
        row([half(PaneId::Traceback), half(PaneId::Log)]).size(Size::weight(3)),
    ]);
    row([work.size(Size::weight(2)), half(PaneId::Assistant)])
}

fn new_layout() -> PanelLayout<PaneId> {
    let mut layout = PanelLayout::new(default_root()).with_options(PanelLayoutOptions {
        // Over the border above a pane, never its title row: that is for
        // dragging it, its tabs and its controls. Side by side, over both.
        divider_mode: PanelDividerMode::Overlay {
            before: 1,
            after: 0,
        },
        side_by_side_overlay: Some((1, 1)),
        focus_only_below: Some(ALONE_BELOW.0),
        focus_only_below_height: Some(ALONE_BELOW.1),
        ..PanelLayoutOptions::default()
    });
    for pane in PaneId::ALL {
        layout.set_spec(&pane, pane.spec());
    }
    let _ = layout.drain_events();
    layout
}

/// What is remembered between runs.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct StateFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<PanelSnapshot<PaneId>>,
}

/// The panes of every screen.
#[derive(Debug)]
pub struct Panes {
    /// The layout (borrowed by the component that draws and drives it).
    pub layout: RefCell<PanelLayout<PaneId>>,
    /// Where the panes are (set while drawing).
    pub body: Rect,
    /// Where the layout is saved (`None`: nowhere).
    file: Option<PathBuf>,
}

impl Default for Panes {
    fn default() -> Self {
        Self {
            layout: RefCell::new(new_layout()),
            body: Rect::new(0, 0, 0, 0),
            file: None,
        }
    }
}

impl Panes {
    /// The layout saved in `file`, which later changes are saved to. One
    /// that cannot be read gives the default layout.
    pub fn load(file: PathBuf) -> Self {
        let mut panes = Self::default();
        let saved = std::fs::read_to_string(&file)
            .ok()
            .and_then(|text| toml::from_str::<StateFile>(&text).ok());
        if let Some(snapshot) = saved.and_then(|s| s.layout) {
            let layout = panes.layout.get_mut();
            layout.restore(snapshot);
            // Nothing is open yet to have been maximized.
            layout.restore_maximized();
            let _ = layout.drain_events();
        }
        panes.file = Some(file);
        panes
    }

    /// Save the layout, as well as that works: losing it is not worth
    /// interrupting anyone.
    fn save(&self) {
        let Some(file) = &self.file else {
            return;
        };
        let state = StateFile {
            layout: Some(self.layout.borrow().snapshot()),
        };
        if let Ok(text) = toml::to_string(&state) {
            let _ = write(file, &text);
        }
    }

    /// Whether `pane` has room for its body.
    fn shows(&self, pane: PaneId) -> bool {
        self.layout
            .borrow()
            .arrangement()
            .and_then(|a| a.panel(&pane).map(|placed| placed.shape))
            .is_some_and(|shape| !shape.minimized())
    }

    /// Whether there is room for one pane only.
    pub const fn one_at_a_time(&self) -> bool {
        self.body.width < ALONE_BELOW.0 || self.body.height < ALONE_BELOW.1
    }

    /// Whether `pane` is maximized.
    fn is_maximized(&self, pane: PaneId) -> bool {
        self.layout
            .borrow()
            .arrangement()
            .and_then(|a| a.panel(&pane).map(|placed| placed.shape))
            == Some(PanelShape::Maximized)
    }
}

/// Replace a file's content in one step, so that another bmodal reading it
/// never sees half.
fn write(file: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = file.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&partial, text)?;
    std::fs::rename(&partial, file)
}

/// A row of the layout menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutRow {
    /// Show or hide a pane.
    Pane(PaneId),
    /// Put everything back.
    Reset,
}

impl App {
    /// The panes this screen has now.
    pub fn present(&self) -> Vec<PaneId> {
        let mut panes = vec![self.tab.main()];
        panes.extend(self.tab.details());
        if self.tab == Tab::Failures && self.traceback.is_some() {
            panes.push(PaneId::Traceback);
        }
        if self.log.is_some() {
            panes.push(PaneId::Log);
        }
        if self.assistant.open {
            panes.push(PaneId::Assistant);
        }
        panes
    }

    /// Lay the panes out in `body`, moving the keyboard to the screen's list
    /// if the pane that had it is gone.
    pub fn layout_panes(&mut self, body: Rect) {
        let present = self.present();
        let main = self.tab.main();
        self.panes.body = body;
        let layout = self.panes.layout.get_mut();
        layout.retain_present(&present);
        if !present.contains(&self.pane) || !layout.is_open(&self.pane) {
            self.pane = main;
        }
        let _ = layout.focus(&self.pane);
        layout.arrange_in(Rect::new(0, 0, body.width, body.height));
        let _ = layout.drain_events();
    }

    /// Give `pane` the keyboard, showing it if it is closed, minimized,
    /// behind a tab or behind a maximized pane.
    pub fn go_to(&mut self, pane: PaneId) {
        if !self.present().contains(&pane) {
            return;
        }
        self.filtering = false;
        self.pane = pane;
        self.layout_panes_again();
        let shown = self.panes.shows(pane);
        let layout = self.panes.layout.get_mut();
        if !shown {
            let _ = layout.reveal(&pane);
        }
        self.pane = pane;
        let _ = layout.focus(&pane);
        self.layout_changed();
    }

    /// Lay out again where the panes were last drawn.
    fn layout_panes_again(&mut self) {
        let present = self.present();
        let body = self.panes.body;
        let layout = self.panes.layout.get_mut();
        layout.retain_present(&present);
        layout.arrange_in(Rect::new(0, 0, body.width, body.height));
    }

    /// Give the keyboard to the next pane (or the previous one), in the order
    /// they are laid out, whether or not there is room to show them together.
    pub fn next_pane(&mut self, forward: bool) -> Update<Msg> {
        let layout = self.panes.layout.get_mut();
        let mut order = layout.keys();
        order.retain(|pane| layout.is_open(pane) && !layout.is_minimized(pane));
        if !forward {
            order.reverse();
        }
        let at = order.iter().position(|pane| *pane == self.pane);
        if let Some(pane) = order.get(at.map_or(0, |at| (at + 1) % order.len())) {
            self.go_to(*pane);
        }
        Update::redraw()
    }

    /// Run a layout command on the pane with the keyboard.
    pub fn pane_command(&mut self, command: PanelCommand) -> Update<Msg> {
        self.layout_panes_again();
        let layout = self.panes.layout.get_mut();
        let _ = layout.focus(&self.pane);
        let _ = layout.drain_events();
        let refused = layout.command(command).err();
        let update = self.layout_changed();
        match refused {
            Some(refusal) => update.merge(self.refused(refusal)),
            None => update,
        }
    }

    /// React to what a command or the pointer changed in the layout.
    pub fn layout_changed(&mut self) -> Update<Msg> {
        let main = self.tab.main();
        let layout = self.panes.layout.get_mut();
        let changed = layout.has_layout_changes();
        let events = layout.drain_events();
        let refusal = layout.take_refusal();
        let mut update = Update::redraw();
        for event in events {
            match event {
                PanelEvent::Focused(Some(pane)) if pane != self.pane => {
                    self.filtering = false;
                    self.pane = pane;
                }
                // A closed pane's place is taken by another; a minimized one
                // keeps the keyboard unless something is done about it.
                PanelEvent::Minimized(pane, true) if pane == self.pane => {
                    if pane == main || !self.pane_open(main) {
                        self.next_pane(true);
                    } else {
                        self.go_to(main);
                    }
                }
                PanelEvent::CloseRequested(pane) => update = update.merge(self.close(pane)),
                _ => {}
            }
        }
        if let Some(refusal) = refusal {
            update = update.merge(self.refused(refusal));
        }
        if changed {
            self.panes.save();
        }
        update
    }

    /// Say why a layout command did nothing.
    fn refused(&mut self, refusal: PanelRefusal) -> Update<Msg> {
        let name = self.pane.name();
        let text = match refusal {
            PanelRefusal::Hidden | PanelRefusal::Unchanged | PanelRefusal::NoNeighbor => {
                return Update::none();
            }
            PanelRefusal::NotClosable => format!("{name} can't be closed"),
            PanelRefusal::KeepOneExpanded => format!("{name} is the only list open"),
            PanelRefusal::NotResizable => "nothing to resize against".to_owned(),
            other => other.message().to_owned(),
        };
        self.say(text, Tone::Info)
    }

    /// Leave a maximized pane as it was. Whether there was one.
    pub fn restore_maximized(&mut self) -> bool {
        if !self.panes.is_maximized(self.pane) {
            return false;
        }
        let restored = self.panes.layout.get_mut().restore_maximized();
        self.layout_changed();
        restored
    }

    /// The layout menu for this screen.
    pub fn layout_rows(&self) -> Vec<LayoutRow> {
        let details = self.tab.details().iter().copied();
        details
            .map(LayoutRow::Pane)
            .chain([LayoutRow::Reset])
            .collect()
    }

    /// Whether `pane` is neither closed nor minimized.
    pub fn pane_open(&self, pane: PaneId) -> bool {
        let layout = self.panes.layout.borrow();
        !layout.is_closed(&pane) && !layout.is_minimized(&pane)
    }

    /// Run a row of the layout menu.
    pub fn run_layout_row(&mut self, row: LayoutRow) -> Update<Msg> {
        match row {
            LayoutRow::Reset => self.reset_layout(),
            LayoutRow::Pane(pane) if self.pane_open(pane) => {
                let _ = self.panes.layout.get_mut().close(&pane);
                self.layout_changed()
            }
            LayoutRow::Pane(pane) => {
                let _ = self.panes.layout.get_mut().reveal(&pane);
                self.layout_changed()
            }
        }
    }

    /// Every pane open, where and as big as it is by default.
    pub fn reset_layout(&mut self) -> Update<Msg> {
        let layout = self.panes.layout.get_mut();
        layout.reset();
        for pane in PaneId::ALL {
            let _ = layout.reopen(&pane);
        }
        let _ = layout.focus(&self.pane);
        let update = self.layout_changed();
        update.merge(self.say("layout reset", Tone::Info))
    }
}

#[cfg(test)]
mod tests {
    use bmux_tui_components::panel_layout::{Direction, Target};

    use super::*;

    #[test]
    fn a_layout_comes_back_as_it_was_left() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new/state.toml");
        let mut panes = Panes::load(file.clone());
        let layout = panes.layout.get_mut();
        layout.close(&PaneId::Deployments).unwrap();
        let target = Target::Edge {
            of: PaneId::Apps,
            side: Direction::Left,
        };
        layout.move_panel(&PaneId::Log, &target).unwrap();
        let left = layout.snapshot();
        panes.save();
        let back = Panes::load(file.clone());
        assert_eq!(back.layout.borrow().snapshot().root, left.root);
        assert!(back.layout.borrow().is_closed(&PaneId::Deployments));
        // Nothing else is left behind.
        assert_eq!(file.parent().unwrap().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn a_layout_saved_before_there_was_an_assistant_makes_room_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.toml");
        let mut old = PanelLayout::new(row([panel(PaneId::Log), panel(PaneId::Apps)]));
        old.arrange_in(Rect::new(0, 0, 100, 40));
        let state = StateFile {
            layout: Some(old.snapshot()),
        };
        std::fs::write(&file, toml::to_string(&state).unwrap()).unwrap();
        let mut panes = Panes::load(file);
        let layout = panes.layout.get_mut();
        layout.retain_present(&[PaneId::Apps, PaneId::Log, PaneId::Assistant]);
        layout.arrange_in(Rect::new(0, 0, 200, 40));
        let arrangement = layout.arrangement().unwrap();
        let x = |pane| arrangement.panel(&pane).unwrap().rect.x;
        assert!(x(PaneId::Log) < x(PaneId::Apps));
        assert!(arrangement.panel(&PaneId::Assistant).is_some());
    }

    #[test]
    fn a_damaged_state_file_gives_the_default_layout() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state.toml");
        std::fs::write(&file, "layout = 7").unwrap();
        let panes = Panes::load(file);
        let default = Panes::default();
        assert_eq!(
            panes.layout.borrow().snapshot().root,
            default.layout.borrow().snapshot().root
        );
    }
}
