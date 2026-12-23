//! The whole UI, headless: keys in, frames out. The client points at a
//! closed local port and background work never runs, so nothing here can
//! reach Modal.

use bmodal_assistant_models::{
    AssistantEvent, ConversationSummary, HostQuery, HostRequest, ModelChoice, Transcript,
    TranscriptItem, View, Write,
};
use bmodal_client::feeds::FailuresEvent;
use bmodal_client::format::Offset;
use bmodal_client::logs::{LogLine, LogSource};
use bmodal_client::models::{
    App as ModalApp, AppState, Call, CallOutcome, Container, Deployment, Environment, Failure,
    FailureReport, FunctionStats,
};
use bmodal_client::{AppStats, Client};
use bmodal_config::{Config, Credentials, Loaded, Profile};
use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};
use bmux_tui::buffer::Buffer;
use bmux_tui::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::frame::Frame;
use bmux_tui::geometry::{Point, Rect};
use bmux_tui::paint::PaintCx;
use bmux_tui_runtime::{Lifecycle, Update};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::assistant::Status;
use crate::msg::Msg;
use crate::panes::PaneId;
use crate::state::{App, Modal};

fn client() -> Client {
    Client::new(&Profile {
        name: "test".to_owned(),
        credentials: Credentials {
            token_id: "ak-test".to_owned(),
            token_secret: "as-test".to_owned(),
        },
        server_url: "http://127.0.0.1:1".to_owned(),
        environment: None,
    })
    .unwrap()
}

fn config(toml: &str) -> Config {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, toml).unwrap();
    bmodal_config::load_with(&bmodal_config::LoadOptions {
        explicit: vec![path],
        ..Default::default()
    })
    .unwrap()
    .config
}

fn modal_app(id: &str, name: &str, containers: i32) -> ModalApp {
    ModalApp {
        id: id.to_owned(),
        name: name.to_owned(),
        state: AppState::Deployed,
        containers,
        created_at: 1.0,
        stopped_at: 0.0,
    }
}

fn stats(function: &str, failed: u64, container_errors: u64) -> FunctionStats {
    FunctionStats {
        app_id: "ap-orders".to_owned(),
        app: "orders".to_owned(),
        function_id: format!("fu-{function}"),
        function: function.to_owned(),
        calls: 10,
        failed,
        containers: 2,
        container_errors,
    }
}

fn failure() -> Failure {
    Failure {
        call: Call {
            id: "fc-1".to_owned(),
            outcome: CallOutcome::Failed,
            created_at: 1.0,
            started_at: 2.0,
            finished_at: 5.0,
            container_id: "ta-1".to_owned(),
            inputs: 1,
            failed_inputs: 1,
        },
        error: "ValueError: bad order".to_owned(),
        traceback: vec![
            "Traceback (most recent call last):".to_owned(),
            "  File \"orders.py\", line 7, in ship".to_owned(),
            "ValueError: bad order".to_owned(),
        ],
    }
}

/// Where a pane is on screen.
fn place(app: &App, pane: PaneId) -> Option<Rect> {
    let layout = app.panes.layout.borrow();
    let body = app.panes.body;
    let rect = layout.arrangement()?.panel(&pane)?.rect;
    Some(Rect::new(
        rect.x + body.x,
        rect.y + body.y,
        rect.width,
        rect.height,
    ))
}

fn mouse(app: &mut App, kind: MouseEventKind, x: u16, y: u16) -> Update<Msg> {
    app.on_event(&Event::Mouse(MouseEvent::new(kind, Point::new(x, y))))
}

/// Press at `from`, move to `to`, and let go there.
fn drag(app: &mut App, from: (u16, u16), to: (u16, u16)) {
    let left = MouseButton::Left;
    mouse(app, MouseEventKind::Down(left), from.0, from.1);
    // In steps, as a hand does; the first ones only start the drag.
    for i in 1..=4 {
        let step = |a: u16, b: u16| {
            u16::try_from((i32::from(a) * (4 - i) + i32::from(b) * i) / 4).unwrap()
        };
        let (x, y) = (step(from.0, to.0), step(from.1, to.1));
        mouse(app, MouseEventKind::Drag(left), x, y);
        screen(app);
    }
    mouse(app, MouseEventKind::Up(left), to.0, to.1);
    screen(app);
}

