//! The assistant's pane, and what the assistant may ask of the TUI.
//!
//! Bcode and the tools are in `bmodal_assistant` (feature `assistant`). Here
//! is what only the TUI knows: what is on screen, how to show something, and
//! asking the user before a write. [`Backend`] stands for the connection, so
//! that the rest is the same without the feature.

use std::fmt::Write as _;
use std::time::Duration;

use bmodal_assistant_models::{
    AssistantEvent, ConversationSummary, HostQuery, HostRequest, ModelChoice, Place, Transcript,
    TranscriptItem, TurnContext, View, Write,
};
use bmodal_client::format::log_time;
use bmodal_theme::Tone;
use bmux_tui_runtime::{SubscriptionKey, Update};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::field::TextField;
use crate::keymap::Action;
use crate::msg::Msg;
use crate::panes::PaneId;
use crate::state::{App, Cursor, Modal, Tab};
use crate::tasks;

pub use backend::{Backend, ask, attach, shutdown};

/// Rows of the current list described to the assistant.
const ROWS: usize = 30;
/// Log lines around the selected one described to it.
const LINES: usize = 60;
/// How long the built-in Bcode may take to stop.
#[cfg_attr(not(feature = "assistant"), allow(dead_code))] // nothing to stop
const STOP: Duration = Duration::from_secs(3);

/// The connection to Bcode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Status {
    /// Not started: opening the pane does.
    #[default]
    Idle,
    /// Starting.
    Connecting,
    /// There, and which Bcode it is.
    Ready(String),
    /// Not there, and why.
    Unavailable(String),
}

/// The pane.
#[derive(Debug)]
pub struct Panel {
    /// Whether it is open.
    pub open: bool,
    /// The connection's state.
    pub status: Status,
    /// The connection.
    pub backend: Option<Backend>,
    /// The conversation.
    pub transcript: Option<Transcript>,
    /// The message being typed.
    pub field: TextField,
    /// A message sent before the connection was there.
    pub waiting: Option<String>,
    /// Rows scrolled up from the end.
    pub scroll: usize,
    /// Rows of the conversation that fit (set while drawing).
    pub height: usize,
    /// Models to choose from.
    pub models: Vec<ModelChoice>,
    /// The model chosen for this session, as [`ModelChoice::id`].
    pub model: Option<String>,
    /// Whether the model's reasoning is shown.
    pub thinking: bool,
    /// Earlier conversations (`None`: not listed yet).
    pub chats: Option<Vec<ConversationSummary>>,
    /// The conversation that pressing delete again deletes.
    pub deleting: Option<String>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            open: false,
            status: Status::default(),
            backend: None,
            transcript: None,
            field: TextField::new("Ask about what you see"),
            waiting: None,
            scroll: 0,
            height: 0,
            models: Vec::new(),
            model: None,
            thinking: false,
            chats: None,
            deleting: None,
        }
    }
}

impl Panel {
    /// Whether it is answering.
    pub fn is_busy(&self) -> bool {
        self.transcript.as_ref().is_some_and(|t| t.turn_active)
    }

    /// The tool use waiting for the user.
    pub fn permission(&self) -> Option<&str> {
        let items = &self.transcript.as_ref()?.items;
        items.iter().rev().find_map(|item| match item {
            TranscriptItem::Permission { request_id, .. } => Some(request_id.as_str()),
            _ => None,
        })
    }
}

/// Where the assistant waits to hear how a write went. Dropping it says that
/// the user declined, however the question went away.
#[derive(Debug)]
pub struct Answer(Option<oneshot::Sender<Result<Value, String>>>);

impl Answer {
    /// Say how it went.
    pub fn send(mut self, result: Result<Value, String>) {
        if let Some(reply) = self.0.take() {
            let _ = reply.send(result);
        }
    }

    /// Whether the assistant stopped waiting.
    pub fn is_forgotten(&self) -> bool {
        self.0.as_ref().is_none_or(oneshot::Sender::is_closed)
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(reply) = self.0.take() {
            let _ = reply.send(Err("the user declined; nothing was changed".to_owned()));
        }
    }
}

