//! What the TUI knows. Changed only by `update`, drawn by `view`.

use std::time::Duration;

use bmodal_client::format::{Offset, parse_span};
use bmodal_client::logs::LogScope;
use bmodal_client::models::{
    App as ModalApp, Container, Deployment, Environment, Failure, FailureReport, FunctionStats,
};
use bmodal_client::{Client, MAX_STATS_WINDOW};
use bmodal_config::{Config, LoadOptions, Target};
use bmodal_theme::{Theme, Tone};
use bmux_tui::geometry::Rect;

use crate::TuiError;
use crate::field::TextField;
use crate::keymap::{Action, Keymap, Scope};
use crate::logs_view::LogView;
use crate::output::Output;

/// Windows [`Action::Window`] goes through, besides the configured one.
const WINDOWS: [&str; 3] = ["1h", "24h", "7d"];

/// Command-line options that stay in force when the configuration reloads.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    /// `--profile`.
    pub profile: Option<String>,
    /// `--read-only`.
    pub read_only: bool,
}

impl Overrides {
    /// The environment called `name`, with these options applied.
    #[must_use]
    pub fn target(&self, config: &Config, name: Option<&str>) -> Target {
        let target = config.target(name);
        Target {
            profile: self.profile.clone().or(target.profile),
            read_only: self.read_only || target.read_only,
            ..target
        }
    }
}

/// Something loaded in the background.
#[derive(Debug)]
pub struct Load<T> {
    /// The latest answer, kept while reloading.
    pub data: Option<T>,
    /// Whether a request is running.
    pub loading: bool,
    /// Why the last request failed.
    pub error: Option<String>,
}

impl<T> Default for Load<T> {
    fn default() -> Self {
        Self {
            data: None,
            loading: false,
            error: None,
        }
    }
}

impl<T> Load<T> {
    /// Nothing yet, but asked for.
    pub fn started() -> Self {
        Self {
            loading: true,
            ..Self::default()
        }
    }

    /// Take an answer.
    pub fn finish(&mut self, result: Result<T, String>) {
        self.loading = false;
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
    }
}

/// A screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    /// Apps, their functions and deployments.
    #[default]
    Apps,
    /// Failing functions and their failed calls.
    Failures,
    /// Running containers.
    Containers,
}

impl Tab {
    /// Every screen, in order, with the action that shows it.
    pub const ALL: [(Self, &'static str, Action); 3] = [
        (Self::Apps, "Apps", Action::ShowApps),
        (Self::Failures, "Failures", Action::ShowFailures),
        (Self::Containers, "Containers", Action::ShowContainers),
    ];

    /// Its index in per-screen state.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Which list has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Pane {
    /// The screen's list.
    #[default]
    Main,
    /// The selection's details.
    Detail,
}

/// A position in a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Cursor {
    /// Selected row.
    pub selected: usize,
    /// First visible line.
    pub top: usize,
    /// Visible lines (set while drawing).
    pub height: usize,
}

impl Cursor {
    /// Move within `len` rows.
    pub fn move_by(&mut self, rows: isize, len: usize) {
        self.selected = self
            .selected
            .saturating_add_signed(rows)
            .min(len.saturating_sub(1));
    }

    /// Scroll so that `line` of `len` is visible, without blank rows at the
    /// end while there are lines to fill them.
    pub fn reveal(&mut self, line: usize, len: usize) {
        let height = self.height.max(1);
        self.top = self
            .top
            .min(len.saturating_sub(height))
            .clamp((line + 1).saturating_sub(height), line);
    }
}

/// One screen's list.
#[derive(Debug)]
pub struct Screen {
    /// What rows must contain.
    pub filter: TextField,
    /// Where in the list.
    pub cursor: Cursor,
    /// The selected row's id, to find it again after a reload.
    pub selected: Option<String>,
}

/// An app's details.
#[derive(Debug)]
pub struct AppDetail {
    /// Whose.
    pub app_id: String,
    /// Its functions.
    pub functions: Load<Vec<FunctionStats>>,
    /// Its deployments.
    pub deployments: Load<Vec<Deployment>>,
}

