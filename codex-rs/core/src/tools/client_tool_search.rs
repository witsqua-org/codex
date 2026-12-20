//! WitLex fork (D293): Codex's client-executed `tool_search` for a provider that only follows
//! ordinary function calls (`capabilities.client_tool_search_as_function`).
//!
//! Qwen's Responses API accepts a `{"type":"tool_search"}` tool and `tool_search_call` /
//! `tool_search_output` items with 200 but drops them silently, ignores `defer_loading`, and
//! calls a name it was never given unreliably. So, for such a provider, only the request copy
//! changes: `tool_search` goes as a function, its calls and outputs as `function_call` /
//! `function_call_output` (the output: the loaded tools' full schemas as JSON text, named
//! `<namespace>__<tool>`), and every deferred tool stays declared as a stub — its name, first
//! sentence and an open parameter object — so the tool list, and with it the prompt cache, is the
//! same before and after a search. The recorded history keeps Codex's items; the provider's
//! function call named `tool_search` becomes Codex's `tool_search_call` as it arrives
//! (`codex-model-provider`'s `normalize_completed_output_item`).

use codex_model_provider_info::ModelProviderInfo;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseItem;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiNamespace;
use codex_tools::ResponsesApiNamespaceTool;
use codex_tools::ResponsesApiTool;
use codex_tools::TOOL_SEARCH_TOOL_NAME;
use codex_tools::ToolSpec;
use serde_json::Value;
use std::collections::BTreeMap;

/// What a stub's description says after the tool's first sentence.
pub(crate) const DEFERRED_STUB_NOTE: &str =
    "Deferred: call tool_search to load its full description and parameters before the first use.";

/// Whether the provider takes `tool_search` as a function (`capabilities.client_tool_search_as_function`).
pub(crate) fn client_tool_search_as_function(info: &ModelProviderInfo) -> bool {
    info.capabilities
        .and_then(|capabilities| capabilities.client_tool_search_as_function)
        .unwrap_or(false)
}

/// The request copy's tools: `tool_search` as an ordinary function with its own description and
/// parameters; every other tool as it is.
pub(crate) fn tools_for_request(tools: &[ToolSpec]) -> Vec<ToolSpec> {
    tools
        .iter()
        .map(|tool| match tool {
            ToolSpec::ToolSearch {
                description,
                parameters,
                ..
            } => ToolSpec::Function(ResponsesApiTool {
                name: TOOL_SEARCH_TOOL_NAME.to_string(),
                description: description.clone(),
                strict: false,
                defer_loading: None,
                parameters: parameters.clone(),
                output_schema: None,
            }),
            tool => tool.clone(),
        })
        .collect()
}

/// The request copy's input: each client-executed search call and output as a function call and
/// its output. Server-executed ones (never produced for such a provider) are left as they are.
pub(crate) fn input_for_request(input: &mut [ResponseItem]) {
    for item in input.iter_mut() {
        let replacement = match item {
            ResponseItem::ToolSearchCall {
                id,
                call_id: Some(call_id),
                status,
                execution,
                arguments,
                ..
            } if execution == "client" => ResponseItem::FunctionCall {
                encrypted_content: None,
                status: status.clone(),
                id: id.clone(),
                name: TOOL_SEARCH_TOOL_NAME.to_string(),
                namespace: None,
                // WitLex fork (D296): always the JSON text of the recorded arguments (a call the
                // search can run is recorded only as a JSON object).
                arguments: arguments.to_string(),
                encrypted_function_args: None,
                call_id: call_id.clone(),
                internal_chat_message_metadata_passthrough: None,
            },
            ResponseItem::ToolSearchOutput {
                id,
                call_id: Some(call_id),
                execution,
                tools,
                ..
            } if execution == "client" => ResponseItem::FunctionCallOutput {
                id: id.clone(),
                call_id: Some(call_id.clone()),
                name: None,
                namespace: None,
                output: FunctionCallOutputPayload::from_text(loaded_tools_text(tools)),
                internal_chat_message_metadata_passthrough: None,
            },
            _ => continue,
        };
        *item = replacement;
    }
}

/// A search's loaded tools as the JSON text the model reads: `{"tools":[…]}` of flat functions, a
/// namespace's tools named `<namespace>__<tool>` (the stub the model then calls is `<tool>` in that
/// namespace).
pub(crate) fn loaded_tools_text(tools: &[Value]) -> String {
    let mut flat = Vec::new();
    for tool in tools {
        let is_namespace = tool.get("type").and_then(Value::as_str) == Some("namespace");
        match (is_namespace, tool.get("name").and_then(Value::as_str)) {
            (true, Some(namespace)) => {
                for member in tool
                    .get("tools")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let mut member = member.clone();
                    if let Some(object) = member.as_object_mut()
                        && let Some(name) = object.get("name").and_then(Value::as_str)
                    {
                        let name = format!("{namespace}__{name}");
                        object.insert("name".to_string(), Value::String(name));
                        object.remove("defer_loading");
                    }
                    flat.push(member);
                }
            }
            _ => {
                let mut tool = tool.clone();
                if let Some(object) = tool.as_object_mut() {
                    object.remove("defer_loading");
                }
                flat.push(tool);
            }
        }
    }
    serde_json::json!({ "tools": flat }).to_string()
}

