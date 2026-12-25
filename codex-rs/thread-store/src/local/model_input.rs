//! WitLex (D361): lists what a thread's session file holds of the model's input. Nothing that is there is passed over:
//! a line that cannot be read, or an item of a type not known here, is listed as such.

use std::collections::HashMap;
use std::io;

use codex_app_server_protocol::ThreadModelInput;
use codex_app_server_protocol::ThreadModelInputListParams;
use codex_app_server_protocol::ThreadModelInputListResponse;
use codex_app_server_protocol::ThreadModelInputPart;
use codex_protocol::ThreadId;
use codex_protocol::models::AgentMessageInputContent;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ContentItemProvenance;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::InternalChatMessageMetadataPassthrough;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::EventMsg;
use codex_protocol::realtime::RealtimeItemContent;
use codex_protocol::realtime::SessionInputReason;
use codex_rollout::ReverseJsonlScanner;
use codex_rollout::RolloutItem;
use codex_rollout::ScanOutcome;

use super::LocalThreadStore;
use super::rollout_lineage::RolloutLineage;
use super::thread_rollout_resolver;
use crate::ThreadStoreError;
use crate::ThreadStoreResult;

#[cfg(test)]
#[path = "model_input_tests.rs"]
mod tests;

impl LocalThreadStore {
    pub async fn list_model_input(
        &self,
        params: ThreadModelInputListParams,
    ) -> ThreadStoreResult<ThreadModelInputListResponse> {
        let thread_id = ThreadId::from_string(&params.thread_id).map_err(|err| {
            ThreadStoreError::InvalidRequest {
                message: format!("invalid thread id: {err}"),
            }
        })?;
        let path = thread_rollout_resolver::resolve_current_including_archived(self, thread_id)
            .await?
            .ok_or(ThreadStoreError::ThreadNotFound { thread_id })?
            .path;
        self.resolve_rollout_lineage(thread_id, Some(path))
            .await?
            .read_with_fallback(self, |lineage| scan(lineage, params.clone()))
            .await
    }
}

async fn scan(
    lineage: RolloutLineage,
    params: ThreadModelInputListParams,
) -> ThreadStoreResult<ThreadModelInputListResponse> {
    let (stop, keep_running) = tokio::sync::oneshot::channel::<()>();
    let result =
        tokio::task::spawn_blocking(move || scan_blocking(&lineage, &params, || stop.is_closed()))
            .await
            .map_err(|err| ThreadStoreError::Internal {
                message: format!("failed to join model input scan: {err}"),
            })?;
    drop(keep_running);
    result.map_err(|err| ThreadStoreError::Internal {
        message: format!("failed to scan model input: {err}"),
    })
}

