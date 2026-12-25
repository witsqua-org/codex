use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use codex_protocol::protocol::ThreadHistoryMode;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;
use uuid::Uuid;

use super::*;
use crate::local::test_support::test_config;
use crate::local::test_support::write_session_file_with_history_mode;

const THREAD: Uuid = Uuid::from_u128(4001);

fn rollout(home: &Path, uuid: Uuid, second: u32, lines: &[Value]) -> PathBuf {
    let path = write_session_file_with_history_mode(
        home,
        &format!("2025-01-03T13-00-{second:02}"),
        uuid,
        ThreadHistoryMode::Paginated,
    )
    .expect("write session file");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open session file");
    for (index, line) in lines.iter().enumerate() {
        let mut line = line.clone();
        line["timestamp"] = json!("2025-01-03T13:00:01Z");
        line["ordinal"] = json!(index + 1);
        writeln!(file, "{line}").expect("append line");
    }
    path
}

fn item(payload: Value) -> Value {
    json!({"type": "response_item", "payload": payload})
}

fn message(turn: &str, role: &str, parts: &[(&str, &str, Value)]) -> Value {
    item(json!({
        "type": "message", "role": role,
        "content": parts.iter().map(|(_, text, _)| json!({"type": "input_text", "text": text})).collect::<Vec<_>>(),
        "internal_chat_message_metadata_passthrough": {
            "turn_id": turn,
            "content_item_kinds": parts.iter().map(|(kind, ..)| kind).collect::<Vec<_>>(),
            "content_item_metadata": parts.iter().map(|(_, _, provenance)| json!({"provenance": provenance})).collect::<Vec<_>>(),
        },
    }))
}

fn said(turn: &str, text: &str) -> Value {
    message(
        turn,
        "user",
        &[("user.text", text, json!({"type": "user"}))],
    )
}

fn completed(turn: &str) -> Value {
    json!({"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn, "last_agent_message": null}})
}

fn started(turn: &str) -> Value {
    json!({"type": "event_msg", "payload": {"type": "task_started", "turn_id": turn, "model_context_window": null}})
}

fn turns(response: &Value) -> Vec<Value> {
    told(response)
        .iter()
        .map(|entry| entry["turnId"].clone())
        .collect()
}

async fn list(home: &Path, from: Option<&str>) -> ThreadStoreResult<Value> {
    LocalThreadStore::new(test_config(home), /*state_db*/ None)
        .list_model_input(ThreadModelInputListParams {
            thread_id: THREAD.to_string(),
            from_turn_id: from.map(str::to_owned),
            text_kinds: vec!["additional_content.goal_objective".to_owned()],
        })
        .await
        .map(|response| serde_json::to_value(response).expect("serialize response"))
}

/// The fields of each entry that say something.
fn told(response: &Value) -> Vec<Value> {
    fn set(value: &Value) -> Value {
        match value {
            Value::Object(fields) => fields
                .iter()
                .filter(|(_, value)| {
                    !value.is_null() && **value != json!(false) && **value != json!([])
                })
                .map(|(key, value)| (key.clone(), set(value)))
                .collect::<serde_json::Map<_, _>>()
                .into(),
            Value::Array(values) => values.iter().map(set).collect(),
            other => other.clone(),
        }
    }
    response["data"]
        .as_array()
        .expect("entries")
        .iter()
        .map(set)
        .collect()
}

#[tokio::test]
async fn lists_what_was_recorded_for_the_model_in_order() {
    let home = TempDir::new().expect("temp dir");
    rollout(
        home.path(),
        THREAD,
        /*second*/ 0,
        &[
            // An imported chat's: nothing says where it comes from.
            item(
                json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "imported"}]}),
            ),
            message(
                "turn-1",
                "developer",
                &[
                    (
                        "hooks.additional_context",
                        "a hook",
                        json!({"type": "harness", "hook": true}),
                    ),
                    (
                        "additional_content.goal_objective",
                        "目标 😀",
                        json!({"type": "harness"}),
                    ),
                ],
            ),
            item(json!({"type": "reasoning", "summary": []})),
            item(
                json!({"type": "function_call", "namespace": "mcp__files", "name": "read", "arguments": "{}", "call_id": "call-1"}),
            ),
            item(json!({
                "type": "function_call_output", "call_id": "call-1", "output": "12345",
                "internal_chat_message_metadata_passthrough": {"turn_id": "turn-1"},
            })),
            item(json!({
                "type": "custom_tool_call_output", "call_id": "call-2", "name": "exec",
                "output": [
                    {"type": "input_text", "text": "abc"},
                    {"type": "input_image", "image_url": "data:image/png;base64,AA=="},
                ],
                "internal_chat_message_metadata_passthrough": {"turn_id": "turn-1"},
            })),
            // A call that the engine turned away.
            item(json!({
                "type": "function_call_output", "call_id": "call-3", "output": "unsupported call: x",
                "internal_chat_message_metadata_passthrough": {
                    "turn_id": "turn-1",
                    "content_item_metadata": [{"provenance": {"type": "harness", "hook": false}}],
                },
            })),
            json!({"type": "world_state", "payload": {"full": true, "state": {}}}),
            completed("turn-1"),
        ],
    );

    let response = list(home.path(), None).await.expect("list");

    assert_eq!(
        told(&response),
        vec![
            json!({"type": "message", "role": "assistant", "parts": [{"length": 8}]}),
            json!({"type": "message", "role": "developer", "turnId": "turn-1", "parts": [
                {"kind": "hooks.additional_context", "fromHook": true, "length": 6},
                {"kind": "additional_content.goal_objective", "fromHarness": true, "length": 5, "text": "目标 😀"},
            ]}),
            json!({"type": "function_call_output", "turnId": "turn-1", "callId": "call-1", "tool": "mcp__files/read", "parts": [{"length": 5}]}),
            json!({"type": "custom_tool_call_output", "turnId": "turn-1", "callId": "call-2", "tool": "exec", "parts": [{"length": 3}, {}]}),
            json!({"type": "function_call_output", "turnId": "turn-1", "callId": "call-3", "parts": [{"fromHarness": true, "length": 19}]}),
        ]
    );
    assert_eq!(response["continued"], json!(false));
}