/// Something to ask of Bcode.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    /// Answer a message.
    Submit {
        /// The message.
        text: String,
        /// What goes along with it.
        context: TurnContext,
        /// With which model (`None`: Bcode's default).
        model: Option<Box<ModelChoice>>,
        /// How hard to think.
        effort: Option<String>,
    },
    /// Stop answering.
    Stop,
    /// Allow a tool use, or do not.
    Resolve(String, bool),
    /// Start over.
    New,
    /// List earlier conversations.
    Chats,
    /// Open one.
    Open(String),
    /// Delete one.
    Delete(String),
    /// Disconnect.
    Close,
}

#[cfg(feature = "assistant")]
mod backend {
    use bmodal_assistant::Assistant;
    use bmodal_assistant_models::{AssistantEvent, Place};
    use bmodal_config::AssistantConfig;
    use tokio::sync::mpsc;

    use super::{Request, STOP};

    /// A connection to Bcode.
    #[derive(Debug, Clone)]
    pub struct Backend(Assistant);

    impl Backend {
        /// Work somewhere else from now on.
        pub fn set_place(&self, place: Place) {
            self.0.tools().set_place(place);
        }
    }

    pub async fn attach(
        place: Place,
        config: &AssistantConfig,
    ) -> Result<(Backend, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        let (assistant, events) = bmodal_assistant::attach(place, config).await?;
        Ok((Backend(assistant), events))
    }

    pub async fn ask(backend: Backend, request: Request) -> Result<(), String> {
        let assistant = backend.0;
        match request {
            Request::Submit {
                text,
                context,
                model,
                effort,
            } => {
                let context = bmodal_assistant::context(&context);
                assistant
                    .submit(&text, context, model.as_deref(), effort.as_deref())
                    .await
                    .map(drop)
            }
            Request::Stop => assistant.cancel_turn().await,
            Request::Resolve(id, allow) => assistant.resolve_permission(&id, allow, false).await,
            Request::New => assistant.new_conversation().await.map(drop),
            Request::Chats => assistant.list_conversations().await.map(drop),
            Request::Open(id) => assistant.open_conversation(&id).await,
            Request::Delete(id) => assistant.delete_conversation(&id).await,
            Request::Close => {
                assistant.close().await;
                Ok(())
            }
        }
    }

    pub async fn shutdown() {
        bmodal_assistant::shutdown_embedded(STOP).await;
    }
}

#[cfg(not(feature = "assistant"))]
#[allow(clippy::unused_async)] // the same signatures as with the assistant
mod backend {
    use bmodal_assistant_models::{AssistantEvent, Place};
    use bmodal_config::AssistantConfig;
    use tokio::sync::mpsc;

    use super::Request;

    /// Never made: this build has no assistant.
    #[derive(Debug, Clone)]
    pub struct Backend(std::convert::Infallible);

    impl Backend {
        pub const fn set_place(&self, _place: Place) {
            match self.0 {}
        }
    }

    pub async fn attach(
        _place: Place,
        _config: &AssistantConfig,
    ) -> Result<(Backend, mpsc::UnboundedReceiver<AssistantEvent>), String> {
        Err("this bmodal was built without the assistant".to_owned())
    }

    pub async fn ask(backend: Backend, _request: Request) -> Result<(), String> {
        match backend.0 {}
    }

    pub async fn shutdown() {}
}

impl App {
    /// Where the assistant works: here.
    fn place(&self) -> Place {
        Place {
            client: self.client.clone(),
            name: self.env_name().to_owned(),
            environment: self.target.environment.clone(),
            epoch: self.epoch,
            window: self.window.clone(),
            offset: self.offset,
        }
    }

    /// Tell the assistant when where it works has changed.
    pub fn assistant_follows(&self) {
        if let Some(backend) = &self.assistant.backend {
            backend.set_place(self.place());
        }
    }

