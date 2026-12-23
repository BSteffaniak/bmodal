//! Input and messages → state changes and background work.

use std::time::Duration;

use bmodal_client::Client;
use bmodal_client::app_url;
use bmodal_client::feeds::{Attention, FailuresEvent};
use bmodal_client::logs::{LogScope, LogSource};
use bmodal_client::models::FunctionStats;
use bmodal_client::sort_worst_first;
use bmodal_config::{Loaded, Profile, Target};
use bmodal_theme::{Theme, Tone};
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui::event::{Event, FocusEvent, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Rect;
use bmux_tui_components::panel_group::PanelGroupAxis;
use bmux_tui_components::panel_layout::{Direction, PanelCommand};
use bmux_tui_runtime::{SubscriptionKey, Update};

use crate::assistant::{Answer, Status};
use crate::field::{FieldOutcome, TextField};
use crate::keymap::{Action, Keymap, Match, Scope};
use crate::logs_view::LogView;
use crate::msg::Msg;
use crate::panes::{PaneId, RESIZE};
use crate::program::TICKS;
use crate::state::{
    App, AppDetail, Cursor, Feeds, Hit, Load, Modal, Sweep, Tab, Traceback, Write, window_span,
};
use crate::{outside, tasks};

/// Rows per wheel notch.
const WHEEL: isize = 3;
/// Columns per sideways step.
const SIDEWAYS: usize = 16;
/// The directions panes are resized in.
const ACROSS: Option<PanelGroupAxis> = Some(PanelGroupAxis::Horizontal);
const DOWN: Option<PanelGroupAxis> = Some(PanelGroupAxis::Vertical);

/// The character a key types, if it types one.
const fn typed(stroke: KeyStroke) -> Option<char> {
    let plain = !(stroke.modifiers.ctrl || stroke.modifiers.alt || stroke.modifiers.super_key);
    match stroke.typed().key {
        KeyCode::Char(c) if plain => Some(c),
        KeyCode::Space if plain => Some(' '),
        _ => None,
    }
}

impl App {
    /// Handle terminal input.
    pub fn on_event(&mut self, event: &Event) -> Update<Msg> {
        match event {
            Event::Key(stroke) => self.on_key(*stroke),
            Event::Paste(text) => self.on_paste(text),
            Event::Mouse(mouse) => self.on_mouse(mouse),
            Event::Resize(_) => Update::redraw(),
            Event::Focus(focus) => {
                self.focused = *focus == FocusEvent::Gained;
                self.pay_attention();
                Update::redraw()
            }
            _ => Update::none(),
        }
    }

    fn on_key(&mut self, stroke: KeyStroke) -> Update<Msg> {
        let waiting = !self.pending.is_empty();
        let typed = typed(stroke);
        // The assistant's text box is always there to be typed in.
        if let Some(c) = typed.filter(|_| !waiting && self.is_asking()) {
            self.assistant.field.type_char(c);
            return Update::redraw();
        }
        self.pending.push(stroke);
        match self.keymap.find(&self.pending, self.scopes()) {
            Match::Action(action) => {
                self.pending.clear();
                return self.run(action);
            }
            Match::Prefix => return Update::redraw(),
            Match::None => self.pending.clear(),
        }
        if waiting {
            // Escape only gives up on the longer binding; anything else
            // means what it usually does.
            return if stroke.key == KeyCode::Escape {
                Update::redraw()
            } else {
                Update::redraw().merge(self.on_key(stroke))
            };
        }
        // Text boxes take whatever no action claims.
        match (typed, self.field()) {
            (Some(c), Some(field)) => {
                field.type_char(c);
                self.field_changed()
            }
            _ => Update::none(),
        }
    }

    fn on_paste(&mut self, text: &str) -> Update<Msg> {
        let Some(field) = self.field() else {
            return Update::none();
        };
        field.insert_str(text.trim());
        self.field_changed()
    }

    /// The text box with the keyboard.
    const fn field(&mut self) -> Option<&mut TextField> {
        if let Some(modal) = &mut self.modal {
            return match modal {
                Modal::Confirm {
                    expected: Some(_),
                    typed,
                    ..
                } => Some(typed),
                _ => None,
            };
        }
        if matches!(self.pane, PaneId::Assistant) {
            return Some(&mut self.assistant.field);
        }
        if !self.filtering {
            return None;
        }
        match (self.pane, &mut self.log) {
            (PaneId::Log, Some(log)) => Some(&mut log.filter),
            _ => Some(&mut self.screens[self.tab.index()].filter),
        }
    }

    /// Whether the assistant's text box has the keyboard.
    pub const fn is_asking(&self) -> bool {
        matches!(self.pane, PaneId::Assistant) && self.modal.is_none()
    }

    fn field_changed(&mut self) -> Update<Msg> {
        if self.modal.is_some() || self.is_asking() {
            return Update::redraw();
        }
        match (self.pane, &mut self.log) {
            (PaneId::Log, Some(log)) => {
                log.refilter();
                Update::redraw()
            }
            _ => self.settle(),
        }
    }

    fn on_mouse(&mut self, mouse: &MouseEvent) -> Update<Msg> {
        let had_keyboard = self.pane;
        let mut update = Update::none();
        // The panes come first: their borders, titles, tabs and dividers,
        // and a press in one gives it the keyboard.
        if self.modal.is_none() {
            let event = Event::Mouse(*mouse);
            let routed = crate::view::panes::component(self).event_at(&event, self.panes.body);
            if routed.chrome_changed || routed.is_chrome() {
                update = self.layout_changed();
            }
            if routed.is_chrome() {
                return update;
            }
            if let (Some(pane), MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) =
                (routed.body().copied(), mouse.kind)
            {
                // Whatever is under the pointer scrolls.
                let up = mouse.kind == MouseEventKind::ScrollUp;
                return update.merge(self.move_in(pane, if up { -WHEEL } else { WHEEL }));
            }
        }
        let (x, y) = (mouse.position.x, mouse.position.y);
        let inside = |r: &Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        // Later regions are drawn on top.
        let hit = self
            .hits
            .iter()
            .rev()
            .find(|(rect, _)| inside(rect))
            .map(|(_, hit)| *hit);
        update.merge(match mouse.kind {
            MouseEventKind::ScrollUp => self.move_by(-WHEEL),
            MouseEventKind::ScrollDown => self.move_by(WHEEL),
            MouseEventKind::Down(MouseButton::Left) => self.click(hit, had_keyboard),
            _ => Update::none(),
        })
    }

    fn click(&mut self, hit: Option<Hit>, had_keyboard: PaneId) -> Update<Msg> {
        self.pending.clear();
        let confirming = matches!(self.modal, Some(Modal::Confirm { .. }));
        match hit {
            Some(Hit::Run(action)) => {
                // Hints below a dialog are not its buttons.
                if self.modal.is_some() && !self.scopes().contains(&action.scope()) {
                    return Update::none();
                }
                self.filtering = false;
                self.run(action)
            }
            _ if confirming => Update::none(),
            Some(Hit::Menu(row)) => {
                if let Some(
                    Modal::Envs(cursor)
                    | Modal::Layout(cursor)
                    | Modal::Models(cursor)
                    | Modal::Chats(cursor),
                ) = &mut self.modal
                {
                    cursor.selected = row;
                    return self.run(Action::Open);
                }
                Update::none()
            }
            // Outside a menu: close it.
            _ if self.modal.is_some() => {
                self.modal = None;
                Update::redraw()
            }
            Some(Hit::Row(PaneId::Log, row)) => {
                if let Some(log) = &mut self.log {
                    log.select(row);
                }
                Update::redraw()
            }
            Some(Hit::Row(pane, row)) => {
                let again = had_keyboard == pane && self.cursor(pane).selected == row;
                self.filtering = false;
                self.pane = pane;
                self.cursor_mut(pane).selected = row;
                let update = self.moved_in(pane);
                if again {
                    return update.merge(self.run(Action::Open));
                }
                update
            }
            None => Update::none(),
        }
    }

    /// Do what a key or button asks.
    pub fn run(&mut self, action: Action) -> Update<Msg> {
        match action {
            Action::Quit => Update::exit(),
            Action::Help => {
                self.modal = match self.modal.take() {
                    Some(Modal::Help(_)) => None,
                    _ => Some(Modal::Help(Cursor::default())),
                };
                Update::redraw()
            }
            Action::ShowApps => self.show(Tab::Apps),
            Action::ShowFailures => self.show(Tab::Failures),
            Action::ShowContainers => self.show(Tab::Containers),
            Action::Env => {
                let current = self.env_name().to_owned();
                let selected = self.env_choices().iter().position(|n| *n == current);
                self.modal = Some(Modal::Envs(Cursor {
                    selected: selected.unwrap_or(0),
                    ..Cursor::default()
                }));
                Update::redraw()
            }
            Action::Filter => {
                self.modal = None;
                self.filtering = self.pane != PaneId::Traceback;
                Update::redraw()
            }
            Action::Window => self.set_window(self.next_window()),
            Action::Refresh => self.refresh(),
            Action::Copy => self.copy(),
            Action::Browse => self.browse(),
            Action::Assistant => self.toggle_assistant(),
            Action::DeleteChat => self.delete_chat(),
            Action::Theme => {
                self.theme = self.theme.next();
                let text = format!("theme {} (keep it with [ui] theme)", self.theme.name);
                self.say(text, Tone::Info)
            }
            Action::Back => self.back(),
            Action::Up => self.move_by(-1),
            Action::Down => self.move_by(1),
            Action::PageUp => self.move_by(-self.page()),
            Action::PageDown => self.move_by(self.page()),
            Action::Top => self.move_by(isize::MIN),
            Action::Bottom => self.move_by(isize::MAX),
            Action::Open => self.open(),
            Action::PaneLayout => {
                self.modal = Some(Modal::Layout(Cursor::default()));
                Update::redraw()
            }
            Action::PaneReset => self.reset_layout(),
            Action::NextPane => self.next_pane(true),
            Action::PreviousPane => self.next_pane(false),
            Action::PaneMaximize => self.pane_command(PanelCommand::ToggleMaximize),
            Action::PaneMinimize => self.pane_command(PanelCommand::ToggleMinimize),
            Action::PaneClose => self.pane_command(PanelCommand::Close),
            Action::PaneNextTab => self.pane_command(PanelCommand::NextTab),
            Action::PanePreviousTab => self.pane_command(PanelCommand::PreviousTab),
            Action::PaneLeft => self.pane_command(PanelCommand::Focus(Direction::Left)),
            Action::PaneDown => self.pane_command(PanelCommand::Focus(Direction::Down)),
            Action::PaneUp => self.pane_command(PanelCommand::Focus(Direction::Up)),
            Action::PaneRight => self.pane_command(PanelCommand::Focus(Direction::Right)),
            Action::PaneMoveLeft => self.pane_command(PanelCommand::Move(Direction::Left)),
            Action::PaneMoveDown => self.pane_command(PanelCommand::Move(Direction::Down)),
            Action::PaneMoveUp => self.pane_command(PanelCommand::Move(Direction::Up)),
            Action::PaneMoveRight => self.pane_command(PanelCommand::Move(Direction::Right)),
            Action::PaneWider => self.pane_command(PanelCommand::Grow(ACROSS, RESIZE.0)),
            Action::PaneNarrower => self.pane_command(PanelCommand::Shrink(ACROSS, RESIZE.0)),
            Action::PaneTaller => self.pane_command(PanelCommand::Grow(DOWN, RESIZE.1)),
            Action::PaneShorter => self.pane_command(PanelCommand::Shrink(DOWN, RESIZE.1)),
            Action::AppLogs | Action::FailureLogs | Action::ContainerLogs => self.open_log(),
            Action::StopApp | Action::StopContainer | Action::RollBack => self.request(action),
            Action::Yes | Action::InputSubmit if self.modal.is_some() => self.confirmed(),
            Action::Yes => Update::none(),
            Action::No => {
                self.modal = None;
                Update::redraw()
            }
            Action::Follow
            | Action::Source
            | Action::Timestamps
            | Action::NextError
            | Action::PreviousError
            | Action::ScrollLeft
            | Action::ScrollRight => self.run_in_log(action),
            action if action.scope() == Scope::Assistant => self.run_in_assistant(action),
            _ => self.run_in_field(action),
        }
    }

    fn run_in_field(&mut self, action: Action) -> Update<Msg> {
        match action {
            Action::InputSubmit => {
                self.filtering = false;
                Update::redraw()
            }
            Action::InputCancel => {
                if self.modal.take().is_some() {
                    return Update::redraw();
                }
                if let Some(field) = self.field() {
                    field.clear();
                }
                if self.is_asking() {
                    return Update::redraw();
                }
                self.filtering = false;
                self.field_changed()
            }
            action => match self.field().map(|field| field.edit(action)) {
                Some(FieldOutcome::Changed) => self.field_changed(),
                _ => Update::none(),
            },
        }
    }

    fn run_in_log(&mut self, action: Action) -> Update<Msg> {
        let Some(log) = &mut self.log else {
            return Update::none();
        };
        match action {
            Action::Follow => {
                if log.follow {
                    log.follow = false;
                } else {
                    log.select(usize::MAX);
                }
            }
            Action::Source => {
                log.source = match log.source {
                    None => Some(LogSource::Stdout),
                    Some(LogSource::Stdout) => Some(LogSource::Stderr),
                    Some(LogSource::Stderr) => Some(LogSource::System),
                    Some(LogSource::System) => None,
                };
                log.refilter();
            }
            Action::Timestamps => log.timestamps = !log.timestamps,
            Action::NextError | Action::PreviousError => {
                if !log.find_error(action == Action::NextError) {
                    return self.say("no more tracebacks", Tone::Muted);
                }
            }
            Action::ScrollLeft => log.left = log.left.saturating_sub(SIDEWAYS),
            _ => log.left += SIDEWAYS,
        }
        Update::redraw()
    }

    /// Rows in a page of whatever has the keyboard.
    fn page(&self) -> isize {
        let height = match (&self.modal, &self.log) {
            (
                Some(
                    Modal::Help(c)
                    | Modal::Envs(c)
                    | Modal::Layout(c)
                    | Modal::Models(c)
                    | Modal::Chats(c),
                ),
                _,
            ) => c.height,
            (_, Some(log)) if self.pane == PaneId::Log => log.height,
            _ => self.cursor(self.pane).height,
        };
        isize::try_from(height.saturating_sub(1).max(1)).unwrap_or(isize::MAX)
    }

    fn move_by(&mut self, rows: isize) -> Update<Msg> {
        let (envs, layout) = (self.env_choices().len(), self.layout_rows().len());
        let models = self.assistant.models.len() + 1;
        let chats = self.assistant.chats.as_ref().map_or(0, Vec::len);
        self.assistant.deleting = None;
        match &mut self.modal {
            Some(Modal::Help(cursor)) => cursor.move_by(rows, usize::MAX),
            Some(Modal::Envs(cursor)) => cursor.move_by(rows, envs),
            Some(Modal::Layout(cursor)) => cursor.move_by(rows, layout),
            Some(Modal::Models(cursor)) => cursor.move_by(rows, models),
            Some(Modal::Chats(cursor)) => cursor.move_by(rows, chats),
            Some(Modal::Confirm { .. }) => return Update::none(),
            None => return self.move_in(self.pane, rows),
        }
        Update::redraw()
    }

    /// Move the selection of `pane`.
    fn move_in(&mut self, pane: PaneId, rows: isize) -> Update<Msg> {
        if pane == PaneId::Log {
            if let Some(log) = &mut self.log {
                log.move_by(rows);
            }
            return Update::redraw();
        }
        if pane == PaneId::Assistant {
            return self.scroll_assistant(rows);
        }
        let len = self.rows(pane);
        self.cursor_mut(pane).move_by(rows, len);
        self.moved_in(pane)
    }

    /// Someone chose another row of `pane`.
    fn moved_in(&mut self, pane: PaneId) -> Update<Msg> {
        if pane == self.tab.main() {
            return self.chose_row();
        }
        Update::redraw()
    }

    fn back(&mut self) -> Update<Msg> {
        if self.modal.take().is_some() || self.restore_maximized() {
            return Update::redraw();
        }
        match self.pane {
            PaneId::Log | PaneId::Traceback => self.close(self.pane),
            PaneId::Assistant => self.run_in_assistant(Action::AssistantLeave),
            pane if pane == self.tab.main() => {
                self.screen_mut().filter.clear();
                self.settle()
            }
            _ => {
                self.go_to(self.tab.main());
                Update::redraw()
            }
        }
    }

    /// Close the log, the traceback or the assistant, going back to where it came from.
    pub fn close(&mut self, pane: PaneId) -> Update<Msg> {
        let mut update = Update::redraw();
        match pane {
            PaneId::Log => {
                self.log = None;
                update = update.cancel_subscription(SubscriptionKey::new(tasks::LOG));
            }
            PaneId::Traceback => self.traceback = None,
            // It goes on answering, and is as it was when opened again.
            PaneId::Assistant => self.assistant.open = false,
            _ => return Update::none(),
        }
        if self.pane == pane {
            let present = self.present();
            let from = match pane {
                PaneId::Log => self.came_from.filter(|p| present.contains(p)),
                PaneId::Traceback => Some(PaneId::Calls),
                _ => None,
            };
            self.go_to(from.unwrap_or_else(|| self.tab.main()));
        }
        update
    }

    fn open(&mut self) -> Update<Msg> {
        match self.modal {
            Some(Modal::Envs(cursor)) => {
                self.modal = None;
                let choice = self.env_choices().into_iter().nth(cursor.selected);
                return match choice {
                    Some(name) if name != self.env_name() => {
                        let target = self.overrides.target(&self.config, Some(&name));
                        self.switch_to(target)
                    }
                    _ => Update::redraw(),
                };
            }
            Some(Modal::Layout(cursor)) => {
                self.modal = None;
                let row = self.layout_rows().into_iter().nth(cursor.selected);
                return row.map_or_else(Update::redraw, |row| self.run_layout_row(row));
            }
            Some(Modal::Models(cursor)) => {
                self.modal = None;
                return self.choose_model(cursor.selected);
            }
            Some(Modal::Chats(cursor)) => {
                self.modal = None;
                return self.choose_chat(cursor.selected);
            }
            Some(_) => return Update::none(),
            None => {}
        }
        match self.pane {
            PaneId::Apps | PaneId::Failures => {
                let update = self.chose_row();
                self.go_to(self.tab.details()[0]);
                update
            }
            PaneId::Functions | PaneId::Containers => self.open_log(),
            PaneId::Calls => {
                let row = self.cursor(PaneId::Calls).selected;
                let failure = self.failures().get(row).cloned();
                if let (Some(failure), Some(stats)) = (failure, self.selected_function().cloned()) {
                    self.traceback = Some(Traceback { failure, stats });
                    *self.cursor_mut(PaneId::Traceback) = Cursor::default();
                    self.go_to(PaneId::Traceback);
                }
                Update::redraw()
            }
            PaneId::Deployments | PaneId::Traceback | PaneId::Log | PaneId::Assistant => {
                Update::none()
            }
        }
    }

    /// Open the log of what is selected, in place of the one that is open.
    fn open_log(&mut self) -> Update<Msg> {
        let Some((title, scope)) = self.selected_log() else {
            return Update::none();
        };
        self.show_log(title, scope)
    }

    /// Open a log.
    pub fn show_log(&mut self, title: String, scope: LogScope) -> Update<Msg> {
        let id = self.new_id();
        let ui = &self.config.ui;
        let log = LogView::new(id, title, scope.clone(), ui.log_timestamps, ui.log_buffer);
        let follow = tasks::log(self.client.clone(), id, scope, ui.log_tail);
        self.log = Some(log);
        if self.pane != PaneId::Log {
            self.came_from = Some(self.pane);
        }
        self.go_to(PaneId::Log);
        Update::redraw().with_subscription(follow)
    }

    fn copy(&mut self) -> Update<Msg> {
        let row = self.cursor(self.pane).selected;
        let text = match self.pane {
            PaneId::Log => self
                .log
                .as_ref()
                .and_then(|log| log.line(log.selected))
                .map(|l| l.text.clone()),
            PaneId::Traceback => self.traceback.as_ref().map(|t| t.failure.call.id.clone()),
            PaneId::Functions => self.functions().get(row).map(|f| f.function_id.clone()),
            PaneId::Deployments => self.deployments().get(row).and_then(|d| d.commit.clone()),
            PaneId::Calls => self.failures().get(row).map(|f| f.call.id.clone()),
            PaneId::Apps | PaneId::Failures | PaneId::Containers => {
                self.row_ids().into_iter().nth(row)
            }
            PaneId::Assistant => None,
        };
        match text.map(|text| (outside::copy(&text), text)) {
            None => Update::none(),
            Some((Ok(()), text)) => {
                let short = crate::ui::ellipsize(&text, 50);
                self.say(format!("copied {short}"), Tone::Success)
            }
            Some((Err(e), _)) => self.say(format!("cannot copy: {e}"), Tone::Error),
        }
    }

    fn browse(&mut self) -> Update<Msg> {
        let app_id = match (&self.log, self.tab) {
            (Some(log), _) if self.pane == PaneId::Log => Some(log.scope.app_id.clone()),
            (_, Tab::Apps) => self.selected_app().map(|a| a.id.clone()),
            (_, Tab::Failures) => self.selected_function().map(|f| f.app_id.clone()),
            (_, Tab::Containers) => self.selected_container().map(|c| c.app_id.clone()),
        };
        let Some(app_id) = app_id else {
            return Update::none();
        };
        match outside::open(&app_url(&app_id)) {
            Ok(()) => self.say("opened in the browser", Tone::Success),
            Err(e) => self.say(format!("cannot open a browser: {e}"), Tone::Error),
        }
    }

    /// Prepare the write `action` is for, from the selection.
    fn request(&mut self, action: Action) -> Update<Msg> {
        let write = match action {
            Action::StopContainer => self.selected_container().map(|c| Write::StopContainer {
                id: c.id.clone(),
                app: c.app.clone(),
            }),
            Action::StopApp => match self.selected_app() {
                Some(app) if !app.state.is_live() => {
                    return self.say("it is not running", Tone::Warning);
                }
                app => app.map(|a| Write::StopApp {
                    app_id: a.id.clone(),
                    name: a.name.clone(),
                }),
            },
            _ => {
                let row = self.cursor(PaneId::Deployments).selected;
                match (self.pane, self.deployments().get(row), self.selected_app()) {
                    (PaneId::Deployments, Some(d), Some(app)) => {
                        if !d.can_roll_back {
                            return self.say("Modal cannot roll back to that one", Tone::Warning);
                        }
                        Some(Write::RollBack {
                            app_id: app.id.clone(),
                            name: app.name.clone(),
                            version: d.version,
                        })
                    }
                    _ => return self.say("select a deployment to roll back to", Tone::Warning),
                }
            }
        };
        write.map_or_else(Update::none, |write| self.ask(write, None))
    }

    /// Ask before a write, and tell the assistant how it went if it asked.
    /// The only way to a write.
    pub fn ask(&mut self, write: Write, answer: Option<Answer>) -> Update<Msg> {
        if self.target.read_only {
            return self.say("read-only: nothing was changed", Tone::Warning);
        }
        let named = self.is_protected() || answer.is_some();
        let expected = named.then(|| self.env_name().to_owned());
        self.modal = Some(Modal::Confirm {
            write,
            expected,
            typed: TextField::default(),
            answer,
        });
        Update::redraw()
    }

    fn confirmed(&mut self) -> Update<Msg> {
        match self.modal.take() {
            Some(Modal::Confirm {
                write,
                expected,
                typed,
                answer,
            }) => {
                if answer.as_ref().is_some_and(Answer::is_forgotten) {
                    let text = "the assistant stopped waiting: nothing was changed";
                    return self.say(text, Tone::Warning);
                }
                // The configuration may have changed since it was asked.
                if self.target.read_only {
                    return self.say("read-only: nothing was changed", Tone::Warning);
                }
                if expected.as_ref().is_some_and(|e| e != typed.value()) {
                    let name = expected.clone().unwrap_or_default();
                    self.modal = Some(Modal::Confirm {
                        write,
                        expected,
                        typed,
                        answer,
                    });
                    return self.say(format!("type {name} to confirm"), Tone::Warning);
                }
                Update::redraw().with_command(tasks::write(self.client.clone(), write, answer))
            }
            modal => {
                self.modal = modal;
                Update::none()
            }
        }
    }

    /// Go to a screen's list. The log stays open beside it.
    pub fn show(&mut self, tab: Tab) -> Update<Msg> {
        self.modal = None;
        self.tab = tab;
        self.go_to(tab.main());
        self.settle().merge(self.load_missing())
    }

    fn set_window(&mut self, window: String) -> Update<Msg> {
        self.window = window;
        self.assistant_follows();
        self.detail = None;
        self.calls = None;
        self.forget_failures();
        self.load_missing().merge(self.selection_moved())
    }

    /// Stop listening to failure counts and drop the ones there are.
    fn forget_failures(&mut self) {
        self.feeds.failing = None;
        self.sweep = Sweep {
            // A late answer must not be taken for the next feed's.
            id: self.sweep.id + 1,
            ..Sweep::default()
        };
    }

    /// Work in another environment.
    fn switch_to(&mut self, target: Target) -> Update<Msg> {
        if target.profile != self.target.profile {
            let connected = Profile::load(target.profile.as_deref())
                .map_err(|e| e.to_string())
                .and_then(|p| Client::new(&p).map_err(|e| e.to_string()));
            match connected {
                Ok(client) => {
                    self.client = client;
                    self.workspace = None;
                    self.environments = Load::default();
                }
                Err(e) => return self.say(e, Tone::Error),
            }
        }
        self.target = target;
        self.epoch += 1;
        // A question about the environment left behind is void.
        self.modal = None;
        self.assistant_follows();
        self.apps = Load::default();
        self.containers = Load::default();
        self.detail = None;
        self.calls = None;
        self.feeds = Feeds::default();
        self.forget_failures();
        self.traceback = None;
        self.log = None;
        if self.pane != PaneId::Assistant {
            self.pane = self.tab.main();
        }
        self.cursors = Default::default();
        for screen in &mut self.screens {
            screen.selected = None;
        }
        self.load_missing()
            .cancel_subscription(SubscriptionKey::new(tasks::LOG))
    }

    /// Listen to whatever the screen shows and is not listened to yet.
    fn load_missing(&mut self) -> Update<Msg> {
        let mut update = Update::redraw();
        let client = &self.client;
        if self.workspace.is_none() {
            update = update.with_command(tasks::workspace(client.clone(), self.epoch));
        }
        if self.environments.data.is_none() && !self.environments.loading {
            self.environments.loading = true;
            update = update.with_command(tasks::environments(client.clone(), self.epoch));
        }
        // Without an environment, `on_message` calls this again with one.
        let Some(environment) = self.target.environment.clone() else {
            return update;
        };
        let ui = &self.config.ui;
        let lists = Duration::from_secs(ui.refresh_secs);
        match self.tab {
            Tab::Apps if self.feeds.apps.is_none() => {
                let attention = Attention::new(lists);
                self.apps.loading = true;
                let apps = tasks::apps(client, self.epoch, environment, &attention);
                update = update.with_subscription(apps);
                self.feeds.apps = Some(attention);
            }
            Tab::Containers if self.feeds.containers.is_none() => {
                let attention = Attention::new(lists);
                self.containers.loading = true;
                let containers = tasks::containers(client, self.epoch, environment, &attention);
                update = update.with_subscription(containers);
                self.feeds.containers = Some(attention);
            }
            Tab::Failures if self.feeds.failing.is_none() => {
                let attention = Attention::new(Duration::from_secs(ui.stats_refresh_secs));
                self.sweep.running = true;
                let (id, span) = (self.sweep.id, self.span());
                let failing = tasks::failing(client, id, environment, span, &attention);
                update = update.with_subscription(failing);
                self.feeds.failing = Some(attention);
            }
            _ => {}
        }
        self.pay_attention();
        update
    }

    /// Tell the feeds which of them anyone is looking at, and how fresh they
    /// should be.
    fn pay_attention(&self) {
        let ui = &self.config.ui;
        for (feed, tab, secs) in [
            (&self.feeds.apps, Tab::Apps, ui.refresh_secs),
            (&self.feeds.containers, Tab::Containers, ui.refresh_secs),
            (&self.feeds.failing, Tab::Failures, ui.stats_refresh_secs),
        ] {
            if let Some(attention) = feed {
                attention.set_within(Duration::from_secs(secs));
                attention.set_looking(self.focused && self.tab == tab);
            }
        }
    }

    /// Bring what is on screen up to date now.
    fn refresh(&mut self) -> Update<Msg> {
        // A log keeps itself up to date; asking starts over after an error.
        if let Some(log) = self.log.as_ref().filter(|_| self.pane == PaneId::Log) {
            if log.live || log.loading {
                return Update::none();
            }
            return self.open_log();
        }
        match self.tab {
            Tab::Apps => self.detail = None,
            Tab::Failures => self.calls = None,
            Tab::Containers => {}
        }
        self.check().merge(self.selection_moved())
    }

    /// Have the screen's feed check for changes now.
    fn check(&mut self) -> Update<Msg> {
        // Whatever failed without a feed (the environments) is asked again.
        let update = self.load_missing();
        let (feed, loading) = match self.tab {
            Tab::Apps => (&self.feeds.apps, &mut self.apps.loading),
            Tab::Containers => (&self.feeds.containers, &mut self.containers.loading),
            // One at a time: a check while counting would only repeat it.
            Tab::Failures if self.sweep.running => return update,
            Tab::Failures => (&self.feeds.failing, &mut self.sweep.running),
        };
        if let Some(attention) = feed {
            *loading = true;
            attention.check();
        }
        update
    }

    /// After rows changed under it: find the selected row again.
    fn settle(&mut self) -> Update<Msg> {
        let ids = self.row_ids();
        let chosen = self.screen().selected.as_ref();
        let found = chosen.and_then(|id| ids.iter().position(|i| i == id));
        let cursor = self.cursor_mut(self.tab.main());
        cursor.selected = found.unwrap_or_else(|| cursor.selected.min(ids.len().saturating_sub(1)));
        self.selection_moved()
    }

    /// Remember the row someone chose. Until they choose one, the selection
    /// stays at the top while rows arrive and change places.
    fn chose_row(&mut self) -> Update<Msg> {
        let row = self.cursor(self.tab.main()).selected;
        self.screen_mut().selected = self.row_ids().into_iter().nth(row);
        self.selection_moved()
    }

    /// Load the selection's details.
    fn selection_moved(&mut self) -> Update<Msg> {
        let update = Update::redraw();
        match self.tab {
            Tab::Apps => {
                let Some(app) = self.selected_app().cloned() else {
                    self.detail = None;
                    return update;
                };
                if self.detail.as_ref().is_some_and(|d| d.app_id == app.id) {
                    return update;
                }
                *self.cursor_mut(PaneId::Functions) = Cursor::default();
                *self.cursor_mut(PaneId::Deployments) = Cursor::default();
                self.detail = Some(AppDetail {
                    app_id: app.id.clone(),
                    functions: Load::started(),
                    deployments: Load::started(),
                });
                let client = self.client.clone();
                update
                    .with_command(tasks::deployments(client.clone(), app.id.clone()))
                    .with_command(tasks::functions(client, app.id, app.name, self.span()))
            }
            Tab::Failures => {
                let Some(function) = self.selected_function().cloned() else {
                    self.calls = None;
                    return update;
                };
                if self
                    .calls
                    .as_ref()
                    .is_some_and(|(id, _)| *id == function.function_id)
                {
                    return update;
                }
                *self.cursor_mut(PaneId::Calls) = Cursor::default();
                self.load_calls(function)
            }
            Tab::Containers => update,
        }
    }

    fn load_calls(&mut self, function: FunctionStats) -> Update<Msg> {
        // Only containers failed: there are no calls to look for.
        if function.failed == 0 {
            let mut none = Load::default();
            none.finish(Ok(bmodal_client::models::FailureReport::default()));
            self.calls = Some((function.function_id, none));
            return Update::redraw();
        }
        self.calls = Some((function.function_id.clone(), Load::started()));
        Update::redraw().with_command(tasks::failures(
            self.client.clone(),
            function.app_id,
            function.function_id,
            self.span(),
            self.config.ui.failed_calls,
        ))
    }

    /// Handle an answer from background work.
    pub fn on_message(&mut self, msg: Msg) -> Update<Msg> {
        match msg {
            Msg::Start => {
                let update = self.load_missing();
                match self.options.clone() {
                    Some(options) => update.with_subscription(tasks::watch_config(options)),
                    None => update,
                }
            }
            Msg::Tick => self.on_tick(),
            Msg::Clock => Update::redraw(),
            Msg::Config(loaded) => self.on_config(*loaded),
            Msg::Workspace(epoch, Ok(name)) if epoch == self.epoch => {
                self.workspace = Some(name);
                Update::redraw()
            }
            Msg::Environments(epoch, result) if epoch == self.epoch => self.on_environments(result),
            Msg::Apps(epoch, result) if epoch == self.epoch => {
                self.apps.finish(result);
                self.settle()
            }
            Msg::Containers(epoch, result) if epoch == self.epoch => {
                self.containers.finish(result);
                self.settle()
            }
            Msg::Functions(app_id, result) => {
                if let Some(detail) = self.detail.as_mut().filter(|d| d.app_id == app_id) {
                    detail.functions.finish(result);
                }
                Update::redraw()
            }
            Msg::Deployments(app_id, result) => {
                if let Some(detail) = self.detail.as_mut().filter(|d| d.app_id == app_id) {
                    detail.deployments.finish(result);
                }
                Update::redraw()
            }
            Msg::Failing(id, event) if id == self.sweep.id => {
                self.on_failing(event);
                self.settle()
            }
            Msg::Failures(function_id, result) => {
                if let Some((_, load)) = self.calls.as_mut().filter(|(id, _)| *id == function_id) {
                    load.finish(result);
                }
                Update::redraw()
            }
            Msg::LogLoaded(id, result) => {
                if let Some(log) = self.log.as_mut().filter(|log| log.id == id) {
                    log.loading = false;
                    match result {
                        Ok(lines) => {
                            log.live = true;
                            log.push(lines);
                        }
                        Err(e) => log.error = Some(e),
                    }
                }
                Update::redraw()
            }
            Msg::LogLines(id, lines) => {
                if let Some(log) = self.log.as_mut().filter(|log| log.id == id) {
                    log.push(lines);
                }
                Update::redraw()
            }
            Msg::LogEnded(id, problem) => {
                if let Some(log) = self.log.as_mut().filter(|log| log.id == id) {
                    log.live = false;
                    log.error = problem;
                }
                Update::redraw()
            }
            Msg::AssistantAttached(result) => self.on_assistant_attached(result),
            Msg::Assistant(event) => self.on_assistant(event),
            Msg::Written(result) => {
                let said = match result {
                    Ok(done) => self.say(done, Tone::Success),
                    Err(e) => self.say(e, Tone::Error),
                };
                self.detail = None;
                self.check().merge(said).merge(self.settle())
            }
            // Late answers for an environment left behind.
            _ => Update::none(),
        }
    }

    fn on_environments(
        &mut self,
        result: Result<Vec<bmodal_client::models::Environment>, String>,
    ) -> Update<Msg> {
        self.environments.finish(result);
        if self.target.environment.is_none() {
            // The default is first.
            let default = self.environments.data.iter().flatten().next();
            self.target.environment = default.map(|e| e.name.clone());
            self.assistant_follows();
            if self.target.environment.is_some() {
                return self.load_missing();
            }
        }
        Update::redraw()
    }

    fn on_failing(&mut self, event: FailuresEvent) {
        let sweep = &mut self.sweep;
        match event {
            FailuresEvent::Started(apps) => {
                sweep.running = true;
                sweep.error = None;
                sweep.progress = (0, apps);
                // The first counts show as they come; later ones replace
                // them once they are all in.
                sweep.incoming = sweep.complete.then(Default::default);
            }
            FailuresEvent::App(stats) => {
                sweep.progress.0 += 1;
                let (functions, errors) = match &mut sweep.incoming {
                    Some((functions, errors)) => (functions, errors),
                    None => (&mut sweep.functions, &mut sweep.errors),
                };
                match stats.functions {
                    Ok(list) => {
                        functions.extend(list.into_iter().filter(FunctionStats::has_failures));
                        sort_worst_first(functions);
                    }
                    Err(e) => errors.push(format!("{}: {e}", stats.app)),
                }
            }
            FailuresEvent::Complete => {
                if let Some((functions, errors)) = sweep.incoming.take() {
                    sweep.functions = functions;
                    sweep.errors = errors;
                }
                sweep.running = false;
                sweep.complete = true;
            }
            FailuresEvent::Failed(e) => {
                sweep.running = false;
                sweep.error = Some(e.to_string());
            }
        }
    }

    fn on_tick(&mut self) -> Update<Msg> {
        self.tick += 1;
        self.toast.take_if(|t| t.2 <= self.tick);
        Update::redraw()
    }

    /// Whether something on screen changes as time passes: a spinner, or a
    /// message that goes away.
    pub fn is_moving(&self) -> bool {
        self.toast.is_some()
            || self.sweep.running
            || self.environments.loading
            || self.apps.loading
            || self.containers.loading
            || (self.assistant.open
                && (self.assistant.status == Status::Connecting || self.assistant.is_busy()))
            || self.log.as_ref().is_some_and(|l| l.loading)
            || self.calls.as_ref().is_some_and(|(_, c)| c.loading)
            || self
                .detail
                .as_ref()
                .is_some_and(|d| d.functions.loading || d.deployments.loading)
    }

    /// Apply a changed configuration. One with a mistake changes nothing.
    fn on_config(&mut self, loaded: Result<Loaded, String>) -> Update<Msg> {
        let checked = loaded.and_then(|loaded| {
            let config = loaded.config;
            let keymap = Keymap::new(&config.keys).map_err(|e| e.to_string())?;
            window_span(&config.ui.window).ok_or("ui.window is not a span of at most 7d")?;
            Ok((config, keymap))
        });
        let (config, keymap) = match checked {
            Ok(checked) => checked,
            Err(e) => return self.say(format!("config not applied: {e}"), Tone::Error),
        };
        self.keymap = keymap;
        if config.ui.theme != self.config.ui.theme {
            self.theme = Theme::by_name(&config.ui.theme);
        }
        self.output = crate::output::Output::detect(&config.ui);
        let window = (config.ui.window != self.config.ui.window).then(|| config.ui.window.clone());
        let assistant = config.assistant != self.config.assistant;
        self.config = config;

        let mut target = self
            .overrides
            .target(&self.config, self.target.name.as_deref());
        if target.name.is_none() {
            // The workspace's default, already looked up.
            target.environment.clone_from(&self.target.environment);
        }
        let mut update = self.say("config reloaded", Tone::Info);
        if (&target.environment, &target.profile)
            == (&self.target.environment, &self.target.profile)
        {
            self.target = target;
        } else {
            update = update.merge(self.switch_to(target));
        }
        if let Some(window) = window {
            update = update.merge(self.set_window(window));
        }
        if assistant {
            update = update.merge(self.restart_assistant());
        }
        self.assistant_follows();
        self.pay_attention();
        update
    }

    /// Show a passing message.
    pub fn say(&mut self, text: impl Into<String>, tone: Tone) -> Update<Msg> {
        let seconds = if tone == Tone::Error { 10 } else { 4 };
        self.toast = Some((text.into(), tone, self.tick + seconds * TICKS));
        Update::redraw()
    }

    const fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}