/// A selectable row of an app's details.
#[derive(Debug, Clone, Copy)]
pub enum DetailRow<'a> {
    /// A function.
    Function(&'a FunctionStats),
    /// A deployment.
    Deployment(&'a Deployment),
}

/// Failure counts of every function, filled in app by app.
#[derive(Debug, Default)]
pub struct Sweep {
    /// Functions with failures, worst first.
    pub functions: Vec<FunctionStats>,
    /// Apps that could not be read.
    pub errors: Vec<String>,
    /// What a reload has found so far; replaces the above when complete.
    pub incoming: Option<(Vec<FunctionStats>, Vec<String>)>,
    /// Tells this sweep's messages from an earlier one's.
    pub id: u64,
    /// Whether one is running.
    pub running: bool,
    /// Whether one has completed.
    pub complete: bool,
    /// Apps read so far, of how many.
    pub progress: (usize, usize),
}

/// A write, waiting for a yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
    /// Stop an app.
    StopApp {
        /// Which.
        app_id: String,
        /// Its name.
        name: String,
    },
    /// Stop a container.
    StopContainer {
        /// Which.
        id: String,
        /// Its app's name.
        app: String,
    },
    /// Redeploy an earlier version.
    RollBack {
        /// Of which app.
        app_id: String,
        /// Its name.
        name: String,
        /// To which version.
        version: u32,
    },
}

impl Write {
    /// The question to ask.
    pub fn question(&self) -> String {
        match self {
            Self::StopApp { name, .. } => format!("Stop app {name}?"),
            Self::StopContainer { app, .. } => format!("Stop this container of {app}?"),
            Self::RollBack { name, version, .. } => format!("Roll {name} back to v{version}?"),
        }
    }

    /// What it means.
    pub const fn consequence(&self) -> &'static str {
        match self {
            Self::StopApp { .. } => {
                "Its containers are terminated and its deployment is gone for good. \
                 It has to be deployed again to come back."
            }
            Self::StopContainer { .. } => {
                "Inputs it is running are reassigned to another container."
            }
            Self::RollBack { .. } => {
                "Modal deploys that version again, as a new deployment. New calls use it."
            }
        }
    }

    /// The id it is about.
    pub fn id(&self) -> &str {
        match self {
            Self::StopApp { app_id, .. } | Self::RollBack { app_id, .. } => app_id,
            Self::StopContainer { id, .. } => id,
        }
    }
}

/// Something on top of everything else.
#[derive(Debug)]
pub enum Modal {
    /// Every key.
    Help(Cursor),
    /// Pick an environment.
    Envs(Cursor),
    /// Confirm a write.
    Confirm {
        /// What.
        write: Write,
        /// The name to type first, in a protected environment.
        expected: Option<String>,
        /// What has been typed.
        typed: TextField,
    },
}

/// Something opened over a screen.
#[derive(Debug)]
pub enum Page {
    /// A log.
    Logs(Box<LogView>),
    /// A failed call's traceback.
    Failure {
        /// The call.
        failure: Box<Failure>,
        /// The function it was to.
        stats: Box<FunctionStats>,
        /// Scroll position; `selected` is the first line shown.
        cursor: Cursor,
    },
}

/// What a click hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    /// Run an action (a key hint, a tab).
    Run(Action),
    /// A row of the screen's list.
    Main(usize),
    /// A row of the details.
    Detail(usize),
    /// A row of a menu.
    Menu(usize),
    /// A line of a log.
    LogLine(usize),
}