    /// Open the assistant, go to it, or close it when it has the keyboard.
    pub fn toggle_assistant(&mut self) -> Update<Msg> {
        if self.assistant.open && self.pane == PaneId::Assistant {
            return self.close(PaneId::Assistant);
        }
        if self.config.assistant.disabled {
            return self.say(
                "the assistant is off ([assistant] disabled = true)",
                Tone::Info,
            );
        }
        self.modal = None;
        self.assistant.open = true;
        self.go_to(PaneId::Assistant);
        self.start_assistant()
    }

    /// Connect, unless that is done or under way.
    fn start_assistant(&mut self) -> Update<Msg> {
        match self.assistant.status {
            Status::Connecting | Status::Ready(_) => Update::redraw(),
            Status::Idle | Status::Unavailable(_) => {
                self.assistant.status = Status::Connecting;
                let start = tasks::assistant(self.place(), self.config.assistant.clone());
                Update::redraw().with_subscription(start)
            }
        }
    }

    /// Its settings changed: connect again with the new ones.
    pub fn restart_assistant(&mut self) -> Update<Msg> {
        let was_open = self.assistant.open && !self.config.assistant.disabled;
        let old = std::mem::take(&mut self.assistant);
        self.assistant.field = old.field;
        let mut update =
            Update::redraw().cancel_subscription(SubscriptionKey::new(tasks::ASSISTANT));
        if let Some(backend) = old.backend {
            update = update.with_command(tasks::ask(backend, Request::Close));
        }
        if was_open {
            self.assistant.open = true;
            return update.merge(self.start_assistant());
        }
        update
    }

    /// Ask something of Bcode, once it is there.
    fn ask_bcode(&mut self, request: Request) -> Update<Msg> {
        match (&self.assistant.backend, &self.assistant.status) {
            (Some(backend), _) => {
                Update::redraw().with_command(tasks::ask(backend.clone(), request))
            }
            (None, Status::Unavailable(why)) => {
                let why = why.clone();
                self.say(why, Tone::Warning)
            }
            (None, _) => self.say("the assistant is still starting", Tone::Info),
        }
    }

    /// The model to use: the one picked, or else the configured one.
    pub fn assistant_model(&self) -> Option<&ModelChoice> {
        let id = self
            .assistant
            .model
            .as_ref()
            .or(self.config.assistant.model.as_ref())?;
        self.assistant.models.iter().find(|m| m.id() == *id)
    }

    fn submit(&mut self, text: String) -> Update<Msg> {
        self.assistant.scroll = 0;
        if self.assistant.backend.is_none() {
            self.assistant.waiting = Some(text);
            return self.start_assistant();
        }
        let model = self.assistant_model().cloned();
        // Only a model that offers the effort can be asked for it.
        let effort = self.config.assistant.effort.clone().filter(|effort| {
            let known = model.as_ref().map(|m| &m.efforts);
            known.is_some_and(|efforts| efforts.contains(effort))
        });
        self.ask_bcode(Request::Submit {
            text,
            context: self.turn_context(),
            model: model.map(Box::new),
            effort,
        })
    }

