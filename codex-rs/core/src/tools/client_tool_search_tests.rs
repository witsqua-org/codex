use super::*;
use codex_protocol::models::FunctionCallOutputBody;
use pretty_assertions::assert_eq;
use serde_json::json;

fn browser_namespace() -> ToolSpec {
    let function = |name: &str, description: &str| {
        ResponsesApiNamespaceTool::Function(ResponsesApiTool {
            name: name.to_string(),
            description: description.to_string(),
            strict: false,
            defer_loading: Some(true),
            parameters: JsonSchema::object(
                BTreeMap::from([(
                    "code".to_string(),
                    JsonSchema::string(Some("JavaScript to run.".to_string())),
                )]),
                Some(vec!["code".to_string()]),
                Some(false.into()),
            ),
            output_schema: None,
        })
    };
    ToolSpec::Namespace(ResponsesApiNamespace {
        name: "mcp__witlex_browser".to_string(),
        description: "WitLex's browser and apps.".to_string(),
        tools: vec![
            function(
                "browser",
                "Works in the person's own browser (Chrome, or Edge) through the WitLex extension.\nRuns JavaScript.",
            ),
            function(
                "computer",
                "Works in apps on this Mac (Word, Pages, Preview, WPS, Finder …) through WitLex's helper. For websites use the browser tool instead.",
            ),
        ],
    })
}

#[test]
fn deferred_tools_are_declared_as_stubs_with_open_parameters() {
    let stub = deferred_stub(&browser_namespace()).expect("stub");
    assert_eq!(
        serde_json::to_value(stub).expect("stub json"),
        json!({
            "type": "namespace",
            "name": "mcp__witlex_browser",
            "description": "WitLex's browser and apps.",
            "tools": [
                {
                    "type": "function",
                    "name": "browser",
                    "description": "Works in the person's own browser (Chrome, or Edge) through the WitLex extension. Deferred: call tool_search to load its full description and parameters before the first use.",
                    "strict": false,
                    "parameters": {"type": "object", "properties": {}, "additionalProperties": true},
                },
                {
                    "type": "function",
                    "name": "computer",
                    "description": "Works in apps on this Mac (Word, Pages, Preview, WPS, Finder …) through WitLex's helper. Deferred: call tool_search to load its full description and parameters before the first use.",
                    "strict": false,
                    "parameters": {"type": "object", "properties": {}, "additionalProperties": true},
                },
            ],
        })
    );
}

#[test]
fn first_sentence_ends_at_a_period_before_whitespace_or_a_line_break() {
    assert_eq!(
        first_sentence("Reads v1.2 files. Then more."),
        "Reads v1.2 files."
    );
    assert_eq!(
        first_sentence("\n   Spawns an agent.\n"),
        "Spawns an agent."
    );
    assert_eq!(first_sentence("One line\nsecond line."), "One line");
    assert_eq!(first_sentence("No period"), "No period");
    assert_eq!(first_sentence(""), "");
}

#[test]
fn tool_search_is_advertised_as_a_function() {
    let parameters = JsonSchema::object(
        BTreeMap::from([(
            "query".to_string(),
            JsonSchema::string(Some("Search query for deferred tools.".to_string())),
        )]),
        Some(vec!["query".to_string()]),
        Some(false.into()),
    );
    let tools = tools_for_request(&[ToolSpec::ToolSearch {
        execution: "client".to_string(),
        description: "# Tool discovery".to_string(),
        parameters,
    }]);
    assert_eq!(
        serde_json::to_value(&tools).expect("tools json"),
        json!([{
            "type": "function",
            "name": "tool_search",
            "description": "# Tool discovery",
            "strict": false,
            "parameters": {
                "type": "object",
                "properties": {"query": {"type": "string", "description": "Search query for deferred tools."}},
                "required": ["query"],
                "additionalProperties": false,
            },
        }])
    );
}

#[test]
fn search_items_go_as_a_function_call_and_its_output_with_flat_tools() {
    let loaded = serde_json::to_value(browser_namespace()).expect("namespace json");
    let mut input = vec![
        ResponseItem::ToolSearchCall {
            encrypted_content: None,
            id: None,
            call_id: Some("call_search".to_string()),
            status: Some("completed".to_string()),
            execution: "client".to_string(),
            arguments: json!({"query": "browser tab"}),
            internal_chat_message_metadata_passthrough: None,
        },
        ResponseItem::ToolSearchOutput {
            id: None,
            call_id: Some("call_search".to_string()),
            status: "completed".to_string(),
            execution: "client".to_string(),
            tools: vec![loaded],
            internal_chat_message_metadata_passthrough: None,
        },
    ];
    input_for_request(&mut input);

    let ResponseItem::FunctionCall {
        name,
        namespace,
        arguments,
        call_id,
        ..
    } = &input[0]
    else {
        panic!("expected a function call, got {:?}", input[0]);
    };
    assert_eq!(
        (
            name.as_str(),
            namespace,
            arguments.as_str(),
            call_id.as_str()
        ),
        (
            "tool_search",
            &None,
            r#"{"query":"browser tab"}"#,
            "call_search"
        )
    );
    let ResponseItem::FunctionCallOutput {
        call_id, output, ..
    } = &input[1]
    else {
        panic!("expected a function call output, got {:?}", input[1]);
    };
    assert_eq!(call_id.as_deref(), Some("call_search"));
    let FunctionCallOutputBody::Text(text) = &output.body else {
        panic!("expected text output");
    };
    let text: Value = serde_json::from_str(text).expect("output json");
    let tools = text["tools"].as_array().expect("tools");
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec![
            "mcp__witlex_browser__browser",
            "mcp__witlex_browser__computer"
        ]
    );
    assert_eq!(tools[0]["parameters"]["required"], json!(["code"]));
    assert_eq!(tools[0].get("defer_loading"), None);
}

#[test]
fn server_executed_search_items_are_left_as_they_are() {
    let call = ResponseItem::ToolSearchCall {
        encrypted_content: None,
        id: None,
        call_id: Some("call_server".to_string()),
        status: None,
        execution: "server".to_string(),
        arguments: json!({"query": "x"}),
        internal_chat_message_metadata_passthrough: None,
    };
    let mut input = vec![call.clone()];
    input_for_request(&mut input);
    assert_eq!(input, vec![call]);
}
