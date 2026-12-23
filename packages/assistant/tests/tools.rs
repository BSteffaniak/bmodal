//! The tools as Bcode sees them. The client points at a closed local port,
//! so nothing here can reach Modal.

use std::path::PathBuf;
use std::time::Duration;

use bcode_session_bridge_assistant::testing::{Requests, scripted, tool_call};
use bcode_session_bridge_assistant::tools::{descriptors, schema};
use bcode_session_bridge_assistant::{Host, Tools as _};
use bmodal_assistant::{Assistant, ModalTools, application, context};
use bmodal_assistant_models::{AssistantEvent, HostQuery, Place, TurnContext, View};
use bmodal_client::Client;
use bmodal_client::format::Offset;
use bmodal_config::{AssistantConfig, Credentials, Profile};
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn place() -> Place {
    let profile = Profile {
        name: "test".to_owned(),
        credentials: Credentials {
            token_id: "ak-test".to_owned(),
            token_secret: "as-test".to_owned(),
        },
        server_url: "http://127.0.0.1:1".to_owned(),
        environment: None,
    };
    Place {
        client: Client::new(&profile).unwrap(),
        name: "prod".to_owned(),
        environment: Some("main".to_owned()),
        epoch: 7,
        window: "24h".to_owned(),
        offset: Offset::UTC,
    }
}

async fn tools() -> ModalTools {
    ModalTools::new(Host::new(mpsc::unbounded_channel().0), place())
}

/// Some providers reject the whole turn over one loose schema.
#[tokio::test]
async fn every_schema_passes_strict_mode() {
    for tool in descriptors("bmodal", &tools().await.specs(), u32::MAX) {
        let strict = bcode_openai_responses::strict_schema(&tool.input_schema);
        assert!(strict.is_ok(), "{}: {strict:?}", tool.name);
    }
    assert!(schema::<bool>().is_object());
}

#[tokio::test]
async fn the_instructions_name_real_tools_and_carry_the_users_notes() {
    let app = application(&AssistantConfig::default(), &["Be brief.".to_owned()]);
    assert!(app.instructions.ends_with("Be brief."));
    assert!(!app.bcode_tools.contains(&"shell.run".to_owned()));
    let specs = tools().await.specs();
    for rest in app.instructions.split("bmodal.").skip(1) {
        let end = rest.find(|c: char| !(c.is_ascii_lowercase() || c == '_'));
        let name = &rest[..end.unwrap_or(rest.len())];
        assert!(specs.iter().any(|s| s.name == name), "{name}");
    }
}

/// The answer Bcode got for the call `id`.
async fn answer(requests: &Requests, id: &str) -> Value {
    for _ in 0..500 {
        let found = requests
            .lock()
            .unwrap()
            .iter()
            .find(|r| r["op"] == "tool_result" && r["invocation_id"] == id)
            .cloned();
        if let Some(found) = found {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no answer for {id}")
}

#[tokio::test]
async fn a_turn_asks_the_tui_and_reports_what_fails() {
    let app = application(&AssistantConfig::default(), &[]);
    let (bridge, bridge_events, requests) = scripted(app, |op, _| {
        if op != "submit" {
            return Vec::new();
        }
        vec![
            tool_call("screen", "bmodal.read_screen", &json!({})),
            tool_call(
                "open",
                "bmodal.open",
                &json!({"view": "failures", "target": "orders"}),
            ),
            tool_call(
                "bad",
                "bmodal.get_app",
                &json!({"app": "x", "window": "9w"}),
            ),
            tool_call("stop", "bmodal.stop_app", &json!({"app": "orders"})),
        ]
    })
    .await;
    let (assistant, mut events) =
        Assistant::start(bridge, bridge_events, PathBuf::from("/w"), |host| {
            ModalTools::new(host, place())
        })
        .await
        .unwrap();
    let turn = TurnContext {
        screen: json!({"app": "orders"}),
        focus: Some("ValueError".to_owned()),
    };
    assistant
        .submit("why?", context(&turn), None, None)
        .await
        .unwrap();
    let mut asked = 0;
    while asked < 2 {
        let event = tokio::time::timeout(Duration::from_secs(10), events.recv()).await;
        let Some(AssistantEvent::Host(request)) = event.unwrap() else {
            continue;
        };
        asked += 1;
        let reply = match request.query {
            HostQuery::Screen => json!("the apps"),
            HostQuery::Open { epoch: 7, view } => {
                assert_eq!(view, View::Failures("orders".to_owned()));
                json!("shown")
            }
            // Without Modal there is no app to ask about.
            other => panic!("{other:?}"),
        };
        request.reply.send(Ok(reply)).unwrap();
    }
    for (id, text) in [
        ("screen", "the apps"),
        ("open", "shown"),
        ("bad", "INVALID_ARGUMENTS"),
        ("stop", "MODAL"),
    ] {
        let answer = answer(&requests, id).await.to_string();
        assert!(answer.contains(text), "{id}: {answer}");
    }
    let sent = requests.lock().unwrap().clone();
    let of = |op: &str| sent.iter().find(|r| r["op"] == op).cloned().unwrap();
    assert_eq!(
        of("create_session")["origin"]["context"]["environment"],
        "prod"
    );
    let blocks = &of("submit")["context"];
    assert_eq!(blocks[1]["request_only"], true);
}