    /// Run one of the assistant's actions.
    pub fn run_in_assistant(&mut self, action: Action) -> Update<Msg> {
        let page = self.assistant.height.saturating_sub(1).max(1);
        match action {
            Action::AssistantSend => {
                let text = self.assistant.field.value().trim().to_owned();
                if text.is_empty() || self.assistant.waiting.is_some() {
                    return Update::none();
                }
                self.assistant.field.clear();
                self.submit(text)
            }
            Action::AssistantLeave if self.assistant.is_busy() => self.ask_bcode(Request::Stop),
            Action::AssistantLeave => {
                self.go_to(self.tab.main());
                Update::redraw()
            }
            Action::AssistantAllow | Action::AssistantDeny => {
                let Some(id) = self.assistant.permission().map(str::to_owned) else {
                    return Update::none();
                };
                self.ask_bcode(Request::Resolve(id, action == Action::AssistantAllow))
            }
            Action::AssistantNew => {
                self.assistant.transcript = None;
                self.assistant.scroll = 0;
                self.ask_bcode(Request::New)
            }
            Action::AssistantChats => {
                self.assistant.deleting = None;
                let update = self.ask_bcode(Request::Chats);
                if self.assistant.backend.is_some() {
                    self.modal = Some(Modal::Chats(Cursor::default()));
                }
                update
            }
            Action::AssistantModel => {
                let chosen = self.assistant_model().map(ModelChoice::id);
                let at = |id| self.assistant.models.iter().position(|m| m.id() == id);
                self.modal = Some(Modal::Models(Cursor {
                    selected: chosen.and_then(at).map_or(0, |at| at + 1),
                    ..Cursor::default()
                }));
                Update::redraw()
            }
            Action::AssistantThinking => {
                self.assistant.thinking = !self.assistant.thinking;
                Update::redraw()
            }
            Action::AssistantUp => self.scroll_assistant(-1),
            Action::AssistantDown => self.scroll_assistant(1),
            Action::AssistantPageUp => {
                self.scroll_assistant(isize::try_from(page).map_or(-1, |page| -page))
            }
            Action::AssistantPageDown => self.scroll_assistant(isize::try_from(page).unwrap_or(1)),
            Action::AssistantClose => self.close(PaneId::Assistant),
            _ => Update::none(),
        }
    }

    /// Scroll the conversation (its length is known only when it is drawn,
    /// which also stops it at the top).
    pub const fn scroll_assistant(&mut self, rows: isize) -> Update<Msg> {
        let scroll = &mut self.assistant.scroll;
        *scroll = scroll.saturating_add_signed(rows.saturating_neg());
        Update::redraw()
    }

    /// Choose a row of the list of models: Bcode's default, then each.
    pub fn choose_model(&mut self, row: usize) -> Update<Msg> {
        let model = row
            .checked_sub(1)
            .and_then(|i| self.assistant.models.get(i));
        // An empty name stands for the default, over a configured one.
        self.assistant.model = Some(model.map_or_default(ModelChoice::id));
        Update::redraw()
    }

    /// Open the conversation in a row of the list.
    pub fn choose_chat(&mut self, row: usize) -> Update<Msg> {
        let chats = self.assistant.chats.iter().flatten();
        let Some(id) = chats.map(|c| c.session_id.clone()).nth(row) else {
            return Update::redraw();
        };
        self.assistant.scroll = 0;
        self.ask_bcode(Request::Open(id))
    }

    /// Delete the selected conversation, the second time it is asked for.
    pub fn delete_chat(&mut self) -> Update<Msg> {
        let Some(Modal::Chats(cursor)) = &self.modal else {
            return Update::none();
        };
        let chats = self.assistant.chats.iter().flatten();
        let Some(id) = chats.map(|c| c.session_id.clone()).nth(cursor.selected) else {
            return Update::none();
        };
        if self.assistant.deleting.as_ref() != Some(&id) {
            self.assistant.deleting = Some(id);
            return Update::redraw();
        }
        self.assistant.deleting = None;
        let current = self.assistant.transcript.as_ref();
        if current.is_some_and(|t| t.session_id == id) {
            self.assistant.transcript = None;
        }
        self.ask_bcode(Request::Delete(id))
    }

    /// Connecting finished.
    pub fn on_assistant_attached(&mut self, result: Result<Backend, String>) -> Update<Msg> {
        match result {
            Ok(backend) => {
                self.assistant.backend = Some(backend);
                // It may have changed while connecting.
                self.assistant_follows();
                let waiting = self.assistant.waiting.take();
                waiting.map_or_else(Update::redraw, |text| self.submit(text))
            }
            Err(why) => {
                self.assistant.status = Status::Unavailable(why);
                self.give_back();
                Update::redraw()
            }
        }
    }

    /// Put a message that could not be sent back into the text box.
    fn give_back(&mut self) {
        if let Some(text) = self.assistant.waiting.take()
            && self.assistant.field.is_empty()
        {
            self.assistant.field.set(&text);
        }
    }