/// An app started in `env` ("" for the default) with everything loaded.
fn started(toml: &str, env: &str) -> App {
    let config = config(toml);
    let target = config.target(Some(env).filter(|e| !e.is_empty()));
    let mut app = App::new(client(), config, target, Offset::UTC).unwrap();
    app.on_message(Msg::Start);
    let environment = |name: &str, default| Environment {
        name: name.to_owned(),
        default,
    };
    let environments = vec![environment("main", true), environment("dev", false)];
    app.on_message(Msg::Environments(0, Ok(environments)));
    app.on_message(Msg::Workspace(0, Ok("acme".to_owned())));
    let apps = vec![
        modal_app("ap-orders", "orders", 3),
        modal_app("ap-billing", "billing", 0),
    ];
    app.on_message(Msg::Apps(0, Ok(apps)));
    let functions = vec![stats("ship", 2, 0), stats("pack", 0, 0)];
    app.on_message(Msg::Functions("ap-orders".to_owned(), Ok(functions)));
    let deployment = |version, can_roll_back| Deployment {
        version,
        deployed_at: 60.0,
        deployed_by: "sam".to_owned(),
        rolled_back_to: None,
        can_roll_back,
        commit: Some("0123456789abcdef".to_owned()),
        dirty: false,
    };
    let deployments = vec![deployment(2, false), deployment(1, true)];
    app.on_message(Msg::Deployments("ap-orders".to_owned(), Ok(deployments)));
    app
}

fn press(app: &mut App, keys: &str) -> Update<Msg> {
    let mut last = Update::none();
    for key in keys.split_whitespace() {
        let mut chars = key.chars();
        let code = match (key, chars.next(), chars.next()) {
            ("enter", ..) => KeyCode::Enter,
            ("esc", ..) => KeyCode::Escape,
            ("tab", ..) => KeyCode::Tab,
            (_, Some('^'), Some(c)) => {
                let ctrl = Modifiers {
                    ctrl: true,
                    ..Modifiers::NONE
                };
                let key = KeyStroke::with_modifiers(KeyCode::Char(c), ctrl);
                last = app.on_event(&Event::Key(key));
                continue;
            }
            (_, Some(c), None) => KeyCode::Char(c),
            _ => panic!("no key {key}"),
        };
        last = app.on_event(&Event::Key(KeyStroke::simple(code)));
    }
    last
}

fn screen_at(app: &mut App, width: u16, height: u16) -> String {
    let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
    {
        let mut frame = Frame::new(&mut buffer);
        crate::view::render(app, &mut PaintCx::new(&mut frame));
    }
    (0..height)
        .map(|y| buffer.row_symbols(y).unwrap_or_default() + "\n")
        .collect()
}

fn screen(app: &mut App) -> String {
    screen_at(app, 130, 30)
}

#[track_caller]
fn assert_shows(app: &mut App, texts: &[&str]) {
    let screen = screen(app);
    for text in texts {
        assert!(screen.contains(text), "no {text:?} in:\n{screen}");
    }
}

#[tokio::test]
async fn apps_show_with_functions_and_deployments() {
    let mut app = started("", "");
    assert_shows(
        &mut app,
        &[
            "acme",
            "main",
            "orders",
            "billing",
            "ship",
            "v2",
            "0123456789",
            "sam",
        ],
    );
    // Without --env, the workspace's default is what gets loaded.
    assert_eq!(app.target.environment.as_deref(), Some("main"));
}

#[tokio::test]
async fn failures_fill_in_and_lead_to_a_traceback_and_its_log() {
    let mut app = started("", "dev");
    press(&mut app, "2");
    let id = app.sweep.id;
    assert!(app.sweep.running);
    app.on_message(Msg::Failing(id, FailuresEvent::Started(1)));
    let answer = |functions| AppStats {
        app: "orders".to_owned(),
        functions,
    };
    let functions = vec![
        stats("ship", 3, 0),
        stats("pack", 0, 0),
        stats("sort", 9, 1),
    ];
    app.on_message(Msg::Failing(id, FailuresEvent::App(answer(Ok(functions)))));
    app.on_message(Msg::Failing(
        id + 1,
        FailuresEvent::App(answer(Ok(vec![stats("stale", 99, 0)]))),
    ));
    app.on_message(Msg::Failing(id, FailuresEvent::Complete));
    let names: Vec<_> = app.sweep.functions.iter().map(|f| &f.function).collect();
    assert_eq!(names, ["sort", "ship"]);

    press(&mut app, "j");
    let report = FailureReport {
        failures: vec![failure()],
        truncated: false,
    };
    // An answer for a row left behind is not shown for this one.
    app.on_message(Msg::Failures("fu-sort".to_owned(), Ok(report.clone())));
    assert_eq!(app.failures(), []);
    app.on_message(Msg::Failures("fu-ship".to_owned(), Ok(report)));
    assert_shows(&mut app, &["ValueError: bad order", "2 more failed"]);
    press(&mut app, "enter enter");
    assert_shows(
        &mut app,
        &["│   File \"orders.py\", line 7", "failed after 3s", "fc-1"],
    );
    let update = press(&mut app, "l");
    assert_eq!(update.subscriptions.len(), 1);
    let scope = &app.log.as_ref().unwrap().scope;
    assert_eq!(scope.call_id.as_deref(), Some("fc-1"));
    assert_eq!(scope.function_id.as_deref(), Some("fu-ship"));
    // The log opened beside the traceback, and closing it goes back there.
    assert_shows(&mut app, &["Traceback", "Log", "Failed calls"]);
    press(&mut app, "esc");
    assert_eq!(app.pane, PaneId::Traceback);
    press(&mut app, "esc");
    assert_eq!(app.pane, PaneId::Calls);
    assert!(app.traceback.is_none() && app.log.is_none());
}