fn scan_blocking(
    lineage: &RolloutLineage,
    params: &ThreadModelInputListParams,
    is_cancelled: impl Fn() -> bool,
) -> io::Result<ThreadModelInputListResponse> {
    let mut listed = Listed::new(&params.text_kinds);
    let mut continued = false;
    'segments: for segment in lineage.segments().iter().rev() {
        let file = lineage.reads.open(&segment.rollout_path, &is_cancelled)?;
        let mut scanner = match segment.end.map(|end| end.end_byte_offset) {
            Some(end_byte_offset) => ReverseJsonlScanner::new_at(file, end_byte_offset)?,
            None => ReverseJsonlScanner::new(file)?,
        };
        while let Some(outcome) = scanner.scan_next_rollout_line()? {
            if is_cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let ScanOutcome::Parsed(line) = outcome else {
                listed.data.push(typed("unreadable"));
                continue;
            };
            match line.item {
                RolloutItem::EventMsg { event, .. } => {
                    // Not its end: a hook of its own may finish after a newer turn has started.
                    if let EventMsg::TurnStarted(started) = event
                        && Some(&started.turn_id) == params.from_turn_id.as_ref()
                    {
                        continued = true;
                        break 'segments;
                    }
                }
                RolloutItem::ResponseItem(envelope) => {
                    listed.add(&envelope.item, /*compacted*/ false);
                }
                RolloutItem::InterAgentCommunication(communication) => {
                    listed.add(
                        &communication.to_model_input_item(),
                        /*compacted*/ false,
                    );
                }
                RolloutItem::Compacted(compacted) => match compacted.replacement_history {
                    Some(history) => {
                        for envelope in history.iter().rev() {
                            listed.add(&envelope.item, /*compacted*/ true);
                        }
                    }
                    // An old one: its message took the place of the history.
                    None => listed.data.push(ThreadModelInput {
                        compacted: true,
                        parts: vec![part(Some(&compacted.message))],
                        ..typed("compacted")
                    }),
                },
                // Not given to the model: what it was given of them is an item of its own. A session's description also
                // stands within the file, after a change to it and in what a branch copied.
                RolloutItem::SessionMeta(_)
                | RolloutItem::DynamicToolsUpdated { .. }
                | RolloutItem::InterAgentCommunicationMetadata { .. }
                | RolloutItem::TurnContext(_)
                | RolloutItem::TokenUsageRecord(_)
                | RolloutItem::WorldState(_)
                | RolloutItem::SecurityRiskScore(_)
                | RolloutItem::RetainedContext(_) => {}
                RolloutItem::RealtimeItem(item) => match item.content {
                    // What was said last before the voice session ended has no item of its own: the engine gives it to
                    // the model with the next turn, whichever that is.
                    RealtimeItemContent::SessionInputSaved {
                        reason: SessionInputReason::SessionEnd,
                        input,
                        ..
                    } => listed.data.push(ThreadModelInput {
                        parts: vec![part(Some(&input))],
                        ..typed("realtime_input")
                    }),
                    // Given to the model by an item of its own, or not at all.
                    RealtimeItemContent::SessionInputSaved {
                        reason: SessionInputReason::Chunk,
                        ..
                    }
                    | RealtimeItemContent::TurnInputAccepted { .. }
                    | RealtimeItemContent::RealtimeSessionStarted
                    | RealtimeItemContent::Frame { .. }
                    | RealtimeItemContent::TranscriptSegment { .. }
                    | RealtimeItemContent::BemItemPromoted { .. }
                    | RealtimeItemContent::RealtimeSessionClosed { .. } => {}
                },
            }
        }
    }
    let mut data = listed.data;
    data.reverse();
    Ok(ThreadModelInputListResponse { data, continued })
}

/// The entries found so far, newest first.
struct Listed<'a> {
    text_kinds: &'a [String],
    data: Vec<ThreadModelInput>,
    /// Outputs by their call, which stands before them in the file and alone says which tool it was.
    outputs: HashMap<String, usize>,
}

impl<'a> Listed<'a> {
    fn new(text_kinds: &'a [String]) -> Self {
        Self {
            text_kinds,
            data: Vec::new(),
            outputs: HashMap::new(),
        }
    }

    fn add(&mut self, item: &ResponseItem, compacted: bool) {
        if let ResponseItem::FunctionCall {
            call_id,
            namespace,
            name,
            ..
        }
        | ResponseItem::CustomToolCall {
            call_id,
            namespace,
            name,
            ..
        } = item
            && let Some(output) = self.outputs.remove(call_id)
        {
            self.data[output].tool = Some(tool_name(namespace.as_deref(), name));
        }
        if let Some(entry) = input(item, self.text_kinds) {
            if let Some(call_id) = &entry.call_id {
                self.outputs.insert(call_id.clone(), self.data.len());
            }
            self.data.push(ThreadModelInput { compacted, ..entry });
        }
    }
}

fn tool_name(namespace: Option<&str>, name: &str) -> String {
    match namespace {
        Some(namespace) => format!("{namespace}/{name}"),
        None => name.to_owned(),
    }
}