/// The TUI's state.
pub struct App {
    /// The connection.
    pub client: Client,
    /// Settings.
    pub config: Config,
    /// Command-line options.
    pub overrides: Overrides,
    /// Where settings came from, to notice changes.
    pub options: Option<LoadOptions>,
    /// Keys.
    pub keymap: Keymap,
    /// Colors.
    pub theme: Theme,
    /// How the terminal shows them.
    pub output: Output,
    /// The local UTC offset.
    pub offset: Offset,
    /// The environment.
    pub target: Target,
    /// The workspace's name.
    pub workspace: Option<String>,
    /// The workspace's environments.
    pub environments: Load<Vec<Environment>>,
    /// Changes with the environment; answers for an earlier one are dropped.
    pub epoch: u64,
    /// How far back calls are counted.
    pub window: String,
    /// The screen.
    pub tab: Tab,
    /// The list with the keyboard.
    pub pane: Pane,
    /// Each screen's list.
    pub screens: [Screen; 3],
    /// Where in the details.
    pub detail_cursor: Cursor,
    /// Apps.
    pub apps: Load<Vec<ModalApp>>,
    /// Containers.
    pub containers: Load<Vec<Container>>,
    /// The selected app's details.
    pub detail: Option<AppDetail>,
    /// Failure counts.
    pub sweep: Sweep,
    /// The selected function's failed calls.
    pub calls: Option<(String, Load<FailureReport>)>,
    /// What is open over the screen.
    pub pages: Vec<Page>,
    /// What is on top.
    pub modal: Option<Modal>,
    /// Whether the filter box has the keyboard.
    pub filtering: bool,
    /// A passing message: its text, tone, and last tick.
    pub toast: Option<(String, Tone, u64)>,
    /// Counts up eight times a second.
    pub tick: u64,
    /// The tick of the last reload of lists, and of failure counts.
    pub refreshed: (u64, u64),
    /// Whether the terminal window is in front.
    pub focused: bool,
    /// Numbers logs and sweeps.
    pub next_id: u64,
    /// What was drawn where (set while drawing).
    pub hits: Vec<(Rect, Hit)>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App").finish_non_exhaustive()
    }
}

impl App {
    /// A TUI for `target`.
    ///
    /// # Errors
    ///
    /// * [`TuiError::Keys`] if `[keys]` is invalid
    /// * [`TuiError::Window`] if `ui.window` is
    pub fn new(
        client: Client,
        config: Config,
        target: Target,
        offset: Offset,
    ) -> Result<Self, TuiError> {
        let keymap = Keymap::new(&config.keys)?;
        window_span(&config.ui.window).ok_or_else(|| TuiError::Window(config.ui.window.clone()))?;
        let screen = || Screen {
            filter: TextField::new("filter"),
            cursor: Cursor::default(),
            selected: None,
        };
        Ok(Self {
            client,
            keymap,
            theme: Theme::by_name(&config.ui.theme),
            output: Output::default(),
            offset,
            target,
            workspace: None,
            environments: Load::default(),
            epoch: 0,
            window: config.ui.window.clone(),
            config,
            overrides: Overrides::default(),
            options: None,
            tab: Tab::default(),
            pane: Pane::default(),
            screens: [screen(), screen(), screen()],
            detail_cursor: Cursor::default(),
            apps: Load::default(),
            containers: Load::default(),
            detail: None,
            sweep: Sweep::default(),
            calls: None,
            pages: Vec::new(),
            modal: None,
            filtering: false,
            toast: None,
            tick: 0,
            refreshed: (0, 0),
            focused: true,
            next_id: 0,
            hits: Vec::new(),
        })
    }

    /// Reload the configuration when its files change, keeping `overrides`.
    #[must_use]
    pub fn reloading(mut self, options: LoadOptions, overrides: Overrides) -> Self {
        self.options = Some(options);
        self.overrides = overrides;
        self
    }

    /// The current screen's list.
    pub const fn screen(&self) -> &Screen {
        &self.screens[self.tab.index()]
    }

    /// The current screen's list, to change.
    pub const fn screen_mut(&mut self) -> &mut Screen {
        &mut self.screens[self.tab.index()]
    }

    /// Whether `text` passes the screen's filter: every word, ignoring case.
    fn passes(&self, texts: &[&str]) -> bool {
        self.screen()
            .filter
            .value()
            .to_lowercase()
            .split_whitespace()
            .all(|word| texts.iter().any(|t| t.to_lowercase().contains(word)))
    }