#[tokio::test]
async fn what_cannot_be_read_or_is_not_known_is_listed_as_such() {
    let home = TempDir::new().expect("temp dir");
    let path = rollout(
        home.path(),
        THREAD,
        /*second*/ 0,
        &[
            said("turn-1", "one"),
            json!({"type": "a_line_of_tomorrow", "payload": {"text": "new"}}),
            item(json!({"type": "an_item_of_tomorrow", "text": "new"})),
        ],
    );
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open");
    writeln!(file, "{{\"type\": \"response_item\", \"payl").expect("append damaged line");

    let types: Vec<_> = told(&list(home.path(), None).await.expect("list"))
        .iter()
        .map(|entry| entry["type"].clone())
        .collect();

    assert_eq!(types, ["message", "unreadable", "other", "unreadable"]);
}

#[tokio::test]
async fn what_was_said_last_before_hanging_up_is_listed_without_a_turn() {
    let home = TempDir::new().expect("temp dir");
    let voice = |id: &str, content: Value| {
        let mut payload = json!({"id": id, "realtime_session_id": "voice-1"});
        payload
            .as_object_mut()
            .expect("payload")
            .extend(content.as_object().expect("content").clone());
        json!({"type": "realtime_item", "payload": payload})
    };
    let saved = |id: &str, reason: &str, input: &str| {
        voice(
            id,
            json!({"type": "session_input_saved", "reason": reason, "source_event_ids": ["frame"], "input_item_id": id, "input": input}),
        )
    };
    rollout(
        home.path(),
        THREAD,
        /*second*/ 0,
        &[
            started("turn-1"),
            voice("start", json!({"type": "realtime_session_started"})),
            voice(
                "frame",
                json!({"type": "frame", "channels": {"voice_transcript": {"role": "user", "text": "spoken"}}}),
            ),
            // The receipt of an input that has an item of its own.
            saved("chunk", "chunk", "spoken"),
            said("turn-1", "spoken"),
            saved("last", "session_end", "said last"),
            voice(
                "closed",
                json!({"type": "realtime_session_closed", "outcome": "ended"}),
            ),
            started("turn-2"),
            said("turn-2", "typed"),
        ],
    );

    for (from, types) in [
        (None, vec!["message", "realtime_input", "message"]),
        (Some("turn-1"), vec!["message", "realtime_input", "message"]),
        (Some("turn-2"), vec!["message"]),
    ] {
        let response = list(home.path(), from).await.expect("list");
        let listed = told(&response);
        assert_eq!(
            listed
                .iter()
                .map(|entry| entry["type"].clone())
                .collect::<Vec<_>>(),
            types,
            "{from:?}"
        );
        if from.is_none() {
            assert_eq!(
                listed[1],
                json!({"type": "realtime_input", "parts": [{"length": 9}]})
            );
        }
    }
}

#[tokio::test]
async fn begins_with_a_turn_that_is_there() {
    let home = TempDir::new().expect("temp dir");
    rollout(
        home.path(),
        THREAD,
        /*second*/ 0,
        &[
            started("turn-1"),
            said("turn-1", "one"),
            completed("turn-1"),
            started("turn-2"),
            said("turn-2", "two"),
            completed("turn-2"),
            started("turn-3"),
            said("turn-3", "three"),
        ],
    );

    let from = list(home.path(), Some("turn-2")).await.expect("list");
    assert_eq!(
        (turns(&from), &from["continued"]),
        (vec![json!("turn-2"), json!("turn-3")], &json!(true))
    );

    let gone = list(home.path(), Some("taken back")).await.expect("list");
    assert_eq!(
        (turns(&gone), &gone["continued"]),
        (
            vec![json!("turn-1"), json!("turn-2"), json!("turn-3")],
            &json!(false)
        )
    );
}

