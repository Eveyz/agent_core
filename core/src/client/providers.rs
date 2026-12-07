//! Provider-specific request body builders for reasoning round-trip.
//!
//! - Chat Completions: plaintext `<think>` in content (Phase 1)
//! - OpenAI Responses: `reasoning` items with `encrypted_content` (Phase 2)
//! - Anthropic Messages: `thinking` blocks with `signature` (Phase 2)

use crate::config::ApiMode;
use crate::types::{ImageAttachment, Message, ReasoningState, Role, ToolDefinition};
use base64::Engine;
use serde_json::{Value, json};

/// Build the JSON body for the resolved API mode.
pub fn build_provider_body(
    api_mode: ApiMode,
    model_id: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    thinking_enabled: bool,
    reasoning_effort: Option<&str>,
    supports_images: bool,
) -> Value {
    build_provider_body_with_base_url(
        api_mode,
        None,
        model_id,
        messages,
        tools,
        stream,
        temperature,
        max_tokens,
        thinking_enabled,
        reasoning_effort,
        supports_images,
    )
}

/// Build the JSON body for the resolved API mode, optionally scoped to `base_url`
/// so provider-specific quirks (such as DeepSeek `reasoning_content` vs strict
/// OpenAI/Gemini ChatCompletions) can be applied accurately.
#[allow(clippy::too_many_arguments)]
pub fn build_provider_body_with_base_url(
    api_mode: ApiMode,
    base_url: Option<&str>,
    model_id: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    thinking_enabled: bool,
    reasoning_effort: Option<&str>,
    supports_images: bool,
) -> Value {
    match api_mode {
        ApiMode::ChatCompletions => build_chat_completions_body_with_base_url(
            base_url,
            model_id,
            messages,
            tools,
            stream,
            temperature,
            max_tokens,
            supports_images,
        ),
        ApiMode::Responses => build_responses_body(
            model_id,
            messages,
            tools,
            stream,
            temperature,
            max_tokens,
            thinking_enabled,
            reasoning_effort,
            supports_images,
        ),
        ApiMode::AnthropicMessages => build_anthropic_messages_body(
            model_id,
            messages,
            tools,
            stream,
            temperature,
            max_tokens,
            thinking_enabled,
            supports_images,
        ),
    }
}

/// Override provider-specific automatic tool selection with one required tool.
///
/// This is used for runtime invariants such as structured `@CustomAgent`
/// mentions, where silently returning prose without dispatching the selected
/// agent would violate the user's request.
pub(crate) fn apply_required_tool_choice(
    body: &mut Value,
    api_mode: ApiMode,
    required_tool: Option<&str>,
) {
    let Some(name) = required_tool.filter(|name| !name.is_empty()) else {
        return;
    };
    if body.get("tools").is_none() {
        return;
    }

    body["tool_choice"] = match api_mode {
        ApiMode::ChatCompletions => json!({
            "type": "function",
            "function": { "name": name },
        }),
        ApiMode::Responses => json!({
            "type": "function",
            "name": name,
        }),
        ApiMode::AnthropicMessages => json!({
            "type": "tool",
            "name": name,
        }),
    };
}