    /// The assistant reports something.
    pub fn on_assistant(&mut self, event: AssistantEvent) -> Update<Msg> {
        match event {
            AssistantEvent::Ready { runtime, models } => {
                self.assistant.status = Status::Ready(runtime);
                self.assistant.models = models;
                let wanted = self.config.assistant.model.clone();
                if let Some(id) = wanted.filter(|_| self.assistant_model().is_none()) {
                    let text = format!("Bcode has no model {id} ([assistant] model)");
                    return self.say(text, Tone::Warning);
                }
            }
            AssistantEvent::Unavailable(why) => {
                self.assistant.status = Status::Unavailable(why);
                self.assistant.backend = None;
            }
            AssistantEvent::Transcript(transcript) => {
                let before = self.assistant.permission().map(str::to_owned);
                self.assistant.transcript = Some(transcript);
                let now = self.assistant.permission();
                if now.is_some() && now != before.as_deref() && !self.assistant.open {
                    let key = self.keymap.key(Action::Assistant).unwrap_or_default();
                    let text = format!("the assistant is waiting for you ({key})");
                    return self.say(text, Tone::Warning);
                }
            }
            AssistantEvent::Conversations(chats) => {
                if let Some(Modal::Chats(cursor)) = &mut self.modal {
                    cursor.move_by(0, chats.len());
                }
                self.assistant.chats = Some(chats);
            }
            AssistantEvent::Host(request) => return self.answer(request),
            AssistantEvent::ClaimLost(_) => {
                let text = "another bmodal took over the conversation";
                return self.say(text, Tone::Warning);
            }
            AssistantEvent::Error(e) => return self.say(format!("assistant: {e}"), Tone::Error),
        }
        Update::redraw()
    }

    /// Answer one of its tools.
    fn answer(&mut self, request: HostRequest) -> Update<Msg> {
        let HostRequest { query, reply } = request;
        let elsewhere = "the user switched to another environment meanwhile; read again";
        match query {
            HostQuery::Screen => {
                let mut screen = self.screen_summary();
                screen["text"] = json!(self.focus_text());
                let _ = reply.send(Ok(screen));
                Update::none()
            }
            HostQuery::Open { epoch, .. } | HostQuery::Write { epoch, .. }
                if epoch != self.epoch =>
            {
                let _ = reply.send(Err(elsewhere.to_owned()));
                Update::none()
            }
            HostQuery::Open { view, .. } => match self.show_view(view) {
                Ok(update) => {
                    let _ = reply.send(Ok(json!("it is on screen")));
                    update
                }
                Err(why) => {
                    let _ = reply.send(Err(why));
                    Update::none()
                }
            },
            HostQuery::Write { write, .. } => self.ask_for_assistant(write, reply),
        }
    }

    /// Ask the user about a write the assistant wants. Its name always has
    /// to be typed: the question may come up while the user is typing.
    fn ask_for_assistant(
        &mut self,
        write: Write,
        reply: oneshot::Sender<Result<Value, String>>,
    ) -> Update<Msg> {
        if self.target.read_only {
            let _ = reply.send(Err(
                "bmodal is read-only here: nothing was changed".to_owned()
            ));
            return self.say("read-only: nothing was changed", Tone::Warning);
        }
        if matches!(self.modal, Some(Modal::Confirm { .. })) {
            let _ = reply.send(Err(
                "the user is still answering another question; ask again later".to_owned(),
            ));
            return Update::none();
        }
        self.ask(write, Some(Answer(Some(reply))))
    }