#[tokio::test]
async fn the_worst_stays_selected_until_someone_chooses() {
    let mut app = started("", "dev");
    press(&mut app, "2");
    let arrive = |app: &mut App, name, failed| {
        let stats = AppStats {
            app: "orders".to_owned(),
            functions: Ok(vec![stats(name, failed, 0)]),
        };
        app.on_message(Msg::Failing(app.sweep.id, FailuresEvent::App(stats)));
    };
    arrive(&mut app, "first", 1);
    arrive(&mut app, "worse", 5);
    assert_eq!(app.selected_function().unwrap().function, "worse");
    press(&mut app, "j");
    arrive(&mut app, "worst", 9);
    assert_eq!(app.selected_function().unwrap().function, "first");
}

#[tokio::test]
async fn a_new_sweep_replaces_the_old_only_when_complete() {
    let mut app = started("", "dev");
    press(&mut app, "2");
    let answer = |name| AppStats {
        app: "orders".to_owned(),
        functions: Ok(vec![stats(name, 1, 0)]),
    };
    app.on_message(Msg::Failing(
        app.sweep.id,
        FailuresEvent::App(answer("old")),
    ));
    app.on_message(Msg::Failing(app.sweep.id, FailuresEvent::Complete));
    app.on_message(Msg::Failing(app.sweep.id, FailuresEvent::Started(1)));
    app.on_message(Msg::Failing(
        app.sweep.id,
        FailuresEvent::App(answer("new")),
    ));
    assert_eq!(app.sweep.functions[0].function, "old");
    app.on_message(Msg::Failing(app.sweep.id, FailuresEvent::Complete));
    assert_eq!(app.sweep.functions[0].function, "new");
}

#[tokio::test]
async fn logs_follow_filter_and_ignore_closed_ones() {
    let mut app = started("", "");
    press(&mut app, "l");
    let id = app.log.as_ref().unwrap().id;
    let line = |text: &str, source| LogLine {
        time: 1.0,
        source,
        container_id: "ta-1".to_owned(),
        call_id: String::new(),
        text: text.to_owned(),
    };
    let first = vec![
        line("shipped 1", LogSource::Stdout),
        line("late", LogSource::Stderr),
    ];
    app.on_message(Msg::LogLoaded(id, Ok(first)));
    app.on_message(Msg::LogLines(
        id,
        vec![line("shipped 2", LogSource::Stdout)],
    ));
    app.on_message(Msg::LogLines(
        id + 9,
        vec![line("other log", LogSource::Stdout)],
    ));
    assert_shows(
        &mut app,
        &["shipped 1", "late", "shipped 2", "following", "3 lines"],
    );
    assert!(!screen(&mut app).contains("other log"));
    // While typing a filter, keys are text.
    press(&mut app, "/ s h i p enter");
    assert_eq!(app.log.as_ref().unwrap().counts(), (2, 3));
    app.on_message(Msg::LogEnded(id, None));
    assert_shows(&mut app, &["finished"]);
    let update = press(&mut app, "esc");
    assert_eq!(update.cancelled_subscriptions.len(), 1);
}

#[tokio::test]
async fn read_only_never_asks() {
    for toml in ["read_only = true", "[env.dev]\nread_only = true"] {
        let mut app = started(toml, "dev");
        press(&mut app, "X");
        assert!(app.modal.is_none());
        assert_shows(&mut app, &["read-only: nothing was changed"]);
    }
}

#[tokio::test]
async fn a_protected_environment_needs_its_name() {
    // The workspace's default is protected without being configured.
    let mut app = started("", "");
    press(&mut app, "X");
    assert_shows(
        &mut app,
        &[
            "Stop app orders?",
            "Its containers are terminated",
            "Type main",
        ],
    );
    for keys in ["enter", "y enter", "m a i enter"] {
        assert!(press(&mut app, keys).commands.is_empty(), "{keys}");
        assert!(app.modal.is_some());
        press(&mut app, "esc X");
    }
    let update = press(&mut app, "m a i n enter");
    assert_eq!(update.commands.len(), 1);
    assert!(app.modal.is_none());

    // Until it is known which is the default, assume the worst.
    let settings = Config::default();
    let target = settings.target(Some("dev"));
    let app = App::new(client(), settings, target, Offset::UTC).unwrap();
    assert!(app.is_protected());
}

#[tokio::test]
async fn elsewhere_yes_is_enough_and_enter_is_not() {
    let mut app = started("", "dev");
    press(&mut app, "X");
    assert!(press(&mut app, "enter").commands.is_empty());
    assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
    assert!(press(&mut app, "n").commands.is_empty());
    assert!(app.modal.is_none());
    assert_eq!(press(&mut app, "X y").commands.len(), 1);
}