    /// Apps that pass the filter.
    pub fn shown_apps(&self) -> Vec<&ModalApp> {
        self.apps
            .data
            .iter()
            .flatten()
            .filter(|a| self.passes(&[&a.name, &a.id, a.state.label()]))
            .collect()
    }

    /// Failing functions that pass the filter.
    pub fn shown_functions(&self) -> Vec<&FunctionStats> {
        self.sweep
            .functions
            .iter()
            .filter(|f| self.passes(&[&f.function, &f.app, &f.function_id]))
            .collect()
    }

    /// Containers that pass the filter.
    pub fn shown_containers(&self) -> Vec<&Container> {
        self.containers
            .data
            .iter()
            .flatten()
            .filter(|c| self.passes(&[&c.app, &c.id]))
            .collect()
    }

    /// The ids of the screen's rows, in order.
    pub fn row_ids(&self) -> Vec<String> {
        match self.tab {
            Tab::Apps => self.shown_apps().iter().map(|a| a.id.clone()).collect(),
            Tab::Failures => self
                .shown_functions()
                .iter()
                .map(|f| f.function_id.clone())
                .collect(),
            Tab::Containers => self
                .shown_containers()
                .iter()
                .map(|c| c.id.clone())
                .collect(),
        }
    }

    /// The selected app.
    pub fn selected_app(&self) -> Option<&ModalApp> {
        self.shown_apps()
            .get(self.screens[Tab::Apps.index()].cursor.selected)
            .copied()
    }

    /// The selected failing function.
    pub fn selected_function(&self) -> Option<&FunctionStats> {
        self.shown_functions()
            .get(self.screens[Tab::Failures.index()].cursor.selected)
            .copied()
    }

    /// The selected container.
    pub fn selected_container(&self) -> Option<&Container> {
        self.shown_containers()
            .get(self.screens[Tab::Containers.index()].cursor.selected)
            .copied()
    }

