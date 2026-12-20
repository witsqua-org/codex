use codex_mcp::McpServerKey;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::config::Config;
use crate::session::step_context::StepContext;
use crate::session::tests::make_session_and_context;
use crate::tools::context::ToolPayload;
use crate::tools::handlers::ListMcpResourcesHandler;
use crate::tools::handlers::McpHandler;
use crate::tools::handlers::mcp_resource_spec::McpResourceToolNamespace;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::RegisteredTool;
use crate::tools::registry::ToolExposure;
use crate::tools::registry::ToolRegistry;
use crate::tools::spec_plan::append_source_tools;
use crate::tools::spec_plan::build_core_tool_registry;
use crate::tools::spec_plan::extension_tool_executors;
use crate::turn_diff_tracker::TurnDiffTracker;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionRegistry;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::ResponsesApiTool;
use codex_extension_api::ToolCall as ExtensionToolCall;
use codex_extension_api::ToolExecutor;
use codex_protocol::DEFAULT_FUNCTION_NAMESPACE;
use codex_protocol::dynamic_tools::DynamicToolFunctionSpec;
use codex_protocol::dynamic_tools::DynamicToolNamespaceSpec;
use codex_protocol::dynamic_tools::DynamicToolNamespaceTool;
use codex_protocol::dynamic_tools::DynamicToolSpec;
use codex_protocol::models::ContentItem;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::ResponseItem;
use codex_protocol::openai_models::ToolMode;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_tools::default_namespace_description;
use core_test_support::responses::strip_response_item_ids_from_json;
use pretty_assertions::assert_eq;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::ToolCall;
use super::ToolCallSource;
use super::ToolRouter;
use super::tool_log_payload;

struct ExtensionEchoContributor;

#[tokio::test]
async fn build_tool_call_retains_native_evidence_only_for_reviewed_mav2_tools() {
    for review_enabled in [false, true] {
        for namespace in [None, Some("team")] {
            let (_, mut turn) = make_session_and_context().await;
            turn.multi_agent_version = codex_protocol::protocol::MultiAgentVersion::V2;
            let config = Arc::make_mut(&mut turn.config);
            config.multi_agent_v2.tool_namespace = namespace.map(str::to_owned);
            if review_enabled {
                config
                    .features
                    .enable(codex_features::Feature::GuardianNativeMultiAgentHistory)
                    .unwrap();
            } else {
                config
                    .features
                    .disable(codex_features::Feature::GuardianNativeMultiAgentHistory)
                    .unwrap();
            }
            let step = StepContext::for_test(Arc::new(turn));
            let router = test_tool_router(&step, Vec::new(), Vec::new(), &[]);
            for (name, mutating) in [
                ("spawn_agent", true),
                ("send_message", true),
                ("followup_task", true),
                ("interrupt_agent", true),
                ("list_agents", false),
                ("wait_agent", false),
            ] {
                let item: ResponseItem = serde_json::from_value(json!({
                    "type": "function_call",
                    "id": "fc_review",
                    "call_id": "call-review",
                    "namespace": namespace,
                    "name": name,
                    "arguments": r#"{"message":"opaque-message"}"#,
                    "encrypted_content": "opaque-replay",
                    "encrypted_function_args": ["message"],
                }))
                .unwrap();
                let call = router.build_tool_call(item.clone()).unwrap().unwrap();
                assert_eq!(
                    call.native_call.as_deref(),
                    (review_enabled && mutating).then_some(&item),
                    "{name}, namespace={namespace:?}, review_enabled={review_enabled}",
                );
            }
        }
    }
}

#[test]
fn tool_log_payload_redacts_plaintext_multi_agent_messages() {
    let payload = ToolPayload::Function {
        arguments: json!({"target": "/root/worker", "message": "secret message"}).to_string(),
    };
    assert_eq!(
        tool_log_payload(&payload, &ToolCallSource::DirectPlaintextMessage),
        "[plaintext arguments]"
    );
    assert_eq!(
        tool_log_payload(&payload, &ToolCallSource::Direct),
        payload.log_payload()
    );
}

impl codex_extension_api::ToolContributor for ExtensionEchoContributor {
    fn tools(
        &self,
        _session_store: &ExtensionData,
        _thread_store: &ExtensionData,
    ) -> Vec<Arc<dyn ToolExecutor>> {
        vec![Arc::new(ExtensionEchoExecutor)]
    }
}

