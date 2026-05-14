use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

// ---------- Model Mapping ----------

pub fn map_model_to_openai(model: &str) -> String {
    match model {
        "opus" | "claude-opus" => "claude-opus-4-7",
        "sonnet" | "claude-sonnet" => "claude-sonnet-4-6",
        "haiku" | "claude-haiku" => "claude-3-5-haiku-20241022",
        _ => model,
    }
    .to_string()
}

pub fn map_model_to_anthropic(model: &str) -> String {
    match model {
        "claude-opus-4-7" => "opus",
        "claude-sonnet-4-6" => "sonnet",
        "claude-3-5-haiku-20241022" => "haiku",
        _ => model,
    }
    .to_string()
}

// ---------- Request Conversion ----------

/// Anthropic `system` can be a plain string or an array of content blocks.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum SystemContent {
    String(String),
    Array(Vec<SystemTextBlock>),
}

#[derive(Debug, Deserialize)]
pub struct SystemTextBlock {
    #[serde(rename = "type")]
    pub type_: String,
    pub text: String,
}

fn system_to_string(system: &SystemContent) -> String {
    match system {
        SystemContent::String(s) => s.clone(),
        SystemContent::Array(blocks) => blocks
            .iter()
            .filter(|b| b.type_ == "text")
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

#[derive(Debug, Deserialize)]
pub struct AnthropicRequest {
    pub model: String,
    #[serde(default)]
    pub messages: Vec<AnthropicMessage>,
    #[serde(default)]
    pub system: Option<SystemContent>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct AnthropicMessage {
    pub role: String,
    pub content: Value,
}

#[derive(Debug, Serialize)]
pub struct OpenAIRequest {
    pub model: String,
    pub messages: Vec<OpenAIMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u32>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

#[derive(Debug, Serialize, Clone)]
pub struct OpenAIMessage {
    pub role: String,
    pub content: Value,
}

pub fn anthropic_to_openai(body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let req: AnthropicRequest = serde_json::from_slice(body)?;

    let mut messages: Vec<OpenAIMessage> = Vec::new();

    // Insert system message first if present
    if let Some(system) = &req.system {
        messages.push(OpenAIMessage {
            role: "system".to_string(),
            content: Value::String(system_to_string(system)),
        });
    }

    // Convert messages
    for msg in req.messages {
        messages.push(OpenAIMessage {
            role: msg.role,
            content: msg.content,
        });
    }

    // Remove Anthropic-specific fields that OpenAI does not understand
    let mut extra = req.extra;
    extra.remove("thinking");
    extra.remove("top_k");
    extra.remove("tools");
    extra.remove("tool_choice");

    // Map stop_sequences -> stop
    if let Some(stop_seqs) = extra.remove("stop_sequences") {
        extra.insert("stop".to_string(), stop_seqs);
    }

    let openai_req = OpenAIRequest {
        model: map_model_to_openai(&req.model),
        messages,
        max_completion_tokens: req.max_tokens,
        extra,
    };

    Ok(serde_json::to_vec(&openai_req)?)
}

/// Quick check whether the Anthropic request body has `"stream": true`.
pub fn is_streaming_request(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("stream").and_then(|s| s.as_bool()))
        .unwrap_or(false)
}

// ---------- Response Conversion ----------

#[derive(Debug, Deserialize)]
pub struct OpenAIResponse {
    pub id: String,
    pub object: String,
    pub model: String,
    pub choices: Vec<OpenAIChoice>,
    #[serde(default)]
    pub usage: Option<OpenAIUsage>,
}

#[derive(Debug, Deserialize)]
pub struct OpenAIChoice {
    pub index: u32,
    pub message: OpenAIMessageResp,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OpenAIMessageResp {
    pub role: String,
    pub content: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OpenAIUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

#[derive(Debug, Serialize)]
pub struct AnthropicResponse {
    pub id: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub role: String,
    pub model: String,
    pub content: Vec<AnthropicContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_sequence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<AnthropicUsage>,
}

#[derive(Debug, Serialize)]
pub struct AnthropicContent {
    #[serde(rename = "type")]
    pub type_: String,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct AnthropicUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

fn map_finish_reason(reason: Option<String>) -> (Option<String>, Option<String>) {
    match reason.as_deref() {
        Some("stop") => (Some("end_turn".to_string()), None),
        Some("length") => (Some("max_tokens".to_string()), None),
        Some("content_filter") => (Some("content_filter".to_string()), None),
        other => (other.map(|s| s.to_string()), None),
    }
}

pub fn openai_to_anthropic(body: &[u8]) -> anyhow::Result<Vec<u8>> {
    let resp: OpenAIResponse = serde_json::from_slice(body)?;

    let content_text = resp
        .choices
        .first()
        .and_then(|c| c.message.content.clone())
        .unwrap_or_default();

    let (stop_reason, stop_sequence) = map_finish_reason(
        resp.choices
            .first()
            .and_then(|c| c.finish_reason.clone()),
    );

    let usage = resp.usage.map(|u| AnthropicUsage {
        input_tokens: u.prompt_tokens,
        output_tokens: u.completion_tokens,
    });

    let anthropic_resp = AnthropicResponse {
        id: resp.id,
        type_: "message".to_string(),
        role: "assistant".to_string(),
        model: map_model_to_anthropic(&resp.model),
        content: vec![AnthropicContent {
            type_: "text".to_string(),
            text: content_text,
        }],
        stop_reason,
        stop_sequence,
        usage,
    };

    Ok(serde_json::to_vec(&anthropic_resp)?)
}

// ---------- SSE Streaming Conversion ----------

/// State machine for converting OpenAI SSE stream to Anthropic SSE stream.
#[derive(Debug)]
pub struct StreamState {
    model: String,
    message_id: String,
    phase: StreamPhase,
    content_index: u32,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Debug)]
enum StreamPhase {
    WaitingForStart,
    InContent,
    Done,
}

impl StreamState {
    pub fn new(model: String) -> Self {
        StreamState {
            model,
            message_id: format!("msg_{}", uuid::Uuid::new_v4().to_string().replace('-', "")),
            phase: StreamPhase::WaitingForStart,
            content_index: 0,
            input_tokens: None,
            output_tokens: None,
        }
    }
}

/// Convert a single OpenAI SSE `data:` line value to Anthropic SSE event(s).
/// Returns concatenated Anthropic SSE events, or None if no output.
pub fn convert_openai_sse_chunk(data_line: &str, state: &mut StreamState) -> Option<String> {
    // Handle [DONE]
    if data_line.trim() == "[DONE]" {
        if matches!(state.phase, StreamPhase::InContent) {
            state.phase = StreamPhase::Done;
            return Some(format_done_events(state));
        }
        return None;
    }

    // Parse JSON
    let chunk: Value = match serde_json::from_str(data_line) {
        Ok(v) => v,
        Err(_) => return None,
    };

    let choices = chunk.get("choices").and_then(|c| c.as_array());
    let choice = choices.and_then(|c| c.first());

    let delta = choice.and_then(|c| c.get("delta"));
    let finish_reason = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(|f| f.as_str())
        .filter(|s| !s.is_empty());

    // Always extract usage if present (even after stream is done)
    if let Some(usage) = chunk.get("usage") {
        if let Some(pt) = usage.get("prompt_tokens").and_then(|v| v.as_u64()) {
            state.input_tokens = Some(pt);
        }
        if let Some(ct) = usage.get("completion_tokens").and_then(|v| v.as_u64()) {
            state.output_tokens = Some(ct);
        }
    }

    let delta_content = delta
        .and_then(|d| d.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("");

    match &state.phase {
        StreamPhase::WaitingForStart => {
            state.phase = StreamPhase::InContent;
            let mut events = format_message_start(state);
            events.push_str(&format_content_block_start(state.content_index));
            if !delta_content.is_empty() {
                events.push_str(&format_content_block_delta(
                    state.content_index,
                    delta_content,
                ));
            }
            // Check if this chunk also has finish_reason
            if let Some(reason) = finish_reason {
                state.phase = StreamPhase::Done;
                events.push_str(&format_content_block_stop(state.content_index));
                events.push_str(&format_message_delta(state, reason));
                events.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
            }
            Some(events)
        }
        StreamPhase::InContent => {
            if let Some(reason) = finish_reason {
                state.phase = StreamPhase::Done;
                let mut events = String::new();
                if !delta_content.is_empty() {
                    events.push_str(&format_content_block_delta(
                        state.content_index,
                        delta_content,
                    ));
                }
                events.push_str(&format_content_block_stop(state.content_index));
                events.push_str(&format_message_delta(state, reason));
                events.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
                Some(events)
            } else if !delta_content.is_empty() {
                Some(format_content_block_delta(
                    state.content_index,
                    delta_content,
                ))
            } else {
                None
            }
        }
        StreamPhase::Done => None,
    }
}

fn format_message_start(state: &StreamState) -> String {
    let msg = serde_json::json!({
        "type": "message_start",
        "message": {
            "id": state.message_id,
            "type": "message",
            "role": "assistant",
            "model": state.model,
            "content": [],
            "stop_reason": null,
            "stop_sequence": null,
            "usage": {
                "input_tokens": state.input_tokens.unwrap_or(0),
                "output_tokens": 0
            }
        }
    });
    format!(
        "event: message_start\ndata: {}\n\n",
        serde_json::to_string(&msg).unwrap()
    )
}

fn format_content_block_start(index: u32) -> String {
    let cb = serde_json::json!({
        "type": "content_block_start",
        "index": index,
        "content_block": {
            "type": "text",
            "text": ""
        }
    });
    format!(
        "event: content_block_start\ndata: {}\n\n",
        serde_json::to_string(&cb).unwrap()
    )
}

fn format_content_block_delta(index: u32, text: &str) -> String {
    let delta = serde_json::json!({
        "type": "content_block_delta",
        "index": index,
        "delta": {
            "type": "text_delta",
            "text": text
        }
    });
    format!(
        "event: content_block_delta\ndata: {}\n\n",
        serde_json::to_string(&delta).unwrap()
    )
}

fn format_content_block_stop(index: u32) -> String {
    let stop = serde_json::json!({
        "type": "content_block_stop",
        "index": index
    });
    format!(
        "event: content_block_stop\ndata: {}\n\n",
        serde_json::to_string(&stop).unwrap()
    )
}

fn format_message_delta(state: &StreamState, finish_reason: &str) -> String {
    let stop_reason = match finish_reason {
        "stop" => "end_turn",
        "length" => "max_tokens",
        "content_filter" => "content_filter",
        other => other,
    };
    let delta = serde_json::json!({
        "type": "message_delta",
        "delta": {
            "stop_reason": stop_reason,
            "stop_sequence": null
        },
        "usage": {
            "output_tokens": state.output_tokens.unwrap_or(0)
        }
    });
    format!(
        "event: message_delta\ndata: {}\n\n",
        serde_json::to_string(&delta).unwrap()
    )
}

fn format_done_events(state: &StreamState) -> String {
    let mut events = format_content_block_stop(state.content_index);
    events.push_str(&format_message_delta(state, "end_turn"));
    events.push_str("event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
    events
}