/// Endpoint path relative to `base_url` (which may already include `/v1`).
pub fn endpoint_for(api_mode: ApiMode, base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    match api_mode {
        ApiMode::ChatCompletions => format!("{base}/chat/completions"),
        ApiMode::Responses => {
            if base.ends_with("/responses") {
                base.to_string()
            } else {
                format!("{base}/responses")
            }
        }
        ApiMode::AnthropicMessages => {
            // Anthropic base is typically https://api.anthropic.com — messages at /v1/messages
            if base.contains("/messages") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            }
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn build_chat_completions_body(
    model_id: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    supports_images: bool,
) -> Value {
    build_chat_completions_body_with_base_url(
        None,
        model_id,
        messages,
        tools,
        stream,
        temperature,
        max_tokens,
        supports_images,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_chat_completions_body_with_base_url(
    base_url: Option<&str>,
    model_id: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    supports_images: bool,
) -> Value {
    let emit_reasoning_content = should_emit_reasoning_content(base_url, model_id);
    let last_user_idx = messages.iter().rposition(|m| m.role == Role::User);
    let has_images = supports_images && messages.iter().any(message_has_images);
    let has_active_reasoning_tools = emit_reasoning_content
        && last_user_idx.is_some_and(|u| {
            messages.iter().enumerate().any(|(idx, msg)| {
                idx > u
                    && msg.role == Role::Assistant
                    && msg.tool_calls.as_ref().is_some_and(|c| !c.is_empty())
                    && active_reasoning_text(msg).is_some()
            })
        });

    let has_non_wire_fields = messages
        .iter()
        .any(|m| m.metadata.is_some() || m.model.is_some());
    // Strip `<think>` tags from historical completed turns (strictly before the
    // latest User message) so multi-turn wire bytes stay stable:
    // - Tool-calling assistant messages sent as `{ reasoning_content, content: visible }`
    //   during Turn N keep the exact same `content: visible` on Turn N+1 instead of
    //   flipping to `<think>…</think>\nvisible` (which invalidates prefix KV cache).
    // - Final assistant replies do not re-feed old CoT tokens on later turns.
    let has_historical_thinking = last_user_idx.is_some_and(|u| {
        messages.iter().take(u).any(|m| {
            m.role == Role::Assistant
                && m.content.as_deref().is_some_and(|c| c.contains("<think>"))
        })
    });
    let api_messages = if has_images
        || has_active_reasoning_tools
        || has_non_wire_fields
        || has_historical_thinking
    {
        Value::Array(
            messages
                .iter()
                .enumerate()
                .map(|(idx, msg)| {
                    let include_reasoning = emit_reasoning_content
                        && last_user_idx.is_some_and(|u| idx > u);
                    let strip_historical_think = last_user_idx.is_some_and(|u| idx < u);
                    chat_completions_message_value(
                        msg,
                        has_images,
                        include_reasoning,
                        strip_historical_think,
                    )
                })
                .collect(),
        )
    } else {
        // Message.reasoning / images are skip_serializing — content already has <think> tags.
        json!(messages)
    };
    let mut body = json!({
        "model": model_id,
        "messages": api_messages,
        "stream": stream,
    });
    if stream {
        // OpenAI-compatible providers only include the final usage chunk when
        // explicitly requested. Without this, cache telemetry never reaches
        // the runtime even when the provider tracks prompt-cache tokens.
        body["stream_options"] = json!({ "include_usage": true });
    }
    if let Some(temp) = temperature {
        body["temperature"] = json!(temp);
    }
    if let Some(max) = max_tokens {
        body["max_tokens"] = json!(max);
    }
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        body["tool_choice"] = json!("auto");
    }
    body
}

fn should_emit_reasoning_content(base_url: Option<&str>, model_id: &str) -> bool {
    if let Some(url) = base_url {
        let u = url.to_lowercase();
        if u.contains("api.openai.com") || u.contains("generativelanguage.googleapis.com") {
            return false;
        }
    }
    let m = model_id.to_lowercase();
    if base_url.is_none() && (m.starts_with("gpt-") || m.starts_with("gemini-")) {
        return false;
    }
    true
}

fn active_reasoning_text(msg: &Message) -> Option<String> {
    if let Some(text) = msg
        .reasoning
        .as_ref()
        .and_then(|r| r.text.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(text.to_string());
    }
    msg.content
        .as_deref()
        .and_then(extract_think_tag)
        .map(|(think, _)| think.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn message_has_images(msg: &Message) -> bool {
    msg.images.as_ref().is_some_and(|images| !images.is_empty())
}

fn chat_completions_message_value(
    msg: &Message,
    include_images: bool,
    include_reasoning_content: bool,
    strip_historical_think: bool,
) -> Value {
    let mut value = json!({
        "role": msg.role.to_string(),
    });
    if let Some(ref tool_calls) = msg.tool_calls {
        value["tool_calls"] = json!(tool_calls);
    }
    if let Some(ref tool_call_id) = msg.tool_call_id {
        value["tool_call_id"] = json!(tool_call_id);
    }
    if let Some(ref name) = msg.name {
        value["name"] = json!(name);
    }

    let has_tool_calls = msg.tool_calls.as_ref().is_some_and(|c| !c.is_empty());
    if include_reasoning_content
        && msg.role == Role::Assistant
        && has_tool_calls
        && let Some(reasoning_text) = active_reasoning_text(msg)
    {
        value["reasoning_content"] = json!(reasoning_text);
        let visible = msg
            .content
            .as_deref()
            .map(crate::hygiene::strip_thinking_in_content)
            .unwrap_or_default();
        value["content"] = json!(visible);
        return value;
    }

    if include_images && msg.role == Role::User && message_has_images(msg) {
        value["content"] = user_content_chat_completions(msg);
    } else if let Some(content) = msg.content.as_deref() {
        if strip_historical_think && msg.role == Role::Assistant && content.contains("<think>") {
            let visible = crate::hygiene::strip_thinking_in_content(content);
            value["content"] = json!(visible);
        } else {
            value["content"] = json!(content);
        }
    } else {
        value["content"] = json!("");
    }
    value
}

fn user_content_chat_completions(msg: &Message) -> Value {
    let mut parts: Vec<Value> = Vec::new();
    let text = msg.content.as_deref().unwrap_or("");
    if !text.is_empty() {
        parts.push(json!({
            "type": "text",
            "text": text,
        }));
    }
    if let Some(ref images) = msg.images {
        for image in images {
            if let Some(url) = image_data_url(image) {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": url },
                }));
            }
        }
    }
    if parts.is_empty() {
        json!("")
    } else {
        Value::Array(parts)
    }
}

fn user_content_responses(msg: &Message, include_images: bool) -> Value {
    if !include_images || !message_has_images(msg) {
        return json!(msg.content.as_deref().unwrap_or(""));
    }
    let mut parts: Vec<Value> = Vec::new();
    let text = msg.content.as_deref().unwrap_or("");
    if !text.is_empty() {
        parts.push(json!({
            "type": "input_text",
            "text": text,
        }));
    }
    if let Some(ref images) = msg.images {
        for image in images {
            if let Some(url) = image_data_url(image) {
                parts.push(json!({
                    "type": "input_image",
                    "image_url": url,
                }));
            }
        }
    }
    if parts.is_empty() {
        json!("")
    } else {
        Value::Array(parts)
    }
}

fn user_content_anthropic(msg: &Message, include_images: bool) -> Value {
    if !include_images || !message_has_images(msg) {
        return json!(msg.content.as_deref().unwrap_or(""));
    }
    let mut parts: Vec<Value> = Vec::new();
    let text = msg.content.as_deref().unwrap_or("");
    if !text.is_empty() {
        parts.push(json!({
            "type": "text",
            "text": text,
        }));
    }
    if let Some(ref images) = msg.images {
        for image in images {
            if let Some((media_type, data)) = image_base64_parts(image) {
                parts.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": media_type,
                        "data": data,
                    }
                }));
            }
        }
    }
    if parts.is_empty() {
        json!("")
    } else {
        Value::Array(parts)
    }
}