struct ExtensionEchoExecutor;

impl ToolExecutor for ExtensionEchoExecutor {
    fn tool_name(&self) -> ToolName {
        ToolName::namespaced("extension/", "echo")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::Namespace(ResponsesApiNamespace {
            name: "extension/".to_string(),
            description: default_namespace_description("extension/"),
            tools: vec![ResponsesApiNamespaceTool::Function(ResponsesApiTool {
                name: "echo".to_string(),
                description: "Echoes arguments through an extension tool.".to_string(),
                strict: true,
                parameters: codex_extension_api::parse_tool_input_schema(&json!({
                    "type": "object",
                    "properties": {
                        "message": { "type": "string" },
                    },
                    "required": ["message"],
                    "additionalProperties": false,
                }))
                .expect("extension schema should parse"),
                output_schema: None,
                defer_loading: None,
            })],
        })
    }

    fn handle<'a>(&'a self, call: ExtensionToolCall<'a>) -> codex_tools::ToolExecutorFuture<'a> {
        Box::pin(self.handle_call(call))
    }
}

impl ExtensionEchoExecutor {
    async fn handle_call(
        &self,
        call: ExtensionToolCall<'_>,
    ) -> Result<Box<dyn codex_tools::ToolOutput>, codex_tools::FunctionCallError> {
        let arguments: serde_json::Value =
            serde_json::from_str(call.function_arguments()?).expect("test arguments should parse");
        Ok(Box::new(codex_tools::JsonToolOutput::new(json!({
            "arguments": arguments,
            "callId": call.call_id,
            "conversationHistory": call.conversation_history.items(),
            "ok": true,
        }))) as Box<dyn codex_tools::ToolOutput>)
    }
}

fn extension_tool_test_registry() -> Arc<ExtensionRegistry<Config>> {
    let mut builder = ExtensionRegistryBuilder::new();
    builder.tool_contributor(Arc::new(ExtensionEchoContributor));
    Arc::new(builder.build())
}

fn test_tool_router(
    step_context: &StepContext,
    mcp_tools: Vec<RegisteredTool>,
    extension_tool_executors: impl IntoIterator<Item = Arc<dyn ToolExecutor>>,
    dynamic_tools: &[DynamicToolSpec],
) -> ToolRouter {
    let mut registry = build_core_tool_registry(
        step_context.turn.as_ref(),
        step_context.turn.model_info(),
        &step_context.environments,
        step_context.mcp.as_ref(),
        /*tool_suggest_candidates*/ None,
        /*wait_for_environment_tool_config*/ None,
    );
    let hosted_specs = append_source_tools(
        step_context.turn.as_ref(),
        step_context.turn.model_info(),
        &mut registry,
        mcp_tools,
        extension_tool_executors,
        dynamic_tools,
    );
    ToolRouter::from_registry(
        step_context.turn.as_ref(),
        step_context.turn.model_info(),
        registry,
        hosted_specs,
        &Default::default(),
    )
}

#[tokio::test]
async fn parallel_support_does_not_match_namespaced_local_tool_names() -> anyhow::Result<()> {
    let (session, turn) = make_session_and_context().await;
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    let router = test_tool_router(
        step_context.as_ref(),
        Vec::new(),
        Vec::new(),
        session.dynamic_tools().await.as_ref(),
    );

    let parallel_tool_name = ["exec_command"]
        .into_iter()
        .find(|name| {
            router.tool_supports_parallel(&ToolCall {
                tool_name: ToolName::plain(*name),
                call_id: "call-parallel-tool".into(),
                payload: ToolPayload::Function {
                    arguments: "{}".to_string(),
                },
                encrypted_function_args: None,
                native_call: None,
            })
        })
        .expect("test session should expose a parallel shell-like tool");

    assert_eq!(
        router
            .registered_tool(&ToolName::plain(parallel_tool_name))
            .map(|tool| tool.runtime.tool_name()),
        Some(ToolName::plain(parallel_tool_name))
    );

    assert!(!router.tool_supports_parallel(&ToolCall {
        tool_name: ToolName::namespaced("mcp__server__", parallel_tool_name),
        call_id: "call-namespaced-tool".into(),
        payload: ToolPayload::Function {
            arguments: "{}".to_string(),
        },
        encrypted_function_args: None,
        native_call: None,
    }));

    Ok(())
}