#[tokio::test]
async fn read_only_turned_on_while_asking_wins() {
    let mut app = started("", "dev");
    press(&mut app, "X");
    let loaded = Loaded {
        config: config("read_only = true"),
        ..Loaded::default()
    };
    app.on_message(Msg::Config(Box::new(Ok(loaded))));
    assert!(press(&mut app, "y").commands.is_empty());
    assert_shows(&mut app, &["read-only: nothing was changed"]);
}

#[tokio::test]
async fn rolling_back_needs_a_deployment_modal_allows() {
    let mut app = started("", "dev");
    press(&mut app, "R");
    assert!(app.modal.is_none());
    press(&mut app, "tab tab R");
    assert_shows(&mut app, &["Modal cannot roll back to that one"]);
    press(&mut app, "j R");
    assert_shows(&mut app, &["Roll orders back to v1?"]);
}

#[tokio::test]
async fn the_configuration_applies_as_it_changes() {
    let mut app = started("", "dev");
    let reload = |app: &mut App, toml: &str| {
        let loaded = Loaded {
            config: config(toml),
            ..Loaded::default()
        };
        app.on_message(Msg::Config(Box::new(Ok(loaded))))
    };
    reload(
        &mut app,
        "[ui]\ntheme = \"paper\"\nwindow = \"1h\"\n[keys.apps]\nz = \"stop\"\n",
    );
    assert_eq!((app.theme.name, app.window.as_str()), ("paper", "1h"));
    press(&mut app, "X");
    assert!(app.modal.is_none());
    press(&mut app, "z");
    assert!(app.modal.is_some());
    press(&mut app, "n");
    // A mistake keeps what worked.
    reload(&mut app, "[keys.apps]\nz = \"explode\"\n");
    assert_shows(&mut app, &["config not applied", "explode"]);
    press(&mut app, "z");
    assert!(app.modal.is_some());
}

#[tokio::test]
async fn configured_and_modal_environments_can_be_chosen() {
    let mut app = started(
        "[env.prod]\nenvironment = \"main\"\nprotected = true\n",
        "dev",
    );
    // `prod` stands in for `main`.
    assert_eq!(app.env_choices(), ["prod", "dev"]);
    let epoch = app.epoch;
    press(&mut app, "e k enter");
    assert_eq!(app.env_name(), "prod");
    assert_eq!(app.target.environment.as_deref(), Some("main"));
    // An answer for the environment left behind is dropped.
    app.on_message(Msg::Apps(epoch, Ok(vec![modal_app("ap-x", "leftover", 0)])));
    assert!(app.apps.data.is_none());
}

#[tokio::test]
async fn reloading_keeps_the_selected_row() {
    let mut app = started("", "dev");
    press(&mut app, "j");
    let apps = vec![
        modal_app("ap-new", "new", 9),
        modal_app("ap-billing", "billing", 5),
        modal_app("ap-orders", "orders", 3),
    ];
    app.on_message(Msg::Apps(app.epoch, Ok(apps)));
    assert_eq!(app.selected_app().unwrap().name, "billing");
    press(&mut app, "/ o r d enter");
    assert_eq!(app.selected_app().unwrap().name, "orders");
}

#[tokio::test]
async fn containers_and_errors_show() {
    let mut app = started("", "dev");
    press(&mut app, "3");
    app.on_message(Msg::Containers(
        app.epoch,
        Err("cannot reach Modal".to_owned()),
    ));
    assert_shows(&mut app, &["cannot reach Modal", "r tries again"]);
    let container = Container {
        id: "ta-1".to_owned(),
        app_id: "ap-orders".to_owned(),
        app: "orders".to_owned(),
        enqueued_at: 1.0,
        started_at: 0.0,
    };
    app.on_message(Msg::Containers(app.epoch, Ok(vec![container])));
    assert_shows(&mut app, &["ta-1", "pending"]);
    press(&mut app, "enter");
    assert_eq!(
        app.log.as_ref().unwrap().scope.container_id.as_deref(),
        Some("ta-1")
    );
}