fn image_base64_parts(image: &ImageAttachment) -> Option<(String, String)> {
    let bytes = std::fs::read(&image.path).ok()?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some((image.mime_type.clone(), data))
}

fn image_data_url(image: &ImageAttachment) -> Option<String> {
    let (mime, data) = image_base64_parts(image)?;
    Some(format!("data:{mime};base64,{data}"))
}

/// OpenAI Responses API: flatten history into `input` items, round-tripping
/// encrypted reasoning blobs unchanged.
fn build_responses_body(
    model_id: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    thinking_enabled: bool,
    reasoning_effort: Option<&str>,
    supports_images: bool,
) -> Value {
    let include_images = supports_images;
    let last_user_idx = messages.iter().rposition(|m| m.role == Role::User);
    let mut input: Vec<Value> = Vec::new();
    for (idx, msg) in messages.iter().enumerate() {
        match msg.role {
            Role::System => {
                if let Some(content) = msg.content.as_deref() {
                    if !content.is_empty() {
                        input.push(json!({
                            "role": "system",
                            "content": content,
                        }));
                    }
                }
            }
            Role::User => {
                if message_has_images(msg) || msg.content.as_ref().is_some_and(|c| !c.is_empty()) {
                    input.push(json!({
                        "role": "user",
                        "content": user_content_responses(msg, include_images),
                    }));
                }
            }
            Role::Assistant => {
                // Opaque reasoning item first (Codex / Responses requirement in tool loops).
                let mut has_opaque_reasoning = false;
                if let Some(ref reasoning) = msg.reasoning {
                    if let Some(ref blob) = reasoning.encrypted_content {
                        if !blob.is_empty() {
                            has_opaque_reasoning = true;
                            let mut item = json!({
                                "type": "reasoning",
                                "encrypted_content": blob,
                            });
                            if let Some(ref summary) = reasoning.summary {
                                item["summary"] =
                                    json!([{ "type": "summary_text", "text": summary }]);
                            }
                            input.push(item);
                        }
                    }
                }
                // Responses-compatible providers may return plaintext thinking
                // without an opaque blob. Preserve that active-loop state as
                // assistant history, but omit it on prior completed user turns
                // to keep historical prefix bytes compact and cache-stable.
                let is_active_turn = last_user_idx.is_none_or(|u| idx >= u);
                if !has_opaque_reasoning
                    && is_active_turn
                    && let Some(text) = msg
                        .reasoning
                        .as_ref()
                        .and_then(|reasoning| reasoning.text.as_deref())
                    && !text.is_empty()
                {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": format!("<think>{text}</think>"),
                        }],
                    }));
                }
                if let Some(ref calls) = msg.tool_calls {
                    for tc in calls {
                        input.push(json!({
                            "type": "function_call",
                            "call_id": tc.id,
                            "name": tc.function.name,
                            "arguments": tc.function.arguments,
                        }));
                    }
                }
                if let Some(content) = msg.content.as_deref() {
                    let visible = crate::hygiene::strip_thinking_in_content(content);
                    if !visible.is_empty() {
                        input.push(json!({
                            "type": "message",
                            "role": "assistant",
                            "content": [{ "type": "output_text", "text": visible }],
                        }));
                    }
                }
            }
            Role::Tool => {
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": msg.tool_call_id.as_deref().unwrap_or(""),
                    "output": msg.content.as_deref().unwrap_or(""),
                }));
            }
        }
    }

    let mut body = json!({
        "model": model_id,
        "input": input,
        "stream": stream,
    });
    if thinking_enabled || reasoning_effort.is_some() {
        let mut reasoning = json!({ "summary": "auto" });
        if let Some(effort) = reasoning_effort {
            reasoning["effort"] = json!(effort);
        }
        body["reasoning"] = reasoning;
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
    if let Some(temp) = temperature {
        body["temperature"] = json!(temp);
    }
    if let Some(max) = max_tokens {
        body["max_output_tokens"] = json!(max);
    }
    if !tools.is_empty() {
        let mapped: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.function.name,
                    "description": t.function.description,
                    "parameters": t.function.parameters,
                })
            })
            .collect();
        body["tools"] = json!(mapped);
    }
    body
}