#[tokio::test]
async fn build_tool_call_uses_namespace_for_registry_name() -> anyhow::Result<()> {
    let (_, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let tool_name = "create_event".to_string();

    let call_item = ResponseItem::FunctionCall {
        status: None,
        encrypted_content: None,
        id: None,
        name: tool_name.clone(),
        namespace: Some("mcp__codex_apps__calendar".to_string()),
        arguments: "{}".to_string(),
        encrypted_function_args: Some(Vec::new()),
        call_id: "call-namespace".to_string(),
        internal_chat_message_metadata_passthrough: None,
    };
    let call = step
        .tool_router
        .build_tool_call(call_item)?
        .expect("function_call should produce a tool call");

    assert_eq!(
        call.tool_name,
        ToolName::namespaced("mcp__codex_apps__calendar", tool_name)
    );
    assert_eq!(call.call_id.as_str(), "call-namespace");
    assert_eq!(call.encrypted_function_args, Some(Vec::new()));
    assert_eq!(call.direct_source(), ToolCallSource::Direct);
    match call.payload {
        ToolPayload::Function { arguments } => {
            assert_eq!(arguments, "{}");
        }
        other => panic!("expected function payload, got {other:?}"),
    }

    Ok(())
}

#[tokio::test]
async fn build_custom_tool_call_uses_namespace_for_registry_name() -> anyhow::Result<()> {
    let (_, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    let tool_name = "exec".to_string();

    let call_item = ResponseItem::CustomToolCall {
        encrypted_content: None,
        id: None,
        status: None,
        call_id: "call-namespace".to_string(),
        name: tool_name.clone(),
        namespace: Some("mcp__python".to_string()),
        input: "print('hello')".to_string(),
        internal_chat_message_metadata_passthrough: None,
    };
    let call = step
        .tool_router
        .build_tool_call(call_item)?
        .expect("custom_tool_call should produce a tool call");

    assert_eq!(
        call,
        ToolCall {
            tool_name: ToolName::namespaced("mcp__python", tool_name),
            call_id: "call-namespace".into(),
            payload: ToolPayload::Custom {
                input: "print('hello')".to_string(),
            },
            encrypted_function_args: None,
            native_call: None,
        }
    );

    Ok(())
}

#[tokio::test]
async fn build_tool_call_normalizes_default_function_and_custom_namespaces() -> anyhow::Result<()> {
    let (_, turn) = make_session_and_context().await;
    let step = StepContext::for_test(Arc::new(turn));
    for namespace in [None, Some(""), Some(DEFAULT_FUNCTION_NAMESPACE)] {
        let function_call_item = ResponseItem::FunctionCall {
            status: None,
            encrypted_content: None,
            id: None,
            name: "lookup".to_string(),
            namespace: namespace.map(str::to_string),
            arguments: "{}".to_string(),
            encrypted_function_args: None,
            call_id: "call-function".to_string(),
            internal_chat_message_metadata_passthrough: None,
        };
        let function_call = step
            .tool_router
            .build_tool_call(function_call_item)?
            .expect("function_call should produce a tool call");
        let custom_call_item = ResponseItem::CustomToolCall {
            encrypted_content: None,
            id: None,
            status: None,
            call_id: "call-custom".to_string(),
            name: "apply_patch".to_string(),
            namespace: namespace.map(str::to_string),
            input: "patch".to_string(),
            internal_chat_message_metadata_passthrough: None,
        };
        let custom_call = step
            .tool_router
            .build_tool_call(custom_call_item)?
            .expect("custom_tool_call should produce a tool call");

        assert_eq!(
            [function_call.tool_name, custom_call.tool_name],
            [
                ToolName::namespaced(DEFAULT_FUNCTION_NAMESPACE, "lookup"),
                ToolName::namespaced(DEFAULT_FUNCTION_NAMESPACE, "apply_patch"),
            ]
        );
    }

    Ok(())
}

#[test]
fn build_tool_call_resolves_mcp_resource_namespace_after_model_switch() -> anyhow::Result<()> {
    let name = "list_mcp_resources";
    for (namespace, previous, current) in [
        (
            McpResourceToolNamespace::Functions,
            "mcp_utils",
            DEFAULT_FUNCTION_NAMESPACE,
        ),
        (
            McpResourceToolNamespace::McpUtils,
            DEFAULT_FUNCTION_NAMESPACE,
            "mcp_utils",
        ),
    ] {
        let mut registry = ToolRegistry::default();
        registry.add(ListMcpResourcesHandler::new(
            namespace, /*messages*/ None, /*include_environment_id*/ false,
        ));
        let router = ToolRouter::from_parts(
            registry,
            Vec::new(),
            ToolMode::Direct,
            BTreeMap::new(),
            /*exec_definitions*/ None,
            /*tool_namespaces_info*/ None,
            &[],
        );
        let call = router
            .build_tool_call(ResponseItem::FunctionCall {
                status: None,
                encrypted_content: None,
                id: None,
                name: name.to_string(),
                namespace: Some(previous.to_string()),
                arguments: "{}".to_string(),
                encrypted_function_args: None,
                call_id: "call-resource".to_string(),
                internal_chat_message_metadata_passthrough: None,
            })?
            .expect("function call");
        assert_eq!(call.tool_name, ToolName::namespaced(current, name));
    }
    Ok(())
}

#[tokio::test]
async fn mcp_parallel_support_uses_handler_data() -> anyhow::Result<()> {
    let (session, turn) = make_session_and_context().await;
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    let router = test_tool_router(
        step_context.as_ref(),
        vec![
            mcp_runtime(mcp_tool_info(
                "echo",
                /*supports_parallel_tool_calls*/ true,
                "mcp__echo__",
                "query_with_delay",
            )),
            RegisteredTool {
                exposure: ToolExposure::DirectModelOnly,
                ..mcp_runtime(mcp_tool_info(
                    "hello_echo",
                    /*supports_parallel_tool_calls*/ false,
                    "mcp__hello_echo__",
                    "query_with_delay",
                ))
            },
            RegisteredTool {
                exposure: ToolExposure::Hidden,
                ..mcp_runtime(mcp_tool_info(
                    "hidden_echo",
                    /*supports_parallel_tool_calls*/ true,
                    "mcp__hidden_echo__",
                    "query_with_delay",
                ))
            },
            RegisteredTool {
                exposure: ToolExposure::CodeModeOnly,
                ..mcp_runtime(mcp_tool_info(
                    "nested_echo",
                    /*supports_parallel_tool_calls*/ true,
                    "mcp__nested_echo__",
                    "query_with_delay",
                ))
            },
        ],
        Vec::new(),
        session.dynamic_tools().await.as_ref(),
    );

    let call = ToolCall {
        tool_name: ToolName::namespaced("mcp__echo__", "query_with_delay"),
        call_id: "call-handler".into(),
        payload: ToolPayload::Function {
            arguments: "{}".to_string(),
        },
        encrypted_function_args: None,
        native_call: None,
    };
    assert!(router.tool_supports_parallel(&call));
    assert_eq!(
        router
            .registered_tool(&call.tool_name)
            .map(|tool| tool.runtime.tool_name()),
        Some(call.tool_name.clone())
    );

    let different_server_call = ToolCall {
        tool_name: ToolName::namespaced("mcp__hello_echo__", "query_with_delay"),
        call_id: "call-other-server".into(),
        payload: ToolPayload::Function {
            arguments: "{}".to_string(),
        },
        encrypted_function_args: None,
        native_call: None,
    };
    assert!(!router.tool_supports_parallel(&different_server_call));
    assert_eq!(
        router
            .registered_tool(&different_server_call.tool_name)
            .map(|tool| tool.runtime.tool_name()),
        Some(different_server_call.tool_name.clone())
    );

    let hidden_call = ToolCall {
        tool_name: ToolName::namespaced("mcp__hidden_echo__", "query_with_delay"),
        call_id: "call-hidden".into(),
        payload: ToolPayload::Function {
            arguments: "{}".to_string(),
        },
        encrypted_function_args: None,
        native_call: None,
    };
    assert!(!router.tool_supports_parallel(&hidden_call));
    assert!(router.registered_tool(&hidden_call.tool_name).is_some());

    let nested_only_call = ToolCall {
        tool_name: ToolName::namespaced("mcp__nested_echo__", "query_with_delay"),
        call_id: "call-nested-only-server".into(),
        payload: ToolPayload::Function {
            arguments: "{}".to_string(),
        },
        encrypted_function_args: None,
        native_call: None,
    };
    assert!(router.tool_supports_parallel(&nested_only_call));

    Ok(())
}

#[tokio::test]
async fn tools_without_handlers_do_not_support_parallel() -> anyhow::Result<()> {
    let (session, turn) = make_session_and_context().await;
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    let router = test_tool_router(
        step_context.as_ref(),
        Vec::new(),
        Vec::new(),
        session.dynamic_tools().await.as_ref(),
    );

    assert!(!router.tool_supports_parallel(&ToolCall {
        tool_name: ToolName::plain("web_search"),
        call_id: "call-web-search".into(),
        payload: ToolPayload::Function {
            arguments: "{}".to_string(),
        },
        encrypted_function_args: None,
        native_call: None,
    }));

    Ok(())
}

#[tokio::test]
async fn specs_filter_deferred_dynamic_tools() -> anyhow::Result<()> {
    let (_, turn) = make_session_and_context().await;
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    let hidden_tool = "hidden_dynamic_tool";
    let visible_tool = "visible_dynamic_tool";
    let dynamic_tools = vec![DynamicToolSpec::Namespace(DynamicToolNamespaceSpec {
        name: "codex_app".to_string(),
        description: "Codex app tools.".to_string(),
        tools: vec![
            DynamicToolNamespaceTool::Function(DynamicToolFunctionSpec {
                name: hidden_tool.to_string(),
                description: "Hidden until discovered.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                }),
                output_schema: None,
                defer_loading: true,
            }),
            DynamicToolNamespaceTool::Function(DynamicToolFunctionSpec {
                name: visible_tool.to_string(),
                description: "Visible immediately.".to_string(),
                input_schema: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false,
                }),
                output_schema: None,
                defer_loading: false,
            }),
        ],
    })];

    let router = test_tool_router(
        step_context.as_ref(),
        Vec::new(),
        Vec::new(),
        &dynamic_tools,
    );
    let visible_specs = router.model_visible_specs();

    assert!(Arc::ptr_eq(&visible_specs, &router.model_visible_specs()));
    assert_eq!(
        namespace_function_names(&visible_specs, "codex_app"),
        vec![visible_tool.to_string()]
    );
    assert_eq!(
        router.deferred_tool_namespaces(),
        BTreeMap::from([("codex_app".to_string(), "Codex app tools.".to_string())])
    );

    let updated_router = test_tool_router(step_context.as_ref(), Vec::new(), Vec::new(), &[]);
    let updated_specs = updated_router.model_visible_specs();
    assert!(!Arc::ptr_eq(&visible_specs, &updated_specs));
    assert!(namespace_function_names(&updated_specs, "codex_app").is_empty());

    Ok(())
}