#[tokio::test]
async fn clicks_select_and_run_what_they_hit() {
    let mut app = started("", "dev");
    let find = |app: &mut App, text: &str| {
        let screen = screen(app);
        let (y, line) = screen
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains(text))
            .unwrap();
        let x = line[..line.find(text).unwrap()].chars().count();
        Point::new(u16::try_from(x).unwrap(), u16::try_from(y).unwrap())
    };
    let click = |app: &mut App, at| {
        let kind = MouseEventKind::Down(MouseButton::Left);
        app.on_event(&Event::Mouse(MouseEvent::new(kind, at)))
    };
    let at = find(&mut app, "billing");
    click(&mut app, at);
    assert_eq!(app.selected_app().unwrap().name, "billing");
    let at = find(&mut app, "stop app");
    click(&mut app, at);
    // Nothing behind a question can be clicked, only answered.
    let at = find(&mut app, "orders");
    click(&mut app, at);
    assert!(app.modal.is_some());
    let at = find(&mut app, "cancel");
    click(&mut app, at);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn panes_are_dragged_anywhere_and_stacked() {
    let mut app = started("", "dev");
    screen(&mut app);
    let before = |app: &App, a, b| place(app, a).unwrap().x < place(app, b).unwrap().x;
    assert!(before(&app, PaneId::Apps, PaneId::Functions));
    // By its title, to the right edge of the functions.
    let (from, to) = (
        place(&app, PaneId::Apps).unwrap(),
        place(&app, PaneId::Functions).unwrap(),
    );
    drag(
        &mut app,
        (from.x + 3, from.y),
        (to.right() - 3, to.y + to.height / 2),
    );
    let shown = screen(&mut app);
    assert!(before(&app, PaneId::Functions, PaneId::Apps), "{shown}");

    // Onto another's title: they share a place, behind tabs.
    let (from, to) = (
        place(&app, PaneId::Deployments).unwrap(),
        place(&app, PaneId::Functions).unwrap(),
    );
    drag(&mut app, (from.x + 3, from.y), (to.x + 8, to.y));
    let stack = app.panes.layout.borrow().stack_of(&PaneId::Functions);
    assert_eq!(stack.len(), 2, "{stack:?}");
    // Nothing moved is lost by resetting.
    press(&mut app, "^w =");
    screen(&mut app);
    assert!(before(&app, PaneId::Apps, PaneId::Functions));
    assert!(place(&app, PaneId::Deployments).is_some());
}

#[tokio::test]
async fn panes_resize_minimize_maximize_and_close_from_the_keyboard() {
    let mut app = started("", "dev");
    screen(&mut app);
    let width = |app: &App| place(app, PaneId::Apps).unwrap().width;
    let start = width(&app);
    press(&mut app, "^w >");
    screen(&mut app);
    assert!(width(&app) > start);

    press(&mut app, "^w o");
    screen(&mut app);
    assert_eq!(width(&app), 130);
    assert!(place(&app, PaneId::Functions).is_none());
    // Escape first undoes that.
    press(&mut app, "esc");
    screen(&mut app);
    assert!(place(&app, PaneId::Functions).is_some());

    assert_eq!(app.pane, PaneId::Apps);
    press(&mut app, "^w c");
    assert_shows(&mut app, &["Apps can't be closed"]);
    press(&mut app, "^w l");
    assert_ne!(app.pane, PaneId::Apps);
    press(&mut app, "^w h");
    assert_eq!(app.pane, PaneId::Apps);
    press(&mut app, "tab");
    assert_eq!(app.pane, PaneId::Functions);
    press(&mut app, "^w c");
    screen(&mut app);
    assert!(place(&app, PaneId::Functions).is_none());
    // The keyboard goes to the pane that took its place.
    assert_eq!(app.pane, PaneId::Deployments);
    // Going there brings it back, as does the layout menu.
    press(&mut app, "esc enter");
    screen(&mut app);
    assert!(place(&app, PaneId::Functions).is_some());
    press(&mut app, "^w c ^w r");
    assert_shows(
        &mut app,
        &["Layout", "● Deployments", "Put every pane back"],
    );
    press(&mut app, "enter");
    screen(&mut app);
    assert!(place(&app, PaneId::Functions).is_some());

    press(&mut app, "1 ^w L");
    screen(&mut app);
    assert!(place(&app, PaneId::Apps).unwrap().x > 10);
}

#[tokio::test]
async fn a_minimized_pane_gives_up_the_keyboard_until_wanted() {
    let mut app = started("", "dev");
    screen(&mut app);
    press(&mut app, "^w z");
    screen(&mut app);
    assert_ne!(app.pane, PaneId::Apps);
    press(&mut app, "1");
    screen(&mut app);
    assert_eq!(app.pane, PaneId::Apps);
    assert!(place(&app, PaneId::Apps).unwrap().width > 20);
}

#[tokio::test]
async fn a_log_stays_open_beside_other_screens() {
    let mut app = started("", "dev");
    press(&mut app, "l");
    screen(&mut app);
    let (log, apps) = (
        place(&app, PaneId::Log).unwrap(),
        place(&app, PaneId::Apps).unwrap(),
    );
    assert!(log.y > apps.y && apps.height > 4 && log.height > apps.height);
    let update = press(&mut app, "3");
    assert_eq!(update.cancelled_subscriptions, []);
    screen(&mut app);
    assert!(place(&app, PaneId::Log).is_some() && place(&app, PaneId::Containers).is_some());
    // Its close control closes the log itself.
    press(&mut app, "tab");
    assert_eq!(app.pane, PaneId::Log);
    let shown = screen(&mut app);
    let y = usize::from(place(&app, PaneId::Log).unwrap().y);
    let title = shown.lines().nth(y).unwrap();
    let x = title.chars().position(|c| c == '×').unwrap();
    let left = MouseButton::Left;
    let (x, y) = (u16::try_from(x).unwrap(), u16::try_from(y).unwrap());
    let mut update = mouse(&mut app, MouseEventKind::Down(left), x, y);
    update = update.merge(mouse(&mut app, MouseEventKind::Up(left), x, y));
    assert!(app.log.is_none());
    assert_eq!(update.cancelled_subscriptions.len(), 1);
}