fn anthropic_blocks_from_content(content: Value) -> Vec<Value> {
    match content {
        Value::Array(arr) => arr,
        Value::String(s) if !s.is_empty() => vec![json!({
            "type": "text",
            "text": s,
        })],
        _ => Vec::new(),
    }
}

fn push_anthropic_user_blocks(api_messages: &mut Vec<Value>, new_blocks: Vec<Value>) {
    if new_blocks.is_empty() {
        return;
    }
    if let Some(last) = api_messages.last_mut()
        && last.get("role").and_then(|r| r.as_str()) == Some("user")
    {
        let existing = last.get_mut("content").map(Value::take).unwrap_or(Value::Null);
        let mut merged = anthropic_blocks_from_content(existing);
        merged.extend(new_blocks);
        last["content"] = Value::Array(merged);
    } else {
        api_messages.push(json!({
            "role": "user",
            "content": new_blocks,
        }));
    }
}

fn push_anthropic_assistant_blocks(api_messages: &mut Vec<Value>, new_blocks: Vec<Value>) {
    if new_blocks.is_empty() {
        return;
    }
    if api_messages.is_empty() {
        api_messages.push(json!({
            "role": "user",
            "content": [{ "type": "text", "text": "Continue." }],
        }));
    }
    if let Some(last) = api_messages.last_mut()
        && last.get("role").and_then(|r| r.as_str()) == Some("assistant")
    {
        let existing = last.get_mut("content").map(Value::take).unwrap_or(Value::Null);
        let mut merged = anthropic_blocks_from_content(existing);
        merged.extend(new_blocks);
        last["content"] = Value::Array(merged);
    } else {
        api_messages.push(json!({
            "role": "assistant",
            "content": new_blocks,
        }));
    }
}

