//! WitLex (D361): what a thread's session file holds of the model's input, for a client that has to know whether the
//! items it shows account for all of it.

use crate::JsonSchema;
use crate::TS;
use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadModelInputListParams {
    pub thread_id: String,
    /// Leave out what was recorded before this turn started. The turn itself is listed again: another may have started
    /// before it ended, so that what stands before its end is not all its own.
    #[ts(optional = nullable)]
    pub from_turn_id: Option<String>,
    /// Kinds of message parts whose text is wanted. Of all others only the length is given.
    #[serde(default)]
    pub text_kinds: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadModelInputListResponse {
    /// In the order recorded, oldest first.
    pub data: Vec<ThreadModelInput>,
    /// Whether `fromTurnId` was found, so that `data` begins there. Otherwise it is all there is.
    pub continued: bool,
}

/// Something recorded for the model. Its own calls and reasoning are left out.
#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadModelInput {
    /// The type of the recorded item; `unreadable` for a line that could not be read.
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    pub item_type: String,
    /// The turn it was recorded for. Null where nothing says so (an imported chat).
    pub turn_id: Option<String>,
    /// Of a message.
    pub role: Option<String>,
    /// Of a tool's output: its call, and the tool's name as called, behind its namespace and a slash if it has one.
    pub call_id: Option<String>,
    pub tool: Option<String>,
    /// Part of what a compaction put in the place of the history before it.
    pub compacted: bool,
    pub parts: Vec<ThreadModelInputPart>,
}

#[derive(Clone, Debug, Default, Deserialize, JsonSchema, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct ThreadModelInputPart {
    /// What the harness calls it (`user.text`, `hooks.additional_context`). Null where it is not recorded.
    pub kind: Option<String>,
    /// Whether a command hook wrote it.
    pub from_hook: bool,
    /// Whether the harness supplied it. In a message that can be what it passes on (a goal). Of a tool's output: the
    /// harness turned the call away before any tool ran, and these are its own words.
    pub from_harness: bool,
    /// Characters of its text in UTF-16. Null for a picture, a sound or encrypted content.
    #[ts(type = "number | null")]
    pub length: Option<u64>,
    /// Its text, if `textKinds` asks for it.
    pub text: Option<String>,
}