#[tokio::test]
async fn the_wheel_scrolls_what_is_under_it() {
    let mut app = started("", "dev");
    screen(&mut app);
    let at = place(&app, PaneId::Functions).unwrap();
    mouse(&mut app, MouseEventKind::ScrollDown, at.x + 4, at.y + 2);
    assert_eq!(app.pane, PaneId::Apps);
    assert_eq!(app.cursor(PaneId::Functions).selected, 1);
    assert_eq!(app.cursor(PaneId::Apps).selected, 0);
}

#[tokio::test]
async fn half_a_binding_shows_what_can_follow() {
    let mut app = started("", "dev");
    press(&mut app, "^w");
    assert_shows(&mut app, &["maximize", "move left"]);
    press(&mut app, "esc");
    assert_eq!(app.pending, []);
    // A key that does not continue it does what it always does.
    press(&mut app, "^w 3");
    assert_eq!(app.pane, PaneId::Containers);
}

#[tokio::test]
async fn a_narrow_terminal_shows_one_pane_at_a_time() {
    let mut app = started("", "dev");
    let screen = screen_at(&mut app, 80, 24);
    assert!(screen.contains("billing") && !screen.contains("pack"));
    press(&mut app, "tab");
    let screen = screen_at(&mut app, 80, 24);
    assert!(screen.contains("pack") && !screen.contains("billing"));
}

#[tokio::test]
async fn every_page_draws_at_any_size() {
    for keys in [
        "", "2", "3", "l", "?", "e", "X", "tab", "/", "^w", "^w r", "^w o", "^w z", "^k", "^k ^t",
        "^k h i",
    ] {
        for (width, height) in [(1, 1), (60, 12), (61, 13), (80, 24), (220, 60)] {
            let mut app = started("", "");
            press(&mut app, keys);
            let screen = screen_at(&mut app, width, height);
            assert_eq!(screen.lines().count(), usize::from(height));
        }
    }
}

#[tokio::test]
async fn hints_and_quitting_follow_the_keymap() {
    let mut app = started("[keys.global]\nQ = \"quit\"\n", "dev");
    assert_shows(&mut app, &["Q  quit"]);
    assert_eq!(press(&mut app, "q").lifecycle, Lifecycle::Continue);
    assert_eq!(press(&mut app, "Q").lifecycle, Lifecycle::Exit);
}

#[tokio::test]
async fn each_screen_is_listened_to_once() {
    let mut app = started("", "dev");
    assert!(app.feeds.apps.is_some() && app.feeds.failing.is_none());
    assert_eq!(press(&mut app, "2").subscriptions.len(), 1);
    assert_eq!(press(&mut app, "3").subscriptions.len(), 1);
    for key in ["1", "2", "3", "r"] {
        assert_eq!(press(&mut app, key).subscriptions.len(), 0, "{key}");
    }
    // Another window needs other counts, another environment everything.
    press(&mut app, "2");
    let before = app.sweep.id;
    assert_eq!(press(&mut app, "w").subscriptions.len(), 1);
    assert_ne!(app.sweep.id, before);
    press(&mut app, "e k");
    assert_eq!(press(&mut app, "enter").subscriptions.len(), 1);
    assert!(app.feeds.apps.is_none() && app.feeds.failing.is_some());
}

#[tokio::test]
async fn time_stands_still_when_nothing_moves() {
    let mut app = started("", "dev");
    assert!(!app.is_moving());
    press(&mut app, "T");
    assert!(app.is_moving());
    for _ in 0..100 {
        app.on_message(Msg::Tick);
    }
    assert!(!app.is_moving() && app.toast.is_none());
    press(&mut app, "r");
    assert!(app.is_moving(), "a check shows until it is answered");
    app.on_message(Msg::Apps(app.epoch, Ok(Vec::new())));
    assert!(!app.apps.loading);
}

/// What a tool asks, and where the answer arrives.
fn host(
    app: &mut App,
    query: HostQuery,
) -> (Update<Msg>, oneshot::Receiver<Result<Value, String>>) {
    let (reply, answer) = oneshot::channel();
    let request = HostRequest { query, reply };
    let update = app.on_message(Msg::Assistant(AssistantEvent::Host(request)));
    (update, answer)
}

fn stop_orders(app: &App) -> HostQuery {
    HostQuery::Write {
        epoch: app.epoch,
        write: Write::StopApp {
            app_id: "ap-orders".to_owned(),
            name: "orders".to_owned(),
        },
    }
}