/// Anthropic Messages API: leading system separate; non-leading system, tool
/// results, and adjacent roles normalized to strict alternating user/assistant;
/// signed thinking+signature blocks round-tripped verbatim.
#[allow(clippy::too_many_arguments)]
fn build_anthropic_messages_body(
    model_id: &str,
    messages: &[Message],
    tools: &[ToolDefinition],
    stream: bool,
    temperature: Option<f64>,
    max_tokens: Option<u32>,
    thinking_enabled: bool,
    supports_images: bool,
) -> Value {
    let include_images = supports_images;
    let mut system_parts: Vec<String> = Vec::new();
    let mut api_messages: Vec<Value> = Vec::new();
    let mut seen_non_system = false;

    for msg in messages {
        match msg.role {
            Role::System => {
                if let Some(c) = msg.content.as_deref()
                    && !c.is_empty()
                {
                    if !seen_non_system {
                        system_parts.push(c.to_string());
                    } else {
                        // Volatile non-leading system content (e.g. trailing
                        // <context_injection>) stays out of static body["system"]
                        // so prompt caching isn't invalidated every turn.
                        push_anthropic_user_blocks(
                            &mut api_messages,
                            vec![json!({
                                "type": "text",
                                "text": c,
                            })],
                        );
                    }
                }
            }
            Role::User => {
                seen_non_system = true;
                if message_has_images(msg) || msg.content.as_ref().is_some_and(|c| !c.is_empty()) {
                    let content = user_content_anthropic(msg, include_images);
                    if api_messages
                        .last()
                        .and_then(|m| m.get("role").and_then(|r| r.as_str()))
                        == Some("user")
                    {
                        push_anthropic_user_blocks(
                            &mut api_messages,
                            anthropic_blocks_from_content(content),
                        );
                    } else {
                        api_messages.push(json!({
                            "role": "user",
                            "content": content,
                        }));
                    }
                }
            }
            Role::Assistant => {
                seen_non_system = true;
                let mut blocks: Vec<Value> = Vec::new();
                if let Some(ref reasoning) = msg.reasoning
                    && let Some(ref sig) = reasoning.signature
                    && !sig.is_empty()
                    && let Some(ref text) = reasoning.text
                    && !text.is_empty()
                {
                    blocks.push(json!({
                        "type": "thinking",
                        "thinking": text,
                        "signature": sig,
                    }));
                }
                if let Some(content) = msg.content.as_deref() {
                    let visible = crate::hygiene::strip_thinking_in_content(content);
                    if !visible.is_empty() {
                        blocks.push(json!({
                            "type": "text",
                            "text": visible,
                        }));
                    }
                }
                if let Some(ref calls) = msg.tool_calls {
                    for tc in calls {
                        let input: Value = serde_json::from_str(&tc.function.arguments)
                            .unwrap_or_else(|_| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": tc.id,
                            "name": tc.function.name,
                            "input": input,
                        }));
                    }
                }
                push_anthropic_assistant_blocks(&mut api_messages, blocks);
            }
            Role::Tool => {
                seen_non_system = true;
                push_anthropic_user_blocks(
                    &mut api_messages,
                    vec![json!({
                        "type": "tool_result",
                        "tool_use_id": msg.tool_call_id.as_deref().unwrap_or(""),
                        "content": msg.content.as_deref().unwrap_or(""),
                    })],
                );
            }
        }
    }

    let effective_max_tokens = if thinking_enabled {
        max_tokens.unwrap_or(16_384).max(12_000)
    } else {
        max_tokens.unwrap_or(8_192)
    };

    let mut body = json!({
        "model": model_id,
        "messages": api_messages,
        "max_tokens": effective_max_tokens,
        "stream": stream,
    });
    if !system_parts.is_empty() {
        body["system"] = json!(system_parts.join("\n\n"));
    }
    if thinking_enabled {
        let budget = 10_000
            .min(effective_max_tokens.saturating_sub(2_048))
            .max(1_024);
        body["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": budget,
        });
    } else if let Some(temp) = temperature {
        body["temperature"] = json!(temp);
    }
    if !tools.is_empty() {
        let mapped: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.function.name,
                    "description": t.function.description,
                    "input_schema": t.function.parameters,
                })
            })
            .collect();
        body["tools"] = json!(mapped);
    }
    body
}

fn extract_think_tag(content: &str) -> Option<(String, String)> {
    const OPEN: &str = "<think>";
    const CLOSE: &str = "</think>";
    let start = content.find(OPEN)?;
    let after = &content[start + OPEN.len()..];
    let end = after.find(CLOSE)?;
    let think = after[..end].to_string();
    let rest = after[end + CLOSE.len()..]
        .trim_start_matches('\n')
        .to_string();
    Some((think, rest))
}