fn mcp_tool_info(
    server_name: &str,
    supports_parallel_tool_calls: bool,
    callable_namespace: &str,
    tool_name: &str,
) -> codex_mcp::ToolInfo {
    codex_mcp::ToolInfo {
        server_key: McpServerKey::unscoped(server_name),
        supports_parallel_tool_calls,
        server_origin: None,
        callable_name: tool_name.to_string(),
        callable_namespace: callable_namespace.to_string(),
        namespace_description: None,
        tool: rmcp::model::Tool::new(
            tool_name.to_string(),
            "Test MCP tool",
            Arc::new(rmcp::model::object(json!({
                "type": "object",
            }))),
        ),
        openai_file_input_optional_fields: Default::default(),
        connector_id: None,
        connector_name: None,
        plugin_display_names: Vec::new(),
    }
}

fn mcp_runtime(tool_info: codex_mcp::ToolInfo) -> RegisteredTool {
    let runtime = Arc::new(McpHandler::new(tool_info).expect("MCP tool spec should build"))
        as Arc<dyn CoreToolRuntime>;
    RegisteredTool {
        exposure: runtime.exposure(),
        native_review: Default::default(),
        runtime,
        is_trusted: false,
        model_spec: None,
    }
}

#[tokio::test]
async fn extension_tool_executors_are_model_visible_and_dispatchable() -> anyhow::Result<()> {
    let (mut session, turn) = make_session_and_context().await;
    session.services.extensions = extension_tool_test_registry();
    let turn = Arc::new(turn);
    let step_context = StepContext::for_test(Arc::clone(&turn));
    let history_item = ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: None,
        role: "user".to_string(),
        content: vec![ContentItem::InputText {
            text: "extension history".to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    };
    session
        .record_conversation_items(
            &turn,
            turn.model_info(),
            std::slice::from_ref(&history_item),
        )
        .await;
    let expected_history_item = session
        .clone_history()
        .await
        .raw_items()
        .next()
        .expect("history item")
        .clone();

    let router = test_tool_router(
        step_context.as_ref(),
        Vec::new(),
        extension_tool_executors(
            &session,
            &codex_extension_api::ExtensionData::new(turn.sub_id.clone()),
        ),
        session.dynamic_tools().await.as_ref(),
    );

    assert!(
        router.model_visible_specs().iter().any(
            |spec| matches!(spec, ToolSpec::Namespace(namespace)
            if namespace.name == "extension/"
                && namespace.tools.iter().any(|tool| matches!(
                    tool,
                    ResponsesApiNamespaceTool::Function(tool) if tool.name == "echo"
                )))
        ),
        "expected extension-provided tool to be visible to the model"
    );

    let call_item = ResponseItem::FunctionCall {
        status: None,
        encrypted_content: None,
        id: None,
        name: "echo".to_string(),
        namespace: Some("extension/".to_string()),
        arguments: json!({ "message": "hello" }).to_string(),
        call_id: "call-extension".to_string(),
        encrypted_function_args: None,
        internal_chat_message_metadata_passthrough: None,
    };
    let call = router
        .build_tool_call(call_item)?
        .expect("function_call should produce a tool call");
    let result = router
        .dispatch_tool_call_with_code_mode_result(
            Arc::new(session),
            step_context,
            CancellationToken::new(),
            Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
            call,
            ToolCallSource::Direct,
        )
        .await?;

    let response = result.into_response(/*file_backed_tool_audio*/ false).item;
    match response {
        ResponseItem::FunctionCallOutput {
            call_id, output, ..
        } => {
            assert_eq!(call_id.as_deref(), Some("call-extension"));
            let FunctionCallOutputBody::Text(text) = output.body else {
                panic!("expected text function call output")
            };
            let value: serde_json::Value =
                serde_json::from_str(&text).expect("extension tool output should be json");
            assert_eq!(
                strip_response_item_ids_from_json(value),
                strip_response_item_ids_from_json(json!({
                    "arguments": { "message": "hello" },
                    "callId": "call-extension",
                    "conversationHistory": [expected_history_item],
                    "ok": true,
                }))
            );
        }
        other => panic!("expected function call output, got {other:?}"),
    }

    Ok(())
}

fn namespace_function_names(specs: &[ToolSpec], namespace_name: &str) -> Vec<String> {
    specs
        .iter()
        .find_map(|spec| match spec {
            ToolSpec::Namespace(namespace) if namespace.name == namespace_name => Some(
                namespace
                    .tools
                    .iter()
                    .map(|tool| match tool {
                        ResponsesApiNamespaceTool::Function(tool) => tool.name.clone(),
                        ResponsesApiNamespaceTool::Custom(tool) => tool.name.clone(),
                    })
                    .collect(),
            ),
            ToolSpec::Function(_)
            | ToolSpec::Freeform(_)
            | ToolSpec::ToolSearch { .. }
            | ToolSpec::WebSearch { .. }
            | ToolSpec::Namespace(_) => None,
        })
        .unwrap_or_default()
}

/// WitLex fork (D296): a deferred tool that counts its runs, for the schema check before dispatch.
struct DeferredLookupExecutor {
    runs: Arc<std::sync::atomic::AtomicUsize>,
}

impl ToolExecutor for DeferredLookupExecutor {
    fn tool_name(&self) -> ToolName {
        ToolName::namespaced("mcp__lookup", "find")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::Namespace(ResponsesApiNamespace {
            name: "mcp__lookup".to_string(),
            description: "Lookup tools.".to_string(),
            tools: vec![ResponsesApiNamespaceTool::Function(ResponsesApiTool {
                name: "find".to_string(),
                description: "Finds a record. Searches by its key.".to_string(),
                strict: false,
                parameters: codex_extension_api::parse_tool_input_schema(&json!({
                    "type": "object",
                    "properties": {
                        "key": { "type": "string" },
                        "limit": { "type": "integer" },
                        "mode": { "type": "string", "enum": ["exact", "prefix"] },
                    },
                    "required": ["key"],
                    "additionalProperties": false,
                }))
                .expect("lookup schema should parse"),
                output_schema: None,
                defer_loading: None,
            })],
        })
    }

    fn exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn handle<'a>(&'a self, _call: ExtensionToolCall<'a>) -> codex_tools::ToolExecutorFuture<'a> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {
            Ok(
                Box::new(codex_tools::JsonToolOutput::new(json!({ "ok": true })))
                    as Box<dyn codex_tools::ToolOutput>,
            )
        })
    }
}