#[tokio::test]
async fn the_assistant_opens_takes_what_is_typed_and_closes() {
    let mut app = started("", "dev");
    let update = press(&mut app, "^k");
    assert_eq!(update.subscriptions.len(), 1);
    assert_eq!(app.pane, PaneId::Assistant);
    assert_shows(&mut app, &["Ask about what you see", "asks you before it"]);
    // Letters bound elsewhere are text here, and a line break is a space.
    press(&mut app, "q ? X");
    app.on_event(&Event::Paste("a\r\nb".to_owned()));
    assert_eq!(app.assistant.field.value(), "q?Xa b");
    assert!(app.modal.is_none());
    // It is sent once there is someone to send it to.
    press(&mut app, "enter");
    assert_eq!(app.assistant.waiting.as_deref(), Some("q?Xa b"));
    assert_shows(&mut app, &["› q?Xa b", "Starting"]);
    app.on_message(Msg::AssistantAttached(Err("no bcode here".to_owned())));
    assert_shows(&mut app, &["no bcode here"]);
    assert_eq!(app.assistant.field.value(), "q?Xa b");
    assert_eq!(press(&mut app, "enter").subscriptions.len(), 1);
    press(&mut app, "esc");
    assert_eq!(app.pane, PaneId::Apps);
    assert!(app.assistant.open);
    press(&mut app, "^k ^k");
    assert!(!app.assistant.open && app.pane == PaneId::Apps);
}

