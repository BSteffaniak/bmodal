//! Input and messages → state changes and background work.

use bmodal_client::Client;
use bmodal_client::app_url;
use bmodal_client::logs::LogSource;
use bmodal_client::models::FunctionStats;
use bmodal_client::sort_worst_first;
use bmodal_config::{Loaded, Profile, Target};
use bmodal_theme::{Theme, Tone};
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui::event::{Event, FocusEvent, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::geometry::Rect;
use bmux_tui_runtime::{SubscriptionKey, Update};

use crate::field::{FieldOutcome, TextField};
use crate::keymap::{Action, Keymap};
use crate::logs_view::LogView;
use crate::msg::Msg;
use crate::program::TICKS;
use crate::state::{
    App, AppDetail, Cursor, DetailRow, Hit, Load, Modal, Page, Pane, Sweep, Tab, Write, window_span,
};
use crate::{outside, tasks};

/// Rows per wheel notch.
const WHEEL: isize = 3;
/// Columns per sideways step.
const SIDEWAYS: usize = 16;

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
                Update::none()
            }
            _ => Update::none(),
        }
    }

    fn on_key(&mut self, stroke: KeyStroke) -> Update<Msg> {
        if let Some(action) = self.keymap.action(stroke, self.scopes()) {
            return self.run(action);
        }
        // Text boxes take whatever no action claims.
        let typed = match stroke.typed().key {
            KeyCode::Char(c) => Some(c),
            KeyCode::Space => Some(' '),
            _ => None,
        };
        let plain = !(stroke.modifiers.ctrl || stroke.modifiers.alt || stroke.modifiers.super_key);
        match (typed, self.field()) {
            (Some(c), Some(field)) if plain => {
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
    fn field(&mut self) -> Option<&mut TextField> {
        match (&mut self.modal, self.pages.last_mut()) {
            (
                Some(Modal::Confirm {
                    expected: Some(_),
                    typed,
                    ..
                }),
                _,
            ) => Some(typed),
            (Some(_), _) => None,
            _ if !self.filtering => None,
            (None, Some(Page::Logs(log))) => Some(&mut log.filter),
            (None, _) => Some(&mut self.screens[self.tab.index()].filter),
        }
    }

    fn field_changed(&mut self) -> Update<Msg> {
        if self.modal.is_some() {
            return Update::redraw();
        }
        if let Some(log) = self.log_mut() {
            log.refilter();
            return Update::redraw();
        }
        self.settle()
    }

    fn on_mouse(&mut self, mouse: &MouseEvent) -> Update<Msg> {
        let (x, y) = (mouse.position.x, mouse.position.y);
        let inside = |r: &Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
        // Later regions are drawn on top.
        let hit = self
            .hits
            .iter()
            .rev()
            .find(|(rect, _)| inside(rect))
            .map(|(_, hit)| *hit);
        let rows = match mouse.kind {
            MouseEventKind::ScrollUp => -WHEEL,
            MouseEventKind::ScrollDown => WHEEL,
            MouseEventKind::Down(MouseButton::Left) => return self.click(hit),
            _ => return Update::none(),
        };
        if self.modal.is_none() && self.pages.is_empty() {
            match hit {
                Some(Hit::Main(_)) => self.pane = Pane::Main,
                Some(Hit::Detail(_)) => self.pane = Pane::Detail,
                _ => {}
            }
        }
        self.move_by(rows)
    }

    fn click(&mut self, hit: Option<Hit>) -> Update<Msg> {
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
                if let Some(Modal::Envs(cursor)) = &mut self.modal {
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
            Some(Hit::Main(row)) => {
                let again = self.pane == Pane::Main && self.screen().cursor.selected == row;
                self.filtering = false;
                self.pane = Pane::Main;
                if again {
                    return self.run(Action::Open);
                }
                self.screen_mut().cursor.selected = row;
                self.chose_row()
            }
            Some(Hit::Detail(row)) => {
                let again = self.pane == Pane::Detail && self.detail_cursor.selected == row;
                self.filtering = false;
                self.pane = Pane::Detail;
                self.detail_cursor.selected = row;
                if again {
                    return self.run(Action::Open);
                }
                Update::redraw()
            }
            Some(Hit::LogLine(i)) => {
                if let Some(log) = self.log_mut() {
                    log.select(i);
                }
                Update::redraw()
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
                self.filtering = !matches!(self.pages.last(), Some(Page::Failure { .. }));
                Update::redraw()
            }
            Action::Window => self.set_window(self.next_window()),
            Action::Refresh => self.refresh(),
            Action::Copy => self.copy(),
            Action::Browse => self.browse(),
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
            Action::SwitchPane => {
                self.pane = match self.pane {
                    Pane::Main if self.tab != Tab::Containers => Pane::Detail,
                    _ => Pane::Main,
                };
                self.chose_row()
            }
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
        let Some(log) = self.log_mut() else {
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
        let height = match (&self.modal, self.pages.last(), self.pane) {
            (Some(Modal::Help(c) | Modal::Envs(c)), ..) => c.height,
            (_, Some(Page::Logs(log)), _) => log.height,
            (_, Some(Page::Failure { cursor, .. }), _) => cursor.height,
            (.., Pane::Main) => self.screen().cursor.height,
            (.., Pane::Detail) => self.detail_cursor.height,
        };
        isize::try_from(height.saturating_sub(1).max(1)).unwrap_or(isize::MAX)
    }

    fn move_by(&mut self, rows: isize) -> Update<Msg> {
        let env_count = self.env_choices().len();
        match &mut self.modal {
            Some(Modal::Help(cursor)) => {
                cursor.move_by(rows, usize::MAX);
                return Update::redraw();
            }
            Some(Modal::Envs(cursor)) => {
                cursor.move_by(rows, env_count);
                return Update::redraw();
            }
            Some(Modal::Confirm { .. }) => return Update::none(),
            None => {}
        }
        match self.pages.last_mut() {
            Some(Page::Logs(log)) => {
                log.move_by(rows);
                return Update::redraw();
            }
            Some(Page::Failure { cursor, .. }) => {
                cursor.move_by(rows, usize::MAX);
                return Update::redraw();
            }
            None => {}
        }
        match self.pane {
            Pane::Main => {
                let len = self.row_ids().len();
                self.screen_mut().cursor.move_by(rows, len);
                self.chose_row()
            }
            Pane::Detail => {
                let len = self.detail_len();
                self.detail_cursor.move_by(rows, len);
                Update::redraw()
            }
        }
    }

    fn back(&mut self) -> Update<Msg> {
        if self.modal.take().is_some() {
            return Update::redraw();
        }
        match self.pages.pop() {
            Some(Page::Logs(_)) => {
                return Update::redraw().cancel_subscription(SubscriptionKey::new(tasks::LOG));
            }
            Some(Page::Failure { .. }) => return Update::redraw(),
            None => {}
        }
        if self.pane == Pane::Detail {
            self.pane = Pane::Main;
        } else {
            self.screen_mut().filter.clear();
        }
        self.settle()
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
            Some(_) => return Update::none(),
            None => {}
        }
        if !self.pages.is_empty() {
            return Update::none();
        }
        match (self.tab, self.pane) {
            (Tab::Containers, _) => self.open_log(),
            (_, Pane::Main) => {
                self.pane = Pane::Detail;
                self.chose_row()
            }
            (Tab::Apps, Pane::Detail) => {
                match self.detail_rows().get(self.detail_cursor.selected) {
                    Some(DetailRow::Function(_)) => self.open_log(),
                    _ => Update::none(),
                }
            }
            (Tab::Failures, Pane::Detail) => {
                let failure = self.failures().get(self.detail_cursor.selected).cloned();
                if let (Some(failure), Some(stats)) = (failure, self.selected_function().cloned()) {
                    self.pages.push(Page::Failure {
                        failure: Box::new(failure),
                        stats: Box::new(stats),
                        cursor: Cursor::default(),
                    });
                }
                Update::redraw()
            }
        }
    }

    fn open_log(&mut self) -> Update<Msg> {
        let Some((title, scope)) = self.selected_log() else {
            return Update::none();
        };
        let id = self.new_id();
        let ui = &self.config.ui;
        let log = LogView::new(id, title, scope.clone(), ui.log_timestamps, ui.log_buffer);
        let follow = tasks::log(self.client.clone(), id, scope, ui.log_tail);
        self.pages.push(Page::Logs(Box::new(log)));
        Update::redraw().with_subscription(follow)
    }

    fn copy(&mut self) -> Update<Msg> {
        let text = if let Some(log) = self.log() {
            log.line(log.selected).map(|l| l.text.clone())
        } else if let Some(Page::Failure { failure, .. }) = self.pages.last() {
            Some(failure.call.id.clone())
        } else {
            match (self.tab, self.pane) {
                (Tab::Apps, Pane::Detail) => {
                    match self.detail_rows().get(self.detail_cursor.selected) {
                        Some(DetailRow::Function(f)) => Some(f.function_id.clone()),
                        Some(DetailRow::Deployment(d)) => d.commit.clone(),
                        None => None,
                    }
                }
                (Tab::Failures, Pane::Detail) => self
                    .failures()
                    .get(self.detail_cursor.selected)
                    .map(|f| f.call.id.clone()),
                _ => self
                    .row_ids()
                    .into_iter()
                    .nth(self.screen().cursor.selected),
            }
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
        let app_id = match (self.pages.last(), self.tab) {
            (Some(Page::Logs(log)), _) => Some(log.scope.app_id.clone()),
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
                let rows = self.detail_rows();
                let row = rows.get(self.detail_cursor.selected);
                match (self.pane, row, self.selected_app()) {
                    (Pane::Detail, Some(DetailRow::Deployment(d)), Some(app)) => {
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
        write.map_or_else(Update::none, |write| self.ask(write))
    }

    /// Ask before a write. The only way to one.
    fn ask(&mut self, write: Write) -> Update<Msg> {
        if self.target.read_only {
            return self.say("read-only: nothing was changed", Tone::Warning);
        }
        let expected = self.is_protected().then(|| self.env_name().to_owned());
        self.modal = Some(Modal::Confirm {
            write,
            expected,
            typed: TextField::default(),
        });
        Update::redraw()
    }

    fn confirmed(&mut self) -> Update<Msg> {
        match self.modal.take() {
            Some(Modal::Confirm {
                write,
                expected,
                typed,
            }) => {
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
                    });
                    return self.say(format!("type {name} to confirm"), Tone::Warning);
                }
                Update::redraw().with_command(tasks::write(self.client.clone(), write))
            }
            modal => {
                self.modal = modal;
                Update::none()
            }
        }
    }

    fn show(&mut self, tab: Tab) -> Update<Msg> {
        self.modal = None;
        self.filtering = false;
        let mut update = Update::redraw();
        if !self.pages.is_empty() {
            self.pages.clear();
            update = update.cancel_subscription(SubscriptionKey::new(tasks::LOG));
        }
        if tab != self.tab {
            self.tab = tab;
            self.pane = Pane::Main;
            self.detail_cursor = Cursor::default();
        }
        update.merge(self.settle()).merge(self.load_missing())
    }

    fn set_window(&mut self, window: String) -> Update<Msg> {
        self.window = window;
        self.detail = None;
        self.calls = None;
        self.sweep = Sweep {
            id: self.sweep.id,
            ..Sweep::default()
        };
        let update = self.load_missing().merge(self.selection_moved());
        if self.sweep.running {
            return update;
        }
        // One for the old window may still be running.
        update.cancel_subscription(SubscriptionKey::new(tasks::SWEEP))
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
        self.apps = Load::default();
        self.containers = Load::default();
        self.detail = None;
        self.calls = None;
        self.sweep = Sweep {
            id: self.sweep.id,
            ..Sweep::default()
        };
        self.pages.clear();
        self.pane = Pane::Main;
        for screen in &mut self.screens {
            screen.cursor = Cursor::default();
            screen.selected = None;
        }
        // Apps are not loaded yet, so this starts no sweep to cancel.
        self.load_missing()
            .cancel_subscription(SubscriptionKey::new(tasks::LOG))
            .cancel_subscription(SubscriptionKey::new(tasks::SWEEP))
    }

    /// Start whatever the screen needs and has not asked for.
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
        let needs_apps = self.tab != Tab::Containers;
        if needs_apps && self.apps.data.is_none() && !self.apps.loading {
            self.apps.loading = true;
            update = update.with_command(tasks::apps(client.clone(), self.epoch, environment));
        } else if self.tab == Tab::Containers
            && self.containers.data.is_none()
            && !self.containers.loading
        {
            self.containers.loading = true;
            let command = tasks::containers(client.clone(), self.epoch, environment);
            update = update.with_command(command);
        }
        if self.tab == Tab::Failures && !self.sweep.running && !self.sweep.complete {
            update = update.merge(self.start_sweep());
        }
        update
    }

    fn start_sweep(&mut self) -> Update<Msg> {
        let Some(apps) = &self.apps.data else {
            return Update::none();
        };
        let id = self.sweep.id + 1;
        let live = apps.iter().filter(|a| a.state.is_live()).count();
        let subscription = tasks::sweep(&self.client, id, apps, self.span());
        self.sweep.id = id;
        self.sweep.running = true;
        self.sweep.progress = (0, live);
        self.sweep.incoming = self.sweep.complete.then(Default::default);
        self.refreshed.1 = self.tick;
        Update::redraw().with_subscription(subscription)
    }

    /// Reload what is on screen.
    fn refresh(&mut self) -> Update<Msg> {
        // A log reloads itself; asking again starts over after an error.
        if let Some(log) = self.log() {
            if log.live || log.loading {
                return Update::none();
            }
            self.pages.pop();
            return self.open_log();
        }
        let mut update = self.reload_lists();
        match self.tab {
            Tab::Apps => self.detail = None,
            Tab::Failures => {
                self.calls = None;
                if !self.sweep.running {
                    update = update.merge(self.start_sweep());
                }
            }
            Tab::Containers => {}
        }
        update.merge(self.selection_moved())
    }

    /// Ask for the screen's list again, keeping the current one meanwhile.
    fn reload_lists(&mut self) -> Update<Msg> {
        self.refreshed.0 = self.tick;
        let Some(environment) = self.target.environment.clone() else {
            return self.load_missing();
        };
        let client = self.client.clone();
        let command = if self.tab == Tab::Containers {
            self.containers.loading = true;
            tasks::containers(client, self.epoch, environment)
        } else {
            self.apps.loading = true;
            tasks::apps(client, self.epoch, environment)
        };
        Update::redraw().with_command(command)
    }

    /// After rows changed under it: find the selected row again.
    fn settle(&mut self) -> Update<Msg> {
        let ids = self.row_ids();
        let screen = self.screen_mut();
        let found = screen
            .selected
            .as_ref()
            .and_then(|id| ids.iter().position(|i| i == id));
        screen.cursor.selected =
            found.unwrap_or_else(|| screen.cursor.selected.min(ids.len().saturating_sub(1)));
        self.selection_moved()
    }

    /// Remember the row someone chose. Until they choose one, the selection
    /// stays at the top while rows arrive and change places.
    fn chose_row(&mut self) -> Update<Msg> {
        let row = self.screen().cursor.selected;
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
                self.detail_cursor = Cursor::default();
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
                self.detail_cursor = Cursor::default();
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
            Msg::Config(loaded) => self.on_config(*loaded),
            Msg::Workspace(epoch, Ok(name)) if epoch == self.epoch => {
                self.workspace = Some(name);
                Update::redraw()
            }
            Msg::Environments(epoch, result) if epoch == self.epoch => self.on_environments(result),
            Msg::Apps(epoch, result) if epoch == self.epoch => {
                self.apps.finish(result);
                self.settle().merge(self.load_missing())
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
            Msg::Stats(id, stats) if id == self.sweep.id => {
                self.on_stats(stats);
                self.settle()
            }
            Msg::StatsDone(id) if id == self.sweep.id => {
                if let Some((functions, errors)) = self.sweep.incoming.take() {
                    self.sweep.functions = functions;
                    self.sweep.errors = errors;
                }
                self.sweep.running = false;
                self.sweep.complete = true;
                self.settle()
            }
            Msg::Failures(function_id, result) => {
                if let Some((_, load)) = self.calls.as_mut().filter(|(id, _)| *id == function_id) {
                    load.finish(result);
                }
                Update::redraw()
            }
            Msg::LogLoaded(id, result) => {
                if let Some(log) = self.log_mut().filter(|log| log.id == id) {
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
                if let Some(log) = self.log_mut().filter(|log| log.id == id) {
                    log.push(lines);
                }
                Update::redraw()
            }
            Msg::LogEnded(id, problem) => {
                if let Some(log) = self.log_mut().filter(|log| log.id == id) {
                    log.live = false;
                    log.error = problem;
                }
                Update::redraw()
            }
            Msg::Written(result) => {
                let said = match result {
                    Ok(done) => self.say(done, Tone::Success),
                    Err(e) => self.say(e, Tone::Error),
                };
                self.detail = None;
                self.reload_lists().merge(said).merge(self.settle())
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
            if self.target.environment.is_some() {
                return self.load_missing();
            }
        }
        Update::redraw()
    }

    fn on_stats(&mut self, stats: bmodal_client::AppStats) {
        self.sweep.progress.0 += 1;
        let (functions, errors) = match &mut self.sweep.incoming {
            Some((functions, errors)) => (functions, errors),
            None => (&mut self.sweep.functions, &mut self.sweep.errors),
        };
        match stats.functions {
            Ok(list) => {
                functions.extend(list.into_iter().filter(FunctionStats::has_failures));
                sort_worst_first(functions);
            }
            Err(e) => errors.push(format!("{}: {e}", stats.app)),
        }
    }

    fn on_tick(&mut self) -> Update<Msg> {
        self.tick += 1;
        let expired = self.toast.take_if(|t| t.2 <= self.tick).is_some();
        let mut update = if expired || self.busy() {
            Update::redraw()
        } else {
            Update::none()
        };
        // Nobody is looking: leave Modal alone.
        if !self.focused || !self.pages.is_empty() {
            return update;
        }
        let ui = &self.config.ui;
        let (lists, stats) = (ui.refresh_secs * TICKS, ui.stats_refresh_secs * TICKS);
        if self.tick - self.refreshed.0 >= lists {
            update = update.merge(self.reload_lists());
        }
        if self.tab == Tab::Failures
            && self.sweep.complete
            && !self.sweep.running
            && self.tick - self.refreshed.1 >= stats
        {
            update = update.merge(self.start_sweep());
        }
        update
    }

    /// Whether a spinner is showing.
    fn busy(&self) -> bool {
        self.sweep.running
            || self.environments.loading
            || self.apps.loading
            || self.containers.loading
            || self.log().is_some_and(|l| l.loading)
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
        update
    }

    /// Show a passing message.
    fn say(&mut self, text: impl Into<String>, tone: Tone) -> Update<Msg> {
        let seconds = if tone == Tone::Error { 10 } else { 4 };
        self.toast = Some((text.into(), tone, self.tick + seconds * TICKS));
        Update::redraw()
    }

    const fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}
