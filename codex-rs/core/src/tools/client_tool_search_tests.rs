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

#[test]
fn an_argument_error_from_a_deferred_tool_carries_its_full_definition() {
    // Qwen calls a stub it never loaded with guessed arguments (seen live: request_user_input's
    // options sent in another shape); the refusal gives the definition a search would have.
    let message = with_definition("failed to parse function arguments", &browser_namespace());
    let (head, definition) = message
        .split_once("\n\n")
        .expect("the error, then the definition");
    assert_eq!(head, "failed to parse function arguments");
    let json_start = definition.find('{').expect("the definition's JSON");
    let loaded: serde_json::Value =
        serde_json::from_str(&definition[json_start..]).expect("JSON as tool_search gives it");
    let names: Vec<&str> = loaded["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        vec![
            "mcp__witlex_browser__browser",
            "mcp__witlex_browser__computer"
        ]
    );
    assert_eq!(
        loaded["tools"][0]["parameters"]["required"],
        json!(["code"])
    );
    assert!(loaded["tools"][0].get("defer_loading").is_none());
}

fn questions_namespace() -> ToolSpec {
    let option = JsonSchema::object(
        BTreeMap::from([("label".to_string(), JsonSchema::string(None))]),
        Some(vec!["label".to_string()]),
        Some(false.into()),
    );
    let question = JsonSchema::object(
        BTreeMap::from([
            ("question".to_string(), JsonSchema::string(None)),
            ("options".to_string(), JsonSchema::array(option, None)),
        ]),
        Some(vec!["question".to_string()]),
        Some(false.into()),
    );
    ToolSpec::Namespace(ResponsesApiNamespace {
        name: "message_user".to_string(),
        description: "Ask the user questions.".to_string(),
        tools: vec![ResponsesApiNamespaceTool::Function(ResponsesApiTool {
            name: "request_user_input".to_string(),
            description: "Request user input.".to_string(),
            strict: false,
            defer_loading: Some(true),
            parameters: JsonSchema::object(
                BTreeMap::from([
                    ("questions".to_string(), JsonSchema::array(question, None)),
                    ("note".to_string(), JsonSchema::string(None)),
                ]),
                Some(vec!["questions".to_string()]),
                Some(false.into()),
            ),
            output_schema: None,
        })],
    })
}

#[test]
fn a_deferred_tool_s_stringified_structured_arguments_are_decoded_by_its_real_schema() {
    // Seen live: Qwen generates a deferred tool's arguments against its open stub even after
    // loading it, so `questions` (an array) arrived as a JSON string — at every level.
    let arguments = json!({
        "questions": json!([{
            "question": "Which colour?",
            "options": json!([{ "label": "Red" }, { "label": "Blue" }]).to_string(),
        }]).to_string(),
        "note": "[kept as text]",
    })
    .to_string();
    let decoded =
        decode_stringified_arguments(&arguments, &questions_namespace(), "request_user_input")
            .expect("decoded");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&decoded).expect("JSON"),
        json!({
            "questions": [{
                "question": "Which colour?",
                "options": [{ "label": "Red" }, { "label": "Blue" }],
            }],
            "note": "[kept as text]",
        })
    );
}

#[test]
fn arguments_already_in_shape_or_not_json_are_left_for_the_handler() {
    let spec = questions_namespace();
    let in_shape = json!({ "questions": [{ "question": "Which colour?" }] }).to_string();
    assert_eq!(
        decode_stringified_arguments(&in_shape, &spec, "request_user_input"),
        None
    );
    let not_json = json!({ "questions": "[{ not json" }).to_string();
    assert_eq!(
        decode_stringified_arguments(&not_json, &spec, "request_user_input"),
        None
    );
    let wrong_type =
        json!({ "questions": "{\"question\": \"an object, not a list\"}" }).to_string();
    assert_eq!(
        decode_stringified_arguments(&wrong_type, &spec, "request_user_input"),
        None
    );
    assert_eq!(
        decode_stringified_arguments(&in_shape, &spec, "another_tool"),
        None
    );
}

fn session_tool() -> ToolSpec {
    ToolSpec::Function(ResponsesApiTool {
        name: "excel".to_string(),
        description: "Run code in the session.".to_string(),
        strict: false,
        defer_loading: Some(true),
        parameters: JsonSchema::object(
            BTreeMap::from([
                ("code".to_string(), JsonSchema::string(None)),
                ("reset".to_string(), JsonSchema::boolean(None)),
                ("timeout".to_string(), JsonSchema::number(None)),
                ("page".to_string(), JsonSchema::integer(None)),
                (
                    "pages".to_string(),
                    JsonSchema::array(JsonSchema::integer(None), None),
                ),
            ]),
            Some(vec!["code".to_string()]),
            Some(false.into()),
        ),
        output_schema: None,
    })
}

#[test]
fn a_deferred_tool_s_stringified_booleans_and_numbers_are_decoded_by_its_real_schema() {
    // Seen live: the excel tool's `reset` arrived as "true" and was ignored as not `true`.
    let arguments = json!({
        "code": "42",
        "reset": "true",
        "timeout": "2.5",
        "page": "3",
        "pages": ["1", "2"],
    })
    .to_string();
    let decoded =
        decode_stringified_arguments(&arguments, &session_tool(), "excel").expect("decoded");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&decoded).expect("JSON"),
        json!({ "code": "42", "reset": true, "timeout": 2.5, "page": 3, "pages": [1, 2] })
    );
}