/// What a deferred tool's argument error says after the error: the tool's full definition, as
/// `tool_search` would have loaded it (`loaded_tools_text`), so a model that called the stub
/// without loading it (or with a guessed shape) can call it again rightly. WitLex fork (D296):
/// given only for arguments that do not fit the tool's schema (`argument_mismatch`), which never
/// reach the tool.
pub(crate) fn with_definition(message: &str, spec: &ToolSpec) -> String {
    let definition = serde_json::to_value(spec)
        .map(|tool| loaded_tools_text(&[tool]))
        .unwrap_or_default();
    format!(
        "{message}\n\nThe tool's full definition, as {TOOL_SEARCH_TOOL_NAME} loads it — call it again with these parameters: {definition}"
    )
}

/// A deferred tool's arguments decoded by its real schema. The model writes them against the
/// stub's open parameter object — even after `tool_search` loaded the definition (seen live with
/// Qwen) — so an array, object, boolean or number can arrive as a JSON string. Such a string is
/// decoded where the real schema, at any depth, expects that type (and no string) and the string
/// parses as exactly that JSON (`"true"`, `"3"`, `"[…]"`; an integer only from a whole number);
/// anything else is left for the tool's handler to judge. `None` when nothing changed.
pub(crate) fn decode_stringified_arguments(
    arguments: &str,
    spec: &ToolSpec,
    name: &str,
) -> Option<String> {
    let spec = serde_json::to_value(spec).ok()?;
    let schema = tool_parameters(&spec, name)?;
    let mut value: Value = serde_json::from_str(arguments).ok()?;
    decode_by_schema(&mut value, schema).then(|| value.to_string())
}

/// The parameters schema of the tool `name` in a spec serialised as the Responses API takes it
/// (a function, or a namespace's member).
fn tool_parameters<'a>(spec: &'a Value, name: &str) -> Option<&'a Value> {
    if spec.get("type").and_then(Value::as_str) == Some("namespace") {
        spec.get("tools")?
            .as_array()?
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))?
            .get("parameters")
    } else if spec.get("name").and_then(Value::as_str) == Some(name) {
        spec.get("parameters")
    } else {
        None
    }
}

/// WitLex fork (D296): the parameters schema the tool `name` in `spec` declares, without the
/// types Codex inferred for the Responses API where the schema named none (as Code Mode renders
/// it), for `argument_mismatch`. An MCP tool is checked against its server's own `input_schema`.
pub(crate) fn declared_parameters(spec: &ToolSpec, name: &str) -> Option<Value> {
    let parameters = match spec {
        ToolSpec::Function(tool) if tool.name == name => &tool.parameters,
        ToolSpec::Namespace(namespace) => namespace.tools.iter().find_map(|tool| match tool {
            ResponsesApiNamespaceTool::Function(tool) if tool.name == name => {
                Some(&tool.parameters)
            }
            _ => None,
        })?,
        _ => return None,
    };
    let mut schema = serde_json::to_value(parameters).ok()?;
    for path in &parameters.inferred_type_paths {
        if let Some(node) = schema
            .pointer_mut(path.as_str())
            .and_then(Value::as_object_mut)
        {
            node.remove("type");
        }
    }
    Some(schema)
}

/// WitLex fork (D296): why a deferred tool's arguments (decoded) do not fit its real schema, if
/// they do not. The model writes them against the stub's open parameter object, so a call made
/// without loading the tool can guess; such a call is answered with this and the full definition
/// (`with_definition`) and never reaches the tool, its approval prompt or its MCP server. What is
/// checked, where the schema declares it: JSON arguments, required keys, types (at any depth),
/// `enum`/`const`, `additionalProperties: false`, and `anyOf`/`oneOf` (some branch fits). Other
/// keywords (`$ref`, `allOf`, formats, bounds) are left to the tool.
pub(crate) fn argument_mismatch(arguments: &str, schema: &Value) -> Option<String> {
    let value: Value = match serde_json::from_str(arguments) {
        Ok(value) => value,
        Err(error) => return Some(format!("the arguments are not valid JSON: {error}")),
    };
    schema_mismatch(&value, schema, "arguments")
}