#[tokio::test]
async fn what_the_assistant_wants_changed_needs_the_name_typed() {
    // Even where a yes would do: the question may come up in mid-sentence.
    let mut app = started("", "dev");
    press(&mut app, "^k");
    let query = stop_orders(&app);
    let (update, mut answer) = host(&mut app, query);
    assert!(update.commands.is_empty());
    assert_shows(
        &mut app,
        &["Stop app orders?", "The assistant asks", "Type dev"],
    );
    for keys in ["y", "enter", "e s enter"] {
        assert!(press(&mut app, keys).commands.is_empty(), "{keys}");
        assert!(app.modal.is_some() && answer.try_recv().is_err());
    }
    press(&mut app, "^u");
    assert_eq!(press(&mut app, "d e v enter").commands.len(), 1);
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn the_assistant_hears_that_nothing_was_changed() {
    let mut app = started("", "dev");
    let query = stop_orders(&app);
    let (_, mut answer) = host(&mut app, query);
    // Another question does not take the place of this one.
    let query = stop_orders(&app);
    let (_, second) = host(&mut app, query);
    assert!(
        second
            .await
            .unwrap()
            .unwrap_err()
            .contains("another question")
    );
    press(&mut app, "esc");
    assert!(answer.try_recv().unwrap().unwrap_err().contains("declined"));

    // Nobody waits any more: a yes does nothing.
    let query = stop_orders(&app);
    let (_, answer) = host(&mut app, query);
    drop(answer);
    assert!(press(&mut app, "d e v enter").commands.is_empty());
    assert_shows(&mut app, &["the assistant stopped waiting"]);

    // It looked in an environment that is no longer on screen.
    let query = stop_orders(&app);
    press(&mut app, "e k enter");
    let (_, mut answer) = host(&mut app, query);
    assert!(answer.try_recv().unwrap().unwrap_err().contains("switched"));
    assert!(app.modal.is_none());

    let mut app = started("read_only = true", "dev");
    let query = stop_orders(&app);
    let (_, mut answer) = host(&mut app, query);
    assert!(
        answer
            .try_recv()
            .unwrap()
            .unwrap_err()
            .contains("read-only")
    );
    assert!(app.modal.is_none());
}

#[tokio::test]
async fn switching_environments_drops_the_question() {
    let mut app = started("", "dev");
    let query = stop_orders(&app);
    let (_, mut answer) = host(&mut app, query);
    let loaded = Loaded {
        config: config("[env.dev]\nenvironment = \"main\"\n"),
        ..Loaded::default()
    };
    app.on_message(Msg::Config(Box::new(Ok(loaded))));
    assert!(app.modal.is_none());
    assert!(answer.try_recv().unwrap().is_err());
}

#[tokio::test]
async fn the_assistant_sees_and_changes_what_is_on_screen() {
    let mut app = started("", "dev");
    screen(&mut app);
    press(&mut app, "^k");
    let (_, mut answer) = host(&mut app, HostQuery::Screen);
    let screen = answer.try_recv().unwrap().unwrap();
    assert_eq!(screen["environment"], "dev");
    assert_eq!(screen["selected"]["app"], "orders");
    assert_eq!(screen["rows"].as_array().map(Vec::len), Some(2));
    assert!(!screen.to_string().contains("as-test"));

    let open = |app: &App, view| HostQuery::Open {
        epoch: app.epoch,
        view,
    };
    let query = open(&app, View::App("ap-billing".to_owned()));
    let (_, mut answer) = host(&mut app, query);
    assert!(answer.try_recv().unwrap().is_ok());
    assert_eq!(app.selected_app().unwrap().name, "billing");
    let query = open(&app, View::App("ap-other".to_owned()));
    let (_, mut answer) = host(&mut app, query);
    assert!(answer.try_recv().unwrap().is_err());
    let query = open(&app, View::Failures("ship".to_owned()));
    host(&mut app, query);
    assert_eq!(app.screen().filter.value(), "ship");
    assert_shows(&mut app, &["Failures", "Assistant"]);
    // The keyboard stays where the user is typing.
    assert_eq!(app.pane, PaneId::Assistant);
}

#[tokio::test]
async fn a_conversation_shows_with_its_questions() {
    let mut app = started("[assistant]\nmodel = \"acme/large\"\n", "dev");
    press(&mut app, "^k");
    let model = |name: &str| ModelChoice {
        provider: "acme".to_owned(),
        model: name.to_owned(),
        label: format!("Acme {name}"),
        efforts: Vec::new(),
        input_usd_per_million: None,
        output_usd_per_million: None,
    };
    app.on_message(Msg::Assistant(AssistantEvent::Ready {
        runtime: "embedded".to_owned(),
        models: vec![model("small"), model("large")],
    }));
    assert_eq!(app.assistant.status, Status::Ready("embedded".to_owned()));
    assert_shows(&mut app, &["Acme large", "chats"]);
    press(&mut app, "^t k enter");
    assert_shows(&mut app, &["Acme small"]);

    let permission = TranscriptItem::Permission {
        request_id: "p1".to_owned(),
        tool: "web.fetch".to_owned(),
        summary: "https://example.com".to_owned(),
    };
    let items = vec![
        TranscriptItem::User {
            text: "why?".to_owned(),
        },
        TranscriptItem::Reasoning {
            text: "hmm".to_owned(),
        },
        TranscriptItem::Tool {
            name: "bmodal.failed_calls".to_owned(),
            status: "done".to_owned(),
            summary: "orders ship".to_owned(),
            result: None,
        },
        TranscriptItem::Assistant {
            text: "It **ran out** of time".to_owned(),
            streaming: true,
        },
        permission,
    ];
    let transcript = Transcript {
        session_id: "s1".to_owned(),
        items,
        turn_active: true,
        ..Transcript::default()
    };
    app.on_message(Msg::Assistant(AssistantEvent::Transcript(transcript)));
    assert_shows(
        &mut app,
        &[
            "› why?",
            "✓ failed calls  orders ship",
            "ran out",
            "allow",
            "deny",
        ],
    );
    assert!(!screen(&mut app).contains("hmm"));
    if std::env::var_os("BM_SHOW").is_some() {
        println!("{}", screen(&mut app));
    }
    press(&mut app, "^r");
    assert_shows(&mut app, &["hmm"]);
    // It works on while the pane is closed.
    assert!(app.is_moving());
    press(&mut app, "^k");
    assert!(!app.is_moving() && app.assistant.permission() == Some("p1"));
}

#[tokio::test]
async fn deleting_a_conversation_takes_two_presses() {
    let mut app = started("", "dev");
    press(&mut app, "^k");
    let chat = |id: &str| ConversationSummary {
        session_id: id.to_owned(),
        title: format!("About {id}"),
        updated: 1.0,
    };
    let chats = vec![chat("one"), chat("two")];
    app.on_message(Msg::Assistant(AssistantEvent::Conversations(chats)));
    app.modal = Some(Modal::Chats(crate::state::Cursor::default()));
    press(&mut app, "x");
    assert_shows(&mut app, &["x again deletes About one"]);
    // Moving on forgets the first press.
    press(&mut app, "j x");
    assert_shows(&mut app, &["x again deletes About two"]);
    press(&mut app, "x");
    assert_eq!(app.assistant.deleting, None);
}

#[tokio::test]
async fn the_assistants_settings_apply_as_they_change() {
    let mut app = started("", "dev");
    press(&mut app, "^k h i");
    let reload = |app: &mut App, toml: &str| {
        let loaded = Loaded {
            config: config(toml),
            ..Loaded::default()
        };
        app.on_message(Msg::Config(Box::new(Ok(loaded))))
    };
    let update = reload(&mut app, "[assistant]\nruntime = \"installed\"\n");
    assert_eq!(update.subscriptions.len(), 1);
    assert!(app.assistant.open && app.assistant.field.value() == "hi");
    let update = reload(&mut app, "[assistant]\ndisabled = true\n");
    assert_eq!(update.cancelled_subscriptions.len(), 1);
    screen(&mut app);
    assert!(!app.assistant.open && app.pane == PaneId::Apps);
    assert!(press(&mut app, "^k").subscriptions.is_empty());
    assert_shows(&mut app, &["the assistant is off"]);
}