#[test]
fn strings_that_are_not_the_expected_scalar_are_left_for_the_handler() {
    let spec = session_tool();
    for arguments in [
        json!({ "code": "x", "reset": "yes" }),
        json!({ "code": "x", "page": "2.5" }),
        json!({ "code": "x", "timeout": "soon" }),
        json!({ "code": "x", "reset": "1" }),
        json!({ "code": "x", "reset": false, "page": 1 }),
    ] {
        assert_eq!(
            decode_stringified_arguments(&arguments.to_string(), &spec, "excel"),
            None,
            "{arguments}"
        );
    }
}

/// WitLex fork (D296): what makes a deferred tool's arguments not fit its schema.
#[test]
fn arguments_that_do_not_fit_the_schema_are_named() {
    let schema = declared_parameters(&questions_namespace(), "request_user_input")
        .expect("the tool's parameters");
    let mismatch = |arguments: Value| argument_mismatch(&arguments.to_string(), &schema);
    assert_eq!(
        mismatch(json!({"questions": [{"question": "Which?", "options": [{"label": "A"}]}]})),
        None
    );
    assert_eq!(
        mismatch(json!({"question": "Which?"})).as_deref(),
        Some("`arguments` is missing the required `questions`")
    );
    assert_eq!(
        mismatch(json!({"questions": [{"question": "Which?", "options": ["A", "B"]}]})).as_deref(),
        Some("`arguments.questions[0].options[0]` must be object (got string)")
    );
    assert_eq!(
        mismatch(json!({"questions": [], "style": "bold"})).as_deref(),
        Some("`arguments` takes no `style`")
    );
    assert_eq!(
        argument_mismatch("{\"questions\": [", &schema)
            .is_some_and(|error| error.starts_with("the arguments are not valid JSON")),
        true
    );
}

/// WitLex fork (D296): `enum`, `anyOf` (an MCP server's `Option<T>`), whole numbers written with
/// a fraction, and keywords the check does not know (left to the tool).
#[test]
fn enums_unions_and_unknown_keywords_are_judged_leniently() {
    let schema = json!({
        "type": "object",
        "properties": {
            "mode": {"type": "string", "enum": ["exact", "prefix"]},
            "limit": {"anyOf": [{"type": "integer"}, {"type": "null"}]},
            "page": {"type": "integer"},
            "filter": {"$ref": "#/$defs/filter"},
            "when": {"type": "string", "format": "date-time"},
        },
    });
    let mismatch = |arguments: Value| argument_mismatch(&arguments.to_string(), &schema);
    assert_eq!(
        mismatch(json!({"mode": "exact", "limit": null, "page": 2.0, "filter": [1], "when": "x"})),
        None
    );
    assert_eq!(mismatch(json!({"limit": 5})), None);
    assert_eq!(
        mismatch(json!({"mode": "fuzzy"})).as_deref(),
        Some("`arguments.mode` must be one of \"exact\", \"prefix\"")
    );
    assert_eq!(
        mismatch(json!({"limit": "five"})).as_deref(),
        Some("`arguments.limit` does not match any of its allowed shapes")
    );
    assert_eq!(
        mismatch(json!({"page": 2.5})).as_deref(),
        Some("`arguments.page` must be integer (got number)")
    );
}

/// WitLex fork (D296): a type Codex inferred for the Responses API where an external schema named
/// none (here, `string` for an untyped `enum`) is not held against the arguments.
#[test]
fn types_inferred_for_the_responses_api_are_not_checked() {
    let parameters =
        codex_tools::parse_dynamic_tool(&codex_protocol::dynamic_tools::DynamicToolFunctionSpec {
            name: "set_level".to_string(),
            description: "Sets the level.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {"level": {"enum": [1, 2, 3]}},
            }),
            output_schema: None,
            defer_loading: true,
        })
        .expect("schema")
        .input_schema;
    let spec = ToolSpec::Function(ResponsesApiTool {
        name: "set_level".to_string(),
        description: "Sets the level.".to_string(),
        strict: false,
        defer_loading: Some(true),
        parameters,
        output_schema: None,
    });
    let schema = declared_parameters(&spec, "set_level").expect("parameters");
    assert_eq!(argument_mismatch(r#"{"level": 2}"#, &schema), None);
    assert_eq!(declared_parameters(&spec, "another_tool"), None);
}

/// WitLex fork (D296): decoding re-serialises the arguments; an integer beyond 64 bits keeps its
/// digits (serde_json's `arbitrary_precision`, enabled for this build by `codex-tools`).
#[test]
fn decoding_keeps_integers_beyond_64_bits_exact() {
    let arguments =
        r#"{"code":"x","pages":"[1,2]","reset":"true","page":123456789012345678901234567890}"#;
    let decoded = decode_stringified_arguments(arguments, &session_tool(), "excel")
        .expect("the stringified fields are decoded");
    assert!(
        decoded.contains("123456789012345678901234567890"),
        "{decoded}"
    );
    assert!(decoded.contains(r#""pages":[1,2]"#), "{decoded}");
}

/// WitLex fork (D296): a recorded search call's arguments always go as their JSON text, so a
/// string recorded by an earlier build is still valid JSON in the request.
#[test]
fn recorded_search_arguments_go_as_json_text() {
    let mut input = vec![ResponseItem::ToolSearchCall {
        encrypted_content: None,
        id: None,
        call_id: Some("call_search".to_string()),
        status: Some("completed".to_string()),
        execution: "client".to_string(),
        arguments: json!("browser tab"),
        internal_chat_message_metadata_passthrough: None,
    }];
    input_for_request(&mut input);
    let ResponseItem::FunctionCall { arguments, .. } = &input[0] else {
        panic!("expected a function call, got {:?}", input[0]);
    };
    assert_eq!(arguments, r#""browser tab""#);
    assert_eq!(
        serde_json::from_str::<Value>(arguments).expect("valid JSON"),
        json!("browser tab")
    );
}