#[tokio::test]
async fn a_turn_that_started_before_the_named_one_ended_is_listed_whole() {
    let home = TempDir::new().expect("temp dir");
    rollout(
        home.path(),
        THREAD,
        /*second*/ 0,
        &[
            started("turn-1"),
            said("turn-1", "one"),
            started("turn-2"),
            said("turn-2", "two"),
            message(
                "turn-2",
                "developer",
                &[(
                    "hooks.additional_context",
                    "a hook",
                    json!({"type": "harness", "hook": true}),
                )],
            ),
            // A stop hook of the first turn took its time.
            completed("turn-1"),
            completed("turn-2"),
        ],
    );

    assert_eq!(
        told(&list(home.path(), Some("turn-1")).await.expect("list")),
        vec![
            json!({"type": "message", "role": "user", "turnId": "turn-1", "parts": [{"kind": "user.text", "length": 3}]}),
            json!({"type": "message", "role": "user", "turnId": "turn-2", "parts": [{"kind": "user.text", "length": 3}]}),
            json!({"type": "message", "role": "developer", "turnId": "turn-2", "parts": [{"kind": "hooks.additional_context", "fromHook": true, "length": 6}]}),
        ]
    );
}

#[tokio::test]
async fn a_session_description_within_the_file_hides_nothing_before_it() {
    let home = TempDir::new().expect("temp dir");
    let path = rollout(
        home.path(),
        THREAD,
        /*second*/ 0,
        &[said("turn-1", "one")],
    );
    let text = std::fs::read_to_string(&path).expect("read session file");
    let mut head: Value =
        serde_json::from_str(text.lines().next().expect("first line")).expect("parse session meta");
    head["ordinal"] = json!(2);
    let mut after = said("turn-1", "two more");
    after["timestamp"] = json!("2025-01-03T13:00:01Z");
    after["ordinal"] = json!(3);
    std::fs::write(&path, format!("{text}{head}\n{after}\n")).expect("append lines");

    assert_eq!(
        told(&list(home.path(), None).await.expect("list")),
        vec![
            json!({"type": "message", "role": "user", "turnId": "turn-1", "parts": [{"kind": "user.text", "length": 3}]}),
            json!({"type": "message", "role": "user", "turnId": "turn-1", "parts": [{"kind": "user.text", "length": 8}]}),
        ]
    );
}

#[tokio::test]
async fn a_compaction_gives_what_it_put_in_the_place_of_the_history() {
    let home = TempDir::new().expect("temp dir");
    rollout(
        home.path(),
        THREAD,
        /*second*/ 0,
        &[
            said("turn-1", "one"),
            json!({"type": "compacted", "payload": {
                "message": "summary", "window_number": 1,
                "replacement_history": [said("turn-1", "kept")["payload"], said("turn-2", "summary")["payload"]],
            }}),
            json!({"type": "compacted", "payload": {"message": "an old one"}}),
        ],
    );

    assert_eq!(
        told(&list(home.path(), None).await.expect("list")),
        vec![
            json!({"type": "message", "role": "user", "turnId": "turn-1", "parts": [{"kind": "user.text", "length": 3}]}),
            json!({"type": "message", "role": "user", "turnId": "turn-1", "compacted": true, "parts": [{"kind": "user.text", "length": 4}]}),
            json!({"type": "message", "role": "user", "turnId": "turn-2", "compacted": true, "parts": [{"kind": "user.text", "length": 7}]}),
            json!({"type": "compacted", "compacted": true, "parts": [{"length": 10}]}),
        ]
    );
}

#[tokio::test]
async fn a_branch_begins_with_what_it_took_from_its_source() {
    let home = TempDir::new().expect("temp dir");
    let source = Uuid::from_u128(4002);
    let source_path = rollout(
        home.path(),
        source,
        /*second*/ 0,
        &[
            said("turn-1", "one"),
            completed("turn-1"),
            said("turn-2", "not taken"),
        ],
    );
    let end: usize = std::fs::read_to_string(source_path)
        .expect("read source")
        .split_inclusive('\n')
        .take(3)
        .map(str::len)
        .sum();
    let path = rollout(
        home.path(),
        THREAD,
        /*second*/ 1,
        &[said("turn-3", "three")],
    );
    let text = std::fs::read_to_string(&path).expect("read branch");
    let (head, rest) = text.split_once('\n').expect("session meta line");
    let mut head: Value = serde_json::from_str(head).expect("parse session meta");
    head["payload"]["history_base"] = json!({"thread_id": source.to_string(), "end_ordinal_exclusive": 3, "end_byte_offset": end});
    std::fs::write(&path, format!("{head}\n{rest}")).expect("write history base");

    assert_eq!(
        turns(&list(home.path(), None).await.expect("list")),
        ["turn-1", "turn-3"]
    );
}

#[tokio::test]
async fn a_thread_without_a_session_file_is_an_error() {
    let home = TempDir::new().expect("temp dir");
    assert!(matches!(
        list(home.path(), None).await,
        Err(ThreadStoreError::ThreadNotFound { .. })
    ));
}