/// Attach reasoning parsed from a provider response onto an assistant message.
pub fn attach_reasoning_from_response(msg: &mut Message, reasoning: ReasoningState) {
    if !reasoning.is_empty() {
        msg.reasoning = Some(reasoning);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{FunctionCall, ToolCall};

    #[test]
    fn responses_body_round_trips_encrypted_blob() {
        let blob = "enc-blob-xyz";
        let mut assistant = Message::assistant_with_tools(
            "calling",
            vec![ToolCall {
                id: "call_1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "shell".into(),
                    arguments: "{}".into(),
                },
            }],
        );
        assistant.reasoning = Some(ReasoningState {
            encrypted_content: Some(blob.into()),
            summary: Some("plan".into()),
            ..Default::default()
        });
        let msgs = vec![
            Message::user("do it"),
            assistant,
            Message::tool("call_1".into(), "ok".into(), Some("shell".into())),
        ];
        let body = build_responses_body(
            "o3",
            &msgs,
            &[],
            true,
            None,
            Some(1024),
            true,
            Some("high"),
            true,
        );
        let input = body["input"].as_array().unwrap();
        let reasoning_item = input
            .iter()
            .find(|i| i.get("type").and_then(|t| t.as_str()) == Some("reasoning"))
            .expect("reasoning item");
        assert_eq!(reasoning_item["encrypted_content"].as_str(), Some(blob));
        assert!(
            body["include"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v.as_str() == Some("reasoning.encrypted_content"))
        );
    }

    #[test]
    fn responses_body_keeps_plaintext_reasoning_without_an_opaque_blob() {
        let mut assistant = Message::assistant_with_tools(
            "<think>inspect before calling</think>",
            vec![ToolCall {
                id: "call_1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "shell".into(),
                    arguments: "{}".into(),
                },
            }],
        );
        assistant.reasoning = Some(ReasoningState::from_text("inspect before calling"));

        let body = build_responses_body(
            "responses-compatible-model",
            &[Message::user("do it"), assistant],
            &[],
            true,
            None,
            Some(1_024),
            true,
            Some("high"),
            false,
        );

        let serialized = serde_json::to_string(&body["input"]).unwrap();
        assert!(serialized.contains("inspect before calling"));
        assert!(serialized.contains("function_call"));
    }

    #[test]
    fn anthropic_body_round_trips_signature() {
        let mut assistant = Message::assistant("answer");
        assistant.reasoning = Some(ReasoningState {
            text: Some("step 1".into()),
            signature: Some("sig-abc".into()),
            ..Default::default()
        });
        let msgs = vec![Message::system("sys"), Message::user("q"), assistant];
        let body = build_anthropic_messages_body(
            "claude-sonnet-4",
            &msgs,
            &[],
            false,
            None,
            Some(2048),
            true,
            true,
        );
        assert_eq!(body["system"].as_str(), Some("sys"));
        let content = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "thinking");
        assert_eq!(content[0]["signature"], "sig-abc");
        assert_eq!(content[0]["thinking"], "step 1");
        assert_eq!(content[1]["type"], "text");
    }

    #[test]
    fn endpoint_paths() {
        assert!(
            endpoint_for(ApiMode::ChatCompletions, "https://api.openai.com/v1")
                .ends_with("/chat/completions")
        );
        assert!(
            endpoint_for(ApiMode::Responses, "https://api.openai.com/v1").ends_with("/responses")
        );
        assert!(
            endpoint_for(ApiMode::AnthropicMessages, "https://api.anthropic.com")
                .ends_with("/v1/messages")
        );
    }

    #[test]
    fn chat_completions_omits_reasoning_field() {
        let mut msg = Message::assistant("<think>r</think>\nhi");
        msg.reasoning = Some(ReasoningState::from_text("r"));
        let body =
            build_chat_completions_body("deepseek-chat", &[msg], &[], true, None, None, false);
        let ser = serde_json::to_string(&body["messages"][0]).unwrap();
        assert!(!ser.contains("encrypted_content"));
        assert!(ser.contains("<think>"));
    }

    #[test]
    fn streaming_chat_completions_requests_usage() {
        let body = build_chat_completions_body(
            "chat-model",
            &[Message::user("hello")],
            &[],
            true,
            None,
            None,
            false,
        );

        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn chat_completions_keeps_stream_retry_thinking_in_assistant_content() {
        let mut messages = vec![Message::user("do it")];
        crate::hygiene::inject_stream_retry_hint(
            &mut messages,
            "partial reasoning sentinel",
            "partial answer",
        );

        let body = build_chat_completions_body(
            "chat-model",
            &messages,
            &[],
            true,
            None,
            Some(1_024),
            false,
        );
        let serialized = serde_json::to_string(&body["messages"]).unwrap();
        assert!(serialized.contains("<think>partial reasoning sentinel</think>"));
        assert!(serialized.contains("partial answer"));
    }

    #[test]
    fn api_mode_infer() {
        assert_eq!(
            ApiMode::infer("https://api.anthropic.com", "claude-sonnet"),
            ApiMode::AnthropicMessages
        );
        assert_eq!(
            ApiMode::infer("https://api.openai.com/v1", "o3-mini"),
            ApiMode::Responses
        );
        assert_eq!(
            ApiMode::infer("https://api.deepseek.com", "deepseek-chat"),
            ApiMode::ChatCompletions
        );
    }

    #[test]
    fn required_tool_choice_is_encoded_for_each_provider_protocol() {
        let mut ordinary = json!({ "tools": [{}], "tool_choice": "auto" });
        apply_required_tool_choice(&mut ordinary, ApiMode::ChatCompletions, None);
        assert_eq!(ordinary["tool_choice"], "auto");

        let mut chat = json!({ "tools": [{}], "tool_choice": "auto" });
        apply_required_tool_choice(
            &mut chat,
            ApiMode::ChatCompletions,
            Some("run_mentioned_agents"),
        );
        assert_eq!(
            chat["tool_choice"],
            json!({
                "type": "function",
                "function": { "name": "run_mentioned_agents" }
            })
        );

        let mut responses = json!({ "tools": [{}] });
        apply_required_tool_choice(
            &mut responses,
            ApiMode::Responses,
            Some("run_mentioned_agents"),
        );
        assert_eq!(
            responses["tool_choice"],
            json!({ "type": "function", "name": "run_mentioned_agents" })
        );

        let mut anthropic = json!({ "tools": [{}] });
        apply_required_tool_choice(
            &mut anthropic,
            ApiMode::AnthropicMessages,
            Some("run_mentioned_agents"),
        );
        assert_eq!(
            anthropic["tool_choice"],
            json!({ "type": "tool", "name": "run_mentioned_agents" })
        );
    }

    #[test]
    fn anthropic_body_isolates_trailing_context_injection_and_coalesces_roles() {
        let mut assistant_with_unsigned_think = Message::assistant_with_tools(
            "<think>internal</think>\nCalling tools",
            vec![
                ToolCall {
                    id: "tc_1".into(),
                    call_type: "function".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: r#"{"path":"a.rs"}"#.into(),
                    },
                },
                ToolCall {
                    id: "tc_2".into(),
                    call_type: "function".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: r#"{"path":"b.rs"}"#.into(),
                    },
                },
            ],
        );
        // Simulate a reasoning object lacking a signature (e.g. from another model).
        assistant_with_unsigned_think.reasoning = Some(ReasoningState::from_text("unsigned"));

        let msgs = vec![
            Message::system("Static identity"),
            Message::system("Static principles"),
            Message::user("Read a.rs and b.rs"),
            assistant_with_unsigned_think,
            Message::tool("tc_1".into(), "contents a".into(), Some("read_file".into())),
            Message::tool("tc_2".into(), "contents b".into(), Some("read_file".into())),
            Message::system("<context_injection>\nCurrent Time: 12:00:00\n</context_injection>"),
        ];

        let body = build_anthropic_messages_body(
            "claude-sonnet-4",
            &msgs,
            &[],
            true,
            Some(0.7),
            Some(8_192),
            true,
            false,
        );

        // Only leading System messages go into top-level body["system"].
        assert_eq!(
            body["system"].as_str(),
            Some("Static identity\n\nStatic principles")
        );

        // Thinking enabled enforces max_tokens > budget_tokens and omits temperature.
        let max_tokens = body["max_tokens"].as_u64().unwrap();
        let budget = body["thinking"]["budget_tokens"].as_u64().unwrap();
        assert!(max_tokens > budget, "max={max_tokens} budget={budget}");
        assert!(body.get("temperature").is_none());

        let api_msgs = body["messages"].as_array().unwrap();
        // user("Read..."), assistant(text + 2 tool_use), user(2 tool_result + context_injection)
        assert_eq!(api_msgs.len(), 3);
        assert_eq!(api_msgs[0]["role"], "user");
        assert_eq!(api_msgs[1]["role"], "assistant");
        assert_eq!(api_msgs[2]["role"], "user");

        // Unsigned <think> / reasoning without signature is stripped, never emitted as thinking block.
        let asst_blocks = api_msgs[1]["content"].as_array().unwrap();
        assert!(
            asst_blocks
                .iter()
                .all(|b| b["type"].as_str() != Some("thinking"))
        );
        assert_eq!(asst_blocks[0]["type"], "text");
        assert_eq!(asst_blocks[0]["text"], "Calling tools");

        // Both tool_results and trailing <context_injection> are coalesced into one user message.
        let final_user_blocks = api_msgs[2]["content"].as_array().unwrap();
        assert_eq!(final_user_blocks.len(), 3);
        assert_eq!(final_user_blocks[0]["type"], "tool_result");
        assert_eq!(final_user_blocks[0]["tool_use_id"], "tc_1");
        assert_eq!(final_user_blocks[1]["type"], "tool_result");
        assert_eq!(final_user_blocks[1]["tool_use_id"], "tc_2");
        assert_eq!(final_user_blocks[2]["type"], "text");
        assert!(
            final_user_blocks[2]["text"]
                .as_str()
                .unwrap()
                .contains("<context_injection>")
        );
    }

    #[test]
    fn anthropic_body_guards_leading_assistant_adjacent_assistants_and_trailing_injection() {
        let msgs = vec![
            Message::assistant("First assistant"),
            Message::assistant("Second assistant"),
            Message::system("<context_injection>\ndynamic\n</context_injection>"),
        ];
        let body = build_anthropic_messages_body(
            "claude-sonnet-4",
            &msgs,
            &[],
            false,
            Some(0.2),
            None,
            false,
            false,
        );
        assert_eq!(body["temperature"], 0.2);
        let api_msgs = body["messages"].as_array().unwrap();
        // Prepended minimal user -> merged assistant -> trailing user (<context_injection>)
        assert_eq!(api_msgs.len(), 3);
        assert_eq!(api_msgs[0]["role"], "user");
        assert_eq!(api_msgs[1]["role"], "assistant");
        assert_eq!(api_msgs[1]["content"].as_array().unwrap().len(), 2);
        assert_eq!(api_msgs[2]["role"], "user");
        assert!(
            api_msgs[2]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("<context_injection>")
        );
    }

    #[test]
    fn deepseek_chat_completions_emits_reasoning_content_for_active_tool_calls() {
        let mut assistant = Message::assistant_with_tools(
            "<think>check Cargo.toml first</think>\n",
            vec![ToolCall {
                id: "call_1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"Cargo.toml"}"#.into(),
                },
            }],
        );
        assistant.reasoning = Some(ReasoningState::from_text("check Cargo.toml first"));

        let msgs = vec![
            Message::system("sys"),
            Message::user("inspect repo"),
            assistant,
            Message::tool("call_1".into(), "[package]".into(), Some("read_file".into())),
        ];

        let body = build_chat_completions_body_with_base_url(
            Some("https://api.deepseek.com/v1"),
            "deepseek-reasoner",
            &msgs,
            &[],
            true,
            None,
            None,
            false,
        );
        let asst_msg = &body["messages"][2];
        assert_eq!(asst_msg["reasoning_content"], "check Cargo.toml first");
        assert_eq!(asst_msg["content"], "");

        // Strict OpenAI endpoint must not receive DeepSeek's reasoning_content field.
        let openai_body = build_chat_completions_body_with_base_url(
            Some("https://api.openai.com/v1"),
            "gpt-4o",
            &msgs,
            &[],
            true,
            None,
            None,
            false,
        );
        assert!(openai_body["messages"][2].get("reasoning_content").is_none());
    }

    #[test]
    fn chat_completions_strips_internal_message_metadata_and_model() {
        let mut assistant = Message::assistant("cached answer");
        assistant.model = Some("openrouter/model".into());
        assistant.metadata = Some(serde_json::json!({ "cacheHitRate": 0.85 }));

        let msgs = vec![
            Message::system("sys"),
            Message::user("hi"),
            assistant,
            Message::user("next"),
        ];
        let body = build_chat_completions_body_with_base_url(
            Some("https://openrouter.ai/api/v1"),
            "nvidia/nemotron-3-ultra-550b-a55b:free",
            &msgs,
            &[],
            true,
            None,
            None,
            false,
        );
        let asst_msg = &body["messages"][2];
        assert_eq!(asst_msg["role"], "assistant");
        assert_eq!(asst_msg["content"], "cached answer");
        assert!(asst_msg.get("metadata").is_none());
        assert!(asst_msg.get("model").is_none());
    }

    #[test]
    fn chat_completions_keeps_historical_tool_turn_content_consistent_across_user_turns() {
        let mut turn1_tool_asst = Message::assistant_with_tools(
            "<think>inspect Cargo.toml first</think>\nChecking Cargo.toml.",
            vec![ToolCall {
                id: "call_1".into(),
                call_type: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"Cargo.toml"}"#.into(),
                },
            }],
        );
        turn1_tool_asst.reasoning = Some(ReasoningState::from_text("inspect Cargo.toml first"));
        let turn1_final = Message::assistant("<think>summarize findings</think>\nDone checking.");

        // Turn 1 active loop (before user sends turn 2):
        let turn1_msgs = vec![
            Message::system("sys"),
            Message::user("check repo"),
            turn1_tool_asst.clone(),
            Message::tool("call_1".into(), "[package]".into(), Some("read_file".into())),
        ];
        let body_t1 = build_chat_completions_body_with_base_url(
            Some("https://api.deepseek.com/v1"),
            "deepseek-reasoner",
            &turn1_msgs,
            &[],
            true,
            None,
            None,
            false,
        );
        assert_eq!(body_t1["messages"][2]["content"], "Checking Cargo.toml.");
        assert_eq!(
            body_t1["messages"][2]["reasoning_content"],
            "inspect Cargo.toml first"
        );

        // Turn 2 (new user message advances last_user_idx):
        let turn2_msgs = vec![
            Message::system("sys"),
            Message::user("check repo"),
            turn1_tool_asst,
            Message::tool("call_1".into(), "[package]".into(), Some("read_file".into())),
            turn1_final,
            Message::user("follow up question"),
        ];
        let body_t2 = build_chat_completions_body_with_base_url(
            Some("https://api.deepseek.com/v1"),
            "deepseek-reasoner",
            &turn2_msgs,
            &[],
            true,
            None,
            None,
            false,
        );
        // Historical tool-call message keeps the EXACT same stripped content (no <think> flip).
        assert_eq!(
            body_t2["messages"][2]["content"],
            body_t1["messages"][2]["content"]
        );
        assert!(body_t2["messages"][2].get("reasoning_content").is_none());
        // Historical final assistant message also strips <think> tags on Turn 2.
        assert_eq!(body_t2["messages"][4]["content"], "Done checking.");
    }
}