/// WitLex fork (D296): with `client_tool_search_as_function`, a deferred tool's arguments that do
/// not fit its real schema are answered with the error and its full definition before dispatch
/// (the tool never runs); arguments that fit run it, and its own errors carry no definition.
/// Other providers dispatch as Codex does.
#[tokio::test]
async fn a_deferred_tool_never_runs_on_arguments_that_do_not_fit_its_schema() -> anyhow::Result<()>
{
    for enabled in [Some(true), None] {
        let (session, mut turn) = make_session_and_context().await;
        crate::session::tests::update_turn_settings_for_test(&mut turn, |settings| {
            Arc::make_mut(&mut settings.model_info).supports_search_tool = true;
        });
        let mut provider_info = turn.provider.info().clone();
        provider_info.capabilities = Some(codex_model_provider_info::ModelProviderCapabilities {
            client_tool_search_as_function: enabled,
            ..Default::default()
        });
        turn.provider =
            codex_model_provider::create_model_provider(provider_info, turn.auth_manager.clone());
        let turn = Arc::new(turn);
        let session = Arc::new(session);
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let step_context = StepContext::for_test(Arc::clone(&turn));
        let router = test_tool_router(
            step_context.as_ref(),
            Vec::new(),
            vec![Arc::new(DeferredLookupExecutor {
                runs: Arc::clone(&runs),
            }) as Arc<dyn ToolExecutor>],
            &[],
        );
        let name = ToolName::namespaced("mcp__lookup", "find");
        assert!(
            router
                .registered_tool(&name)
                .is_some_and(|tool| tool.exposure.is_deferred()),
            "the test tool should be deferred"
        );

        let dispatch = |arguments: serde_json::Value| {
            let router = &router;
            let session = Arc::clone(&session);
            let step_context = Arc::clone(&step_context);
            async move {
                let call = router
                    .build_tool_call(ResponseItem::FunctionCall {
                        status: None,
                        encrypted_content: None,
                        id: None,
                        name: "find".to_string(),
                        namespace: Some("mcp__lookup".to_string()),
                        arguments: arguments.to_string(),
                        call_id: "call-find".to_string(),
                        encrypted_function_args: None,
                        internal_chat_message_metadata_passthrough: None,
                    })
                    .expect("build tool call")
                    .expect("a tool call");
                router
                    .dispatch_tool_call_with_code_mode_result(
                        session,
                        step_context,
                        CancellationToken::new(),
                        Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
                        call,
                        ToolCallSource::Direct,
                    )
                    .await
            }
        };

        for (arguments, error) in [
            (
                json!({ "query": "x" }),
                "`arguments` is missing the required `key`",
            ),
            (
                json!({ "key": 7 }),
                "`arguments.key` must be string (got number)",
            ),
            (
                json!({ "key": "a", "mode": "fuzzy" }),
                "`arguments.mode` must be one of \"exact\", \"prefix\"",
            ),
            (
                json!({ "key": "a", "extra": true }),
                "`arguments` takes no `extra`",
            ),
        ] {
            let result = dispatch(arguments.clone()).await;
            if enabled.is_some() {
                let Err(crate::function_tool::FunctionCallError::RespondToModel(message)) = result
                else {
                    panic!(
                        "{arguments}: expected an answer to the model, got {:?}",
                        result.err()
                    );
                };
                assert!(message.starts_with(error), "{arguments}: {message}");
                assert!(
                    message.contains(r#""name":"mcp__lookup__find""#),
                    "{arguments}: the full definition should follow: {message}"
                );
            } else {
                assert!(
                    result.is_ok(),
                    "{arguments}: Codex dispatches it: {:?}",
                    result.err()
                );
            }
        }
        let expected_runs = if enabled.is_some() { 0 } else { 4 };
        assert_eq!(
            runs.load(std::sync::atomic::Ordering::SeqCst),
            expected_runs
        );

        // Arguments that fit (a stringified integer decoded by the schema) run the tool.
        let result = dispatch(json!({ "key": "a", "limit": "3" })).await;
        assert!(result.is_ok(), "{:?}", result.err());
        assert_eq!(
            runs.load(std::sync::atomic::Ordering::SeqCst),
            expected_runs + 1
        );
    }
    Ok(())
}

/// WitLex fork (D296): a `tool_search` function call the search cannot run (the provider keeps it
/// a function call) is answered with the search's own error, which the runtime pairs with the
/// call; one it can run answers as a function, with the loaded tools as JSON text. For other
/// providers such a call stays unsupported (Codex's fatal error).
#[tokio::test]
async fn a_tool_search_function_call_is_answered_as_a_function() -> anyhow::Result<()> {
    for enabled in [Some(true), None] {
        let (session, mut turn) = make_session_and_context().await;
        crate::session::tests::update_turn_settings_for_test(&mut turn, |settings| {
            Arc::make_mut(&mut settings.model_info).supports_search_tool = true;
        });
        let mut provider_info = turn.provider.info().clone();
        provider_info.capabilities = Some(codex_model_provider_info::ModelProviderCapabilities {
            client_tool_search_as_function: enabled,
            ..Default::default()
        });
        turn.provider =
            codex_model_provider::create_model_provider(provider_info, turn.auth_manager.clone());
        let turn = Arc::new(turn);
        let session = Arc::new(session);
        let step_context = StepContext::for_test(Arc::clone(&turn));
        let router = test_tool_router(
            step_context.as_ref(),
            Vec::new(),
            vec![Arc::new(DeferredLookupExecutor {
                runs: Default::default(),
            }) as Arc<dyn ToolExecutor>],
            &[],
        );
        let dispatch = |arguments: &str| {
            let router = &router;
            let session = Arc::clone(&session);
            let step_context = Arc::clone(&step_context);
            let arguments = arguments.to_string();
            async move {
                let call = router
                    .build_tool_call(ResponseItem::FunctionCall {
                        status: None,
                        encrypted_content: None,
                        id: None,
                        name: "tool_search".to_string(),
                        namespace: None,
                        arguments,
                        call_id: "call-search".to_string(),
                        encrypted_function_args: None,
                        internal_chat_message_metadata_passthrough: None,
                    })
                    .expect("build tool call")
                    .expect("a tool call");
                router
                    .dispatch_tool_call_with_code_mode_result(
                        session,
                        step_context,
                        CancellationToken::new(),
                        Arc::new(tokio::sync::Mutex::new(TurnDiffTracker::new())),
                        call,
                        ToolCallSource::Direct,
                    )
                    .await
            }
        };

        if enabled.is_none() {
            assert!(matches!(
                dispatch("{}").await.err(),
                Some(crate::function_tool::FunctionCallError::Fatal(_))
            ));
            continue;
        }
        for (arguments, error) in [
            (
                "{}",
                "failed to parse function arguments: missing field `query`",
            ),
            (r#"{"query":"  "}"#, "query must not be empty"),
            (
                r#"{"query":"record","limit":0}"#,
                "limit must be greater than zero",
            ),
        ] {
            match dispatch(arguments).await.err() {
                Some(crate::function_tool::FunctionCallError::RespondToModel(message)) => {
                    assert!(message.starts_with(error), "{arguments}: {message}");
                }
                other => panic!("{arguments}: expected an answer to the model, got {other:?}"),
            }
        }
        let result = match dispatch(r#"{"query":"find a record"}"#).await {
            Ok(result) => result,
            Err(error) => panic!("the search should run: {error:?}"),
        };
        match result.into_response(/*file_backed_tool_audio*/ false).item {
            ResponseItem::FunctionCallOutput {
                call_id, output, ..
            } => {
                assert_eq!(call_id.as_deref(), Some("call-search"));
                let FunctionCallOutputBody::Text(text) = output.body else {
                    panic!("expected text output");
                };
                let loaded: serde_json::Value = serde_json::from_str(&text)?;
                assert_eq!(loaded["tools"][0]["name"], "mcp__lookup__find");
            }
            other => panic!("expected a function call output, got {other:?}"),
        }
    }
    Ok(())
}