fn schema_mismatch(value: &Value, schema: &Value, path: &str) -> Option<String> {
    let Some(schema) = schema.as_object() else {
        return None;
    };
    for keyword in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(keyword).and_then(Value::as_array)
            && !branches.is_empty()
            && branches
                .iter()
                .all(|branch| schema_mismatch(value, branch, path).is_some())
        {
            return Some(format!("`{path}` does not match any of its allowed shapes"));
        }
    }
    let types: Vec<&str> = match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !types.is_empty() && !types.iter().any(|kind| has_type(value, kind)) {
        return Some(format!(
            "`{path}` must be {} (got {})",
            types.join(" or "),
            json_type(value)
        ));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        let allowed = allowed.iter().map(Value::to_string).collect::<Vec<_>>();
        return Some(format!("`{path}` must be one of {}", allowed.join(", ")));
    }
    if let Some(constant) = schema.get("const")
        && constant != value
    {
        return Some(format!("`{path}` must be {constant}"));
    }
    match value {
        Value::Object(fields) => {
            for key in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !fields.contains_key(key) {
                    return Some(format!("`{path}` is missing the required `{key}`"));
                }
            }
            let properties = schema.get("properties").and_then(Value::as_object);
            let additional = schema.get("additionalProperties");
            for (key, field) in fields {
                let field_path = format!("{path}.{key}");
                match properties.and_then(|properties| properties.get(key)) {
                    Some(field_schema) => {
                        if let Some(error) = schema_mismatch(field, field_schema, &field_path) {
                            return Some(error);
                        }
                    }
                    None if additional == Some(&Value::Bool(false)) => {
                        return Some(format!("`{path}` takes no `{key}`"));
                    }
                    None => {
                        if let Some(field_schema) = additional.filter(|schema| schema.is_object())
                            && let Some(error) = schema_mismatch(field, field_schema, &field_path)
                        {
                            return Some(error);
                        }
                    }
                }
            }
            None
        }
        Value::Array(items) => {
            let item_schema = schema.get("items")?;
            items.iter().enumerate().find_map(|(index, item)| {
                schema_mismatch(item, item_schema, &format!("{path}[{index}]"))
            })
        }
        _ => None,
    }
}

fn has_type(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        // A whole number written with a fraction (`3.0`) is still an integer.
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .is_some_and(|number| number.fract() == 0.0 && number.is_finite())
        }
        // A type this check does not know is the tool's to judge.
        _ => true,
    }
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn decode_by_schema(value: &mut Value, schema: &Value) -> bool {
    let types: Vec<&str> = match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let mut changed = false;
    if let Value::String(text) = value
        && !types.contains(&"string")
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
        && ((parsed.is_array() && types.contains(&"array"))
            || (parsed.is_object() && types.contains(&"object"))
            || (parsed.is_boolean() && types.contains(&"boolean"))
            || ((parsed.is_i64() || parsed.is_u64()) && types.contains(&"integer"))
            || (parsed.is_number() && types.contains(&"number")))
    {
        *value = parsed;
        changed = true;
    }
    match value {
        Value::Object(fields) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let additional = schema.get("additionalProperties").filter(|s| s.is_object());
            for (key, field) in fields.iter_mut() {
                if let Some(field_schema) = properties.and_then(|p| p.get(key)).or(additional) {
                    changed |= decode_by_schema(field, field_schema);
                }
            }
        }
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items") {
                for item in items.iter_mut() {
                    changed |= decode_by_schema(item, item_schema);
                }
            }
        }
        _ => {}
    }
    changed
}

/// The stub a deferred tool is declared as: its name, its description's first sentence and the
/// note, and an open parameter object. A namespace keeps its name and description; a freeform
/// member, which has no parameters to open, is left out.
pub(crate) fn deferred_stub(spec: &ToolSpec) -> Option<ToolSpec> {
    match spec {
        ToolSpec::Function(tool) => Some(ToolSpec::Function(stub_function(tool))),
        ToolSpec::Namespace(namespace) => {
            let tools = namespace
                .tools
                .iter()
                .filter_map(|tool| match tool {
                    ResponsesApiNamespaceTool::Function(tool) => {
                        Some(ResponsesApiNamespaceTool::Function(stub_function(tool)))
                    }
                    ResponsesApiNamespaceTool::Custom(_) => None,
                })
                .collect::<Vec<_>>();
            (!tools.is_empty()).then(|| {
                ToolSpec::Namespace(ResponsesApiNamespace {
                    name: namespace.name.clone(),
                    description: namespace.description.clone(),
                    tools,
                })
            })
        }
        ToolSpec::ToolSearch { .. } | ToolSpec::WebSearch { .. } | ToolSpec::Freeform(_) => None,
    }
}

fn stub_function(tool: &ResponsesApiTool) -> ResponsesApiTool {
    let first = first_sentence(&tool.description);
    ResponsesApiTool {
        name: tool.name.clone(),
        description: if first.is_empty() {
            DEFERRED_STUB_NOTE.to_string()
        } else {
            format!("{first} {DEFERRED_STUB_NOTE}")
        },
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(BTreeMap::new(), None, Some(true.into())),
        output_schema: None,
    }
}

/// The description up to its first sentence's end (a period before whitespace) or its first line
/// break, whichever comes first.
pub(crate) fn first_sentence(description: &str) -> &str {
    let text = description.trim_start();
    let line_end = text.find('\n').unwrap_or(text.len());
    let sentence_end = text
        .char_indices()
        .find(|(index, ch)| {
            *ch == '.'
                && text[index + 1..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
        })
        .map_or(text.len(), |(index, _)| index + 1);
    text[..line_end.min(sentence_end)].trim_end()
}

#[cfg(test)]
#[path = "client_tool_search_tests.rs"]
mod tests;