    /// Show something, leaving the keyboard where it is if the assistant has
    /// it.
    fn show_view(&mut self, view: View) -> Result<Update<Msg>, String> {
        if matches!(self.modal, Some(Modal::Confirm { .. })) {
            return Err("the user is answering a question; try again later".to_owned());
        }
        let asking = self.pane == PaneId::Assistant;
        let filtered = |app: &mut Self, tab: Tab, filter: &str| {
            app.screens[tab.index()].filter.set(filter);
            app.show(tab)
        };
        let update = match view {
            View::Apps(filter) => filtered(self, Tab::Apps, &filter),
            View::Failures(filter) => filtered(self, Tab::Failures, &filter),
            View::Containers(filter) => filtered(self, Tab::Containers, &filter),
            View::App(id) => {
                let known = self.apps.data.iter().flatten().any(|a| a.id == id);
                if !known && self.apps.data.is_some() {
                    return Err("that app is not in bmodal's list".to_owned());
                }
                self.screens[Tab::Apps.index()].selected = Some(id);
                filtered(self, Tab::Apps, "")
            }
            View::Log { title, scope } => {
                self.modal = None;
                self.show_log(title, scope)
            }
        };
        // Where there is room for one pane only, show it instead.
        if asking && !self.panes.one_at_a_time() {
            self.go_to(PaneId::Assistant);
        }
        Ok(update)
    }

    /// What goes along with a message.
    fn turn_context(&self) -> TurnContext {
        TurnContext {
            screen: self.screen_summary(),
            focus: self.focus_text(),
        }
    }

    /// What is on screen.
    fn screen_summary(&self) -> Value {
        let top = self.cursor(self.tab.main()).top;
        let rows: Vec<Value> = match self.tab {
            Tab::Apps => {
                let apps = self.shown_apps().into_iter().skip(top).take(ROWS);
                apps.map(|a| {
                    let state = a.state.label();
                    json!({"id": a.id, "name": a.name, "state": state, "containers": a.containers})
                })
                .collect()
            }
            Tab::Failures => {
                let functions = self.shown_functions().into_iter().skip(top).take(ROWS);
                functions.map(|f| json!(f)).collect()
            }
            Tab::Containers => {
                let containers = self.shown_containers().into_iter().skip(top).take(ROWS);
                containers
                    .map(|c| json!({"id": c.id, "app": c.app, "app_id": c.app_id}))
                    .collect()
            }
        };
        let selected = match self.tab {
            Tab::Apps => {
                let app = self.selected_app();
                app.map(|a| {
                    let functions: Vec<_> = self.functions().iter().take(ROWS).collect();
                    json!({"app": a.name, "id": a.id, "functions": functions})
                })
            }
            Tab::Failures => {
                let function = self.selected_function();
                function.map(|f| {
                    let calls = self.failures().iter();
                    let calls: Vec<_> = calls
                        .map(|c| json!({"id": c.call.id, "error": c.error}))
                        .collect();
                    json!({"function": f, "failed_calls": calls})
                })
            }
            Tab::Containers => {
                let container = self.selected_container();
                container.map(|c| json!({"container": c.id, "app": c.app}))
            }
        };
        json!({
            "workspace": self.workspace,
            "environment": self.env_name(),
            "modal_environment": self.target.environment,
            "protected": self.is_protected(),
            "read_only": self.target.read_only,
            "screen": format!("{:?}", self.tab).to_lowercase(),
            "calls_counted_over": self.window,
            "filter": self.screen().filter.value(),
            "rows": rows,
            "rows_in_all": self.row_ids().len(),
            "selected": selected,
            "open_traceback": self.traceback.as_ref().map(|t| &t.failure.call.id),
            "open_log": self.log.as_ref().map(|l| &l.title),
        })
    }

    /// The text being looked at: the traceback, and the log around the
    /// selected line.
    fn focus_text(&self) -> Option<String> {
        let mut out = String::new();
        if let Some(traceback) = self
            .traceback
            .as_ref()
            .filter(|_| self.tab == Tab::Failures)
        {
            let _ = writeln!(out, "traceback of {}:", traceback.failure.call.id);
            for line in &traceback.failure.traceback {
                let _ = writeln!(out, "{line}");
            }
        }
        if let Some(log) = &self.log {
            let _ = writeln!(out, "log of {}:", log.title);
            let first = log.selected.saturating_sub(LINES);
            for line in (first..=log.selected).filter_map(|i| log.line(i)) {
                let time = log_time(line.time, self.offset);
                let _ = writeln!(out, "{time} {} {}", line.source.label(), line.text);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}