    /// The selectable rows of the selected app's details.
    pub fn detail_rows(&self) -> Vec<DetailRow<'_>> {
        let Some(detail) = &self.detail else {
            return Vec::new();
        };
        let functions = detail.functions.data.iter().flatten();
        let deployments = detail.deployments.data.iter().flatten();
        functions
            .map(DetailRow::Function)
            .chain(deployments.map(DetailRow::Deployment))
            .collect()
    }

    /// The failed calls found for the selected function.
    pub fn failures(&self) -> &[Failure] {
        self.calls
            .as_ref()
            .and_then(|(_, load)| load.data.as_ref())
            .map_or(&[], |report| &report.failures)
    }

    /// How many rows the details have.
    pub fn detail_len(&self) -> usize {
        match self.tab {
            Tab::Apps => self.detail_rows().len(),
            Tab::Failures => self.failures().len(),
            Tab::Containers => 0,
        }
    }

    /// What the environment is called.
    pub fn env_name(&self) -> &str {
        self.target
            .name
            .as_deref()
            .or(self.target.environment.as_deref())
            .unwrap_or("default")
    }

    /// Whether writes here need the environment's name typed. Until Modal
    /// has said which environment is the default, assume this one is.
    pub fn is_protected(&self) -> bool {
        let is_default = self.environments.data.as_ref().is_none_or(|all| {
            all.iter()
                .any(|e| e.default && Some(&e.name) == self.target.environment.as_ref())
        });
        self.target.needs_typed_name(is_default)
    }

    /// The environments to choose from: configured ones, then the rest of
    /// the workspace's.
    pub fn env_choices(&self) -> Vec<String> {
        let mut names: Vec<String> = self.config.env.keys().cloned().collect();
        let covered: Vec<Target> = names
            .iter()
            .map(|n| self.overrides.target(&self.config, Some(n)))
            .filter(|t| t.profile == self.target.profile)
            .collect();
        for env in self.environments.data.iter().flatten() {
            let known = covered
                .iter()
                .any(|t| t.environment.as_ref() == Some(&env.name));
            if !known && !names.contains(&env.name) {
                names.push(env.name.clone());
            }
        }
        names
    }

    /// How far back calls are counted.
    pub fn span(&self) -> Duration {
        window_span(&self.window).unwrap_or(MAX_STATS_WINDOW)
    }

    /// The window after the current one.
    pub fn next_window(&self) -> String {
        let mut all: Vec<&str> = WINDOWS.to_vec();
        if !all.contains(&self.config.ui.window.as_str()) {
            all.push(&self.config.ui.window);
        }
        all.sort_by_key(|w| parse_span(w));
        let at = all.iter().position(|w| *w == self.window).unwrap_or(0);
        all[(at + 1) % all.len()].to_owned()
    }

    /// Where keys are looked up now, most specific first.
    pub fn scopes(&self) -> &'static [Scope] {
        match &self.modal {
            Some(Modal::Confirm {
                expected: Some(_), ..
            }) => return &[Scope::Input],
            Some(Modal::Confirm { .. }) => return &[Scope::Confirm],
            Some(_) => return &[Scope::Navigation, Scope::Global],
            None => {}
        }
        if self.filtering {
            return &[Scope::Input];
        }
        match (self.pages.last(), self.tab) {
            (Some(Page::Logs(_)), _) => &[Scope::Logs, Scope::Navigation, Scope::Global],
            (Some(Page::Failure { .. }), _) | (None, Tab::Failures) => {
                &[Scope::Failures, Scope::Navigation, Scope::Global]
            }
            (None, Tab::Apps) => &[Scope::Apps, Scope::Navigation, Scope::Global],
            (None, Tab::Containers) => &[Scope::Containers, Scope::Navigation, Scope::Global],
        }
    }

    /// The open log.
    pub fn log(&self) -> Option<&LogView> {
        match self.pages.last() {
            Some(Page::Logs(log)) => Some(log),
            _ => None,
        }
    }

    /// The open log, to change.
    pub fn log_mut(&mut self) -> Option<&mut LogView> {
        match self.pages.last_mut() {
            Some(Page::Logs(log)) => Some(log),
            _ => None,
        }
    }

    /// The log for the selection, with a title.
    pub fn selected_log(&self) -> Option<(String, LogScope)> {
        let of_function = |f: &FunctionStats| {
            let scope = LogScope {
                function_id: Some(f.function_id.clone()),
                ..LogScope::app(&f.app_id)
            };
            (format!("{} › {}", f.app, f.function), scope)
        };
        let of_call = |f: &FunctionStats, failure: &Failure| {
            let (title, scope) = of_function(f);
            let scope = LogScope {
                call_id: Some(failure.call.id.clone()),
                ..scope
            };
            (format!("{title} › {}", failure.call.id), scope)
        };
        if let Some(Page::Failure { failure, stats, .. }) = self.pages.last() {
            return Some(of_call(stats, failure));
        }
        match (self.tab, self.pane) {
            (Tab::Apps, Pane::Detail)
                if let Some(DetailRow::Function(f)) =
                    self.detail_rows().get(self.detail_cursor.selected) =>
            {
                Some(of_function(f))
            }
            (Tab::Apps, _) => self
                .selected_app()
                .map(|a| (a.name.clone(), LogScope::app(&a.id))),
            (Tab::Failures, pane) => {
                let function = self.selected_function()?;
                let failure = self.failures().get(self.detail_cursor.selected);
                Some(match failure {
                    Some(failure) if pane == Pane::Detail => of_call(function, failure),
                    _ => of_function(function),
                })
            }
            (Tab::Containers, _) => self.selected_container().map(|c| {
                let scope = LogScope {
                    container_id: Some(c.id.clone()),
                    ..LogScope::app(&c.app_id)
                };
                (format!("{} › {}", c.app, c.id), scope)
            }),
        }
    }
}

/// A window Modal can count calls over.
pub fn window_span(text: &str) -> Option<Duration> {
    parse_span(text).filter(|s| *s <= MAX_STATS_WINDOW)
}
