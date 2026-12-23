//! The whole UI, headless: keys in, frames out. The client points at a
//! closed local port and background work never runs, so nothing here can
//! reach Modal.

use bmodal_client::format::Offset;
use bmodal_client::logs::{LogLine, LogSource};
use bmodal_client::models::{
    App as ModalApp, AppState, Call, CallOutcome, Container, Deployment, Environment, Failure,
    FailureReport, FunctionStats,
};
use bmodal_client::{AppStats, Client};
use bmodal_config::{Config, Credentials, Loaded, Profile};
use bmux_keyboard::{KeyCode, KeyStroke};
use bmux_tui::buffer::Buffer;
use bmux_tui::event::{Event, MouseButton, MouseEvent, MouseEventKind};
use bmux_tui::frame::Frame;
use bmux_tui::geometry::{Point, Rect};
use bmux_tui::paint::PaintCx;
use bmux_tui_runtime::{Lifecycle, Update};

use crate::msg::Msg;
use crate::state::{App, Modal, Page};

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
    let answer = |functions| AppStats {
        app: "orders".to_owned(),
        functions,
    };
    let functions = vec![
        stats("ship", 3, 0),
        stats("pack", 0, 0),
        stats("sort", 9, 1),
    ];
    app.on_message(Msg::Stats(id, answer(Ok(functions))));
    app.on_message(Msg::Stats(id - 1, answer(Ok(vec![stats("stale", 99, 0)]))));
    app.on_message(Msg::StatsDone(id));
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
    let scope = &app.log().unwrap().scope;
    assert_eq!(scope.call_id.as_deref(), Some("fc-1"));
    assert_eq!(scope.function_id.as_deref(), Some("fu-ship"));
    press(&mut app, "esc");
    assert!(matches!(app.pages.last(), Some(Page::Failure { .. })));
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
        app.on_message(Msg::Stats(app.sweep.id, stats));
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
    app.on_message(Msg::Stats(app.sweep.id, answer("old")));
    app.on_message(Msg::StatsDone(app.sweep.id));
    press(&mut app, "r");
    app.on_message(Msg::Stats(app.sweep.id, answer("new")));
    assert_eq!(app.sweep.functions[0].function, "old");
    app.on_message(Msg::StatsDone(app.sweep.id));
    assert_eq!(app.sweep.functions[0].function, "new");
}

#[tokio::test]
async fn logs_follow_filter_and_ignore_closed_ones() {
    let mut app = started("", "");
    press(&mut app, "l");
    let id = app.log().unwrap().id;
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
    assert_eq!(app.log().unwrap().counts(), (2, 3));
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
    press(&mut app, "tab j j R");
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
        app.log().unwrap().scope.container_id.as_deref(),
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
async fn every_page_draws_at_any_size() {
    for keys in ["", "2", "3", "l", "?", "e", "X", "tab", "/"] {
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