/// An item as it is listed; `None` for the model's own calls and reasoning, and for controls without content.
fn input(item: &ResponseItem, text_kinds: &[String]) -> Option<ThreadModelInput> {
    let mut entry = match item {
        ResponseItem::Message { role, content, .. } => ThreadModelInput {
            role: Some(role.clone()),
            parts: content
                .iter()
                .map(|content| part(message_text(content)))
                .collect(),
            ..typed("message")
        },
        ResponseItem::AgentMessage { content, .. } => ThreadModelInput {
            parts: content
                .iter()
                .map(|content| {
                    part(match content {
                        AgentMessageInputContent::InputText { text } => Some(text),
                        AgentMessageInputContent::EncryptedContent { .. } => None,
                    })
                })
                .collect(),
            ..typed("agent_message")
        },
        ResponseItem::FunctionCallOutput {
            call_id,
            name,
            namespace,
            output,
            ..
        } => ThreadModelInput {
            call_id: call_id.clone(),
            tool: name
                .as_deref()
                .map(|name| tool_name(namespace.as_deref(), name)),
            parts: output_parts(&output.body),
            ..typed("function_call_output")
        },
        ResponseItem::CustomToolCallOutput {
            call_id,
            name,
            output,
            ..
        } => ThreadModelInput {
            call_id: Some(call_id.clone()),
            tool: name.clone(),
            parts: output_parts(&output.body),
            ..typed("custom_tool_call_output")
        },
        ResponseItem::ToolSearchOutput { call_id, .. } => ThreadModelInput {
            call_id: call_id.clone(),
            ..typed("tool_search_output")
        },
        ResponseItem::AdditionalTools { .. } => typed("additional_tools"),
        // Run by the provider, which gives the model the result itself.
        ResponseItem::WebSearchCall { .. } => typed("web_search_call"),
        ResponseItem::ImageGenerationCall { .. } => typed("image_generation_call"),
        ResponseItem::Compaction { .. } => typed("compaction"),
        ResponseItem::ContextCompaction { .. } => typed("context_compaction"),
        ResponseItem::Other => typed("other"),
        ResponseItem::Reasoning { .. }
        | ResponseItem::LocalShellCall { .. }
        | ResponseItem::FunctionCall { .. }
        | ResponseItem::ToolSearchCall { .. }
        | ResponseItem::CustomToolCall { .. }
        | ResponseItem::ConfigurationUpdate { .. }
        | ResponseItem::CompactionTrigger {} => return None,
    };
    entry.turn_id = item.turn_id().map(str::to_owned);
    if let Some(metadata) = item.internal_chat_message_metadata_passthrough() {
        label(&mut entry.parts, metadata);
    }
    if let ResponseItem::Message { content, .. } = item {
        for (part, content) in entry.parts.iter_mut().zip(content) {
            if part
                .kind
                .as_ref()
                .is_some_and(|kind| text_kinds.contains(kind))
            {
                part.text = message_text(content).map(str::to_owned);
            }
        }
    }
    Some(entry)
}

fn typed(item_type: &str) -> ThreadModelInput {
    ThreadModelInput {
        item_type: item_type.to_owned(),
        ..Default::default()
    }
}

fn part(text: Option<&str>) -> ThreadModelInputPart {
    ThreadModelInputPart {
        length: text.map(|text| text.encode_utf16().count() as u64),
        ..Default::default()
    }
}

fn message_text(content: &ContentItem) -> Option<&str> {
    match content {
        ContentItem::InputText { text } | ContentItem::OutputText { text, .. } => Some(text),
        ContentItem::InputImage { .. } | ContentItem::InputAudio { .. } => None,
    }
}

fn output_parts(body: &FunctionCallOutputBody) -> Vec<ThreadModelInputPart> {
    match body {
        FunctionCallOutputBody::Text(text) => vec![part(Some(text))],
        FunctionCallOutputBody::ContentItems(items) => items
            .iter()
            .map(|item| {
                part(match item {
                    FunctionCallOutputContentItem::InputText { text } => Some(text),
                    FunctionCallOutputContentItem::InputImage { .. }
                    | FunctionCallOutputContentItem::InputAudio { .. }
                    | FunctionCallOutputContentItem::EncryptedContent { .. } => None,
                })
            })
            .collect(),
    }
}

/// The harness's labels stand in the order of the parts.
fn label(parts: &mut [ThreadModelInputPart], metadata: &InternalChatMessageMetadataPassthrough) {
    for (part, kind) in parts
        .iter_mut()
        .zip(metadata.content_item_kinds.iter().flatten())
    {
        part.kind = Some(kind.as_str().to_owned());
    }
    for (part, source) in parts
        .iter_mut()
        .zip(metadata.content_item_metadata.iter().flatten())
    {
        part.from_hook = source.provenance == ContentItemProvenance::Harness { hook: true };
        part.from_harness = source.provenance == ContentItemProvenance::Harness { hook: false };
    }
}
