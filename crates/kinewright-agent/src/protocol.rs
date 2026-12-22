// S4 C5. Reader adapters compile these B-owned ports until A registers them.
mod claude_media;
mod codex_media;
#[path = "orchestration/limits.rs"]
pub mod limits;

use std::collections::{HashMap, HashSet};

use kinewright_core::{AgentError, AgentEvent};
use serde_json::Value;

#[derive(Default)]
pub(crate) struct ClaudeProtocol {
    display_only: bool,
    usage: crate::usage_observer::UsageObserver,
    tool_names: HashMap<String, String>,
}

impl ClaudeProtocol {
    #[cfg(target_os = "linux")]
    pub(crate) fn native_display() -> Self {
        Self {
            display_only: true,
            ..Self::default()
        }
    }
    pub(crate) fn parse_line(&mut self, line: &str) -> Result<Vec<AgentEvent>, AgentError> {
        if line.len() > limits::FRAME_BYTES {
            return Err(AgentError::Protocol("ingress: frame_capacity".into()));
        }
        let value: Value = serde_json::from_str(line).map_err(|error| {
            AgentError::Protocol(format!("invalid Claude stream JSON: {error}"))
        })?;
        let mut events = Vec::new();
        let mut usage_refused = false;
        if !self.display_only {
            match self.usage.observe(
                kinewright_project::usage_stream::Adapter::Claude21316V1,
                &value,
            ) {
                Ok(Some(event)) => events.push(event),
                Ok(None) => {}
                Err(_) => {
                    usage_refused = true;
                    events.push(AgentEvent::Error(
                        "protocol error: raw_usage_refused".into(),
                    ));
                }
            }
        }
        match value.get("type").and_then(Value::as_str) {
            Some("assistant") => self.parse_assistant(&value, &mut events)?,
            Some("user") => self.parse_tool_results(&value, &mut events),
            Some("result") => parse_claude_result(&value, &mut events),
            Some(other) if value.get("error").is_some() => {
                events.push(AgentEvent::Text(format!(
                    "Claude {other}: {}",
                    compact_json(value.get("error").unwrap_or(&Value::Null))
                )));
            }
            Some(_) | None => {}
        }
        if usage_refused {
            events.retain(|event| !matches!(event, AgentEvent::Cost { .. }));
        }
        if !self.usage.has_known_tokens() {
            events.retain(|event| !matches!(event, AgentEvent::Cost { .. }));
        }
        for event in &mut events {
            self.usage.project(event);
        }
        Ok(events)
    }

    fn parse_assistant(
        &mut self,
        value: &Value,
        events: &mut Vec<AgentEvent>,
    ) -> Result<(), AgentError> {
        let Some(content) = value.pointer("/message/content").and_then(Value::as_array) else {
            return Ok(());
        };
        if content.len() > limits::EVENTS {
            return Err(AgentError::Protocol("ingress: event_capacity".into()));
        }
        for block in content {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str)
                        && !text.is_empty()
                    {
                        events.push(AgentEvent::Text(text.to_owned()));
                    }
                }
                Some("tool_use") => {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or_default();
                    let raw_name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown");
                    let input = block.get("input").unwrap_or(&Value::Null);
                    let name = display_tool_call_name(raw_name, input);
                    if !id.is_empty() {
                        if self.tool_names.len() >= limits::EVENTS
                            && !self.tool_names.contains_key(id)
                        {
                            return Err(AgentError::Protocol("ingress: reply_capacity".into()));
                        }
                        self.tool_names.insert(id.to_owned(), name.clone());
                    }
                    events.push(AgentEvent::ToolCall {
                        name,
                        arguments: compact_json(input),
                    });
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn parse_tool_results(&mut self, value: &Value, events: &mut Vec<AgentEvent>) {
        let Some(content) = value.pointer("/message/content").and_then(Value::as_array) else {
            return;
        };
        for block in content {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let name = self
                .tool_names
                .remove(id)
                .unwrap_or_else(|| "tool".to_owned());
            events.push(AgentEvent::ToolResult {
                name,
                result: content_text(block.get("content").unwrap_or(&Value::Null)),
            });
        }
    }
}

fn parse_claude_result(value: &Value, events: &mut Vec<AgentEvent>) {
    if value.get("is_error").and_then(Value::as_bool) == Some(true)
        && let Some(result) = value.get("result").and_then(Value::as_str)
        && !result.is_empty()
    {
        events.push(AgentEvent::Text(format!("Claude error: {result}")));
    }
    events.push(AgentEvent::Cost {
        input_tokens: 0,
        cached_input_tokens: None,
        cache_creation_input_tokens: None,
        output_tokens: 0,
        reasoning_output_tokens: None,
        cost_usd: value.get("total_cost_usd").and_then(Value::as_f64),
    });
    events.push(AgentEvent::Done);
}

#[derive(Default)]
pub(crate) struct CodexProtocol {
    display_only: bool,
    usage: crate::usage_observer::UsageObserver,
    tool_names: HashMap<String, String>,
    announced: HashSet<String>,
}

impl CodexProtocol {
    #[cfg(target_os = "linux")]
    pub(crate) fn native_display() -> Self {
        Self {
            display_only: true,
            ..Self::default()
        }
    }

    pub(crate) fn parse_line(&mut self, line: &str) -> Result<Vec<AgentEvent>, AgentError> {
        if line.len() > limits::FRAME_BYTES {
            return Err(AgentError::Protocol("ingress: frame_capacity".into()));
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|error| AgentError::Protocol(format!("invalid Codex JSONL: {error}")))?;
        let mut events = Vec::new();
        let mut usage_refused = false;
        if !self.display_only {
            match self.usage.observe(
                kinewright_project::usage_stream::Adapter::Codex01660V1,
                &value,
            ) {
                Ok(Some(event)) => events.push(event),
                Ok(None) => {}
                Err(_) => {
                    usage_refused = true;
                    events.push(AgentEvent::Error(
                        "protocol error: raw_usage_refused".into(),
                    ));
                }
            }
        }
        match value.get("type").and_then(Value::as_str) {
            Some("item.started" | "item.completed") => self.parse_item(&value, &mut events)?,
            Some("turn.completed") => {
                let usage = value.get("usage").unwrap_or(&Value::Null);
                events.push(AgentEvent::Cost {
                    input_tokens: token_value(usage, "input_tokens", "inputTokens").unwrap_or(0),
                    cached_input_tokens: token_value(
                        usage,
                        "cached_input_tokens",
                        "cachedInputTokens",
                    )
                    .or_else(|| nested_token_value(usage, "input_tokens_details", "cached_tokens"))
                    .or_else(|| nested_token_value(usage, "inputTokensDetails", "cachedTokens")),
                    cache_creation_input_tokens: token_value(
                        usage,
                        "cache_write_input_tokens",
                        "cacheWriteInputTokens",
                    ),
                    output_tokens: token_value(usage, "output_tokens", "outputTokens").unwrap_or(0),
                    reasoning_output_tokens: token_value(
                        usage,
                        "reasoning_output_tokens",
                        "reasoningOutputTokens",
                    )
                    .or_else(|| {
                        nested_token_value(usage, "output_tokens_details", "reasoning_tokens")
                    })
                    .or_else(|| {
                        nested_token_value(usage, "outputTokensDetails", "reasoningTokens")
                    }),
                    cost_usd: value
                        .get("cost_usd")
                        .or_else(|| usage.get("cost_usd"))
                        .and_then(Value::as_f64),
                });
                events.push(AgentEvent::Done);
            }
            Some("turn.failed" | "error") => {
                let message = value
                    .pointer("/error/message")
                    .or_else(|| value.get("message"))
                    .map_or_else(|| compact_json(&value), content_text);
                events.push(AgentEvent::Error(format!("Codex error: {message}")));
                events.push(AgentEvent::Done);
            }
            _ => {}
        }
        if usage_refused {
            events.retain(|event| !matches!(event, AgentEvent::Cost { .. }));
        }
        for event in &mut events {
            self.usage.project(event);
        }
        Ok(events)
    }

    fn parse_item(
        &mut self,
        value: &Value,
        events: &mut Vec<AgentEvent>,
    ) -> Result<(), AgentError> {
        let Some(item) = value.get("item") else {
            return Ok(());
        };
        match item.get("type").and_then(Value::as_str) {
            Some("agent_message") => {
                if let Some(text) = item.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    events.push(AgentEvent::Text(text.to_owned()));
                }
            }
            Some("mcp_tool_call") => {
                let id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let arguments = item
                    .get("arguments")
                    .or_else(|| item.get("input"))
                    .unwrap_or(&Value::Null);
                let name = item.get("tool").and_then(Value::as_str).map_or_else(
                    || "tool".to_owned(),
                    |name| display_tool_call_name(name, arguments),
                );
                if self.tool_names.len() >= limits::EVENTS && !self.tool_names.contains_key(&id) {
                    return Err(AgentError::Protocol("ingress: reply_capacity".into()));
                }
                if self.announced.len() >= 256 && !self.announced.contains(&id) {
                    return Err(AgentError::Protocol("ingress: identity_capacity".into()));
                }
                self.tool_names.insert(id.clone(), name.clone());
                if self.announced.insert(id.clone()) {
                    events.push(AgentEvent::ToolCall {
                        name: name.clone(),
                        arguments: compact_json(arguments),
                    });
                }
                if value.get("type").and_then(Value::as_str) == Some("item.completed") {
                    events.push(AgentEvent::ToolResult {
                        name,
                        result: codex_tool_result(item),
                    });
                    self.tool_names.remove(&id);
                    self.announced.remove(&id);
                }
            }
            Some("error")
                if value.get("type").and_then(Value::as_str) == Some("item.completed") =>
            {
                let message = item
                    .get("message")
                    .map_or_else(|| compact_json(item), content_text);
                events.push(AgentEvent::Error(format!("Codex error: {message}")));
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct CopilotProtocol {
    tool_names: HashMap<String, String>,
    announced: HashSet<String>,
}

impl CopilotProtocol {
    /// Map `copilot -p --output-format json` JSONL to agent events. Final
    /// assistant text comes from `assistant.message` (streaming deltas are
    /// ignored); tool calls come from its `toolRequests` (deduplicated
    /// against `tool.execution_start`, which repeats them); results come from
    /// `tool.execution_complete`; the terminal `result` line ends the turn.
    /// Copilot reports premium requests and AI units rather than token
    /// counts, so no `Cost` event is emitted.
    pub(crate) fn parse_line(&mut self, line: &str) -> Result<Vec<AgentEvent>, AgentError> {
        let value: Value = serde_json::from_str(line)
            .map_err(|error| AgentError::Protocol(format!("invalid Copilot JSONL: {error}")))?;
        let mut events = Vec::new();
        let data = value.get("data").unwrap_or(&Value::Null);
        match value.get("type").and_then(Value::as_str) {
            Some("assistant.message") => self.translate_message(data, &mut events),
            Some("tool.execution_start") => self.translate_execution_start(data, &mut events),
            Some("tool.execution_complete") => {
                events.push(self.translate_execution_complete(data));
            }
            Some("result") => translate_copilot_result(&value, &mut events),
            Some("error") => {
                let message = data
                    .get("message")
                    .map_or_else(|| compact_json(&value), content_text);
                events.push(AgentEvent::Error(format!("Copilot error: {message}")));
                events.push(AgentEvent::Done);
            }
            _ => {}
        }
        Ok(events)
    }

    fn translate_message(&mut self, data: &Value, events: &mut Vec<AgentEvent>) {
        for request in data
            .get("toolRequests")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            self.announce_tool_call(
                request
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                request
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool"),
                request.get("arguments").unwrap_or(&Value::Null),
                events,
            );
        }
        if let Some(text) = data.get("content").and_then(Value::as_str)
            && !text.is_empty()
        {
            events.push(AgentEvent::Text(text.to_owned()));
        }
    }

    fn translate_execution_start(&mut self, data: &Value, events: &mut Vec<AgentEvent>) {
        self.announce_tool_call(
            data.get("toolCallId")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            data.get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool"),
            data.get("arguments").unwrap_or(&Value::Null),
            events,
        );
    }

    fn announce_tool_call(
        &mut self,
        id: &str,
        raw_name: &str,
        arguments: &Value,
        events: &mut Vec<AgentEvent>,
    ) {
        let name = display_tool_call_name(raw_name, arguments);
        self.tool_names.insert(id.to_owned(), name.clone());
        if self.announced.insert(id.to_owned()) {
            events.push(AgentEvent::ToolCall {
                name,
                arguments: compact_json(arguments),
            });
        }
    }

    fn translate_execution_complete(&mut self, data: &Value) -> AgentEvent {
        let id = data
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let name = self
            .tool_names
            .remove(id)
            .unwrap_or_else(|| "tool".to_owned());
        self.announced.remove(id);
        let result = data
            .get("result")
            .and_then(|result| {
                result
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| {
                        result
                            .get("detailedContent")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
            })
            .or_else(|| data.get("error").map(compact_json))
            .unwrap_or_else(|| {
                if data.get("success").and_then(Value::as_bool) == Some(false) {
                    "tool failed".to_owned()
                } else {
                    "completed".to_owned()
                }
            });
        AgentEvent::ToolResult { name, result }
    }
}

fn translate_copilot_result(value: &Value, events: &mut Vec<AgentEvent>) {
    let exit_code = value.get("exitCode").and_then(Value::as_i64).unwrap_or(0);
    if exit_code == 0 {
        events.push(AgentEvent::Done);
    } else {
        let message = value.get("error").map_or_else(
            || format!("Copilot exited with code {exit_code}"),
            content_text,
        );
        events.push(AgentEvent::Error(format!("Copilot error: {message}")));
        events.push(AgentEvent::Done);
    }
}

fn codex_tool_result(item: &Value) -> String {
    if let Some(error) = item.get("error").filter(|error| !error.is_null()) {
        return content_text(error);
    }
    let result = item
        .get("result")
        .or_else(|| item.get("output"))
        .unwrap_or(&Value::Null);
    if let Some(content) = result.get("content") {
        let text = content_text(content);
        if text != "null" && text != "[]" {
            return text;
        }
    }
    if let Some(structured) = result
        .get("structured_content")
        .filter(|structured| !structured.is_null())
    {
        return compact_json(structured);
    }
    content_text(result)
}

fn token_value(value: &Value, snake: &str, camel: &str) -> Option<u64> {
    value
        .get(snake)
        .or_else(|| value.get(camel))
        .and_then(Value::as_u64)
}

fn nested_token_value(value: &Value, object: &str, field: &str) -> Option<u64> {
    value.get(object)?.get(field)?.as_u64()
}

pub(crate) fn display_tool_name(name: &str) -> String {
    // Copilot joins the MCP server and tool with a dash; every other harness
    // uses the double-underscore form.
    name.strip_prefix("mcp__kinewright__")
        .or_else(|| name.strip_prefix("kinewright-"))
        .unwrap_or(name)
        .to_owned()
}

fn display_tool_call_name(name: &str, arguments: &Value) -> String {
    let display = display_tool_name(name);
    if display == "invoke_capability" {
        arguments
            .get("name")
            .and_then(Value::as_str)
            .map_or(display, str::to_owned)
    } else {
        display
    }
}

fn content_text(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    if let Some(blocks) = value.as_array() {
        let text = blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            return text;
        }
    }
    compact_json(value)
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_recorded_claude_stream_shapes() {
        let fixture = include_str!("../tests/fixtures/claude-stream.jsonl");
        let mut protocol = ClaudeProtocol::default();
        let events = fixture
            .lines()
            .flat_map(|line| protocol.parse_line(line).unwrap())
            .collect::<Vec<_>>();
        assert!(events.contains(&AgentEvent::Text("I will inspect first.".to_owned())));
        assert!(events.contains(&AgentEvent::ToolCall {
            name: "get_timeline_state".to_owned(),
            arguments: "{}".to_owned(),
        }));
        assert!(events.contains(&AgentEvent::ToolResult {
            name: "get_timeline_state".to_owned(),
            result: "project fps=30/1".to_owned(),
        }));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::Cost { .. })),
            "C6_UNKNOWN_TOKENS_ARE_NOT_DISPLAY_ZERO"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AgentEvent::Usage(usage)
            if usage.input.is_none() && usage.output.is_none() && !usage.complete
                && usage.cost_micros == Some(4200))),
            "C6_UNKNOWN_TOKENS_KEEP_REPORTED_COST"
        );
        assert_eq!(events.last(), Some(&AgentEvent::Done));
    }

    #[test]
    fn parses_recorded_codex_jsonl_shapes() {
        let fixture = include_str!("../tests/fixtures/codex-stream.jsonl");
        let mut protocol = CodexProtocol::default();
        let events = fixture
            .lines()
            .flat_map(|line| protocol.parse_line(line).unwrap())
            .collect::<Vec<_>>();
        assert!(events.contains(&AgentEvent::ToolCall {
            name: "probe_echo".to_owned(),
            arguments: "{\"text\":\"mcp-ok\"}".to_owned(),
        }));
        assert!(events.contains(&AgentEvent::ToolResult {
            name: "probe_echo".to_owned(),
            result: "KINEWRIGHT_PROBE:mcp-ok".to_owned(),
        }));
        assert!(events.contains(&AgentEvent::Text(
            "MCP succeeded; no built-in write tool was available.".to_owned()
        )));
        assert!(events.contains(&AgentEvent::Cost {
            input_tokens: 3,
            cached_input_tokens: Some(0),
            cache_creation_input_tokens: Some(0),
            output_tokens: 3,
            reasoning_output_tokens: Some(0),
            cost_usd: None,
        }));
        assert_eq!(events.last(), Some(&AgentEvent::Done));
    }

    #[test]
    fn malformed_protocol_lines_report_driver_errors() {
        assert!(ClaudeProtocol::default().parse_line("not-json").is_err());
        assert!(CodexProtocol::default().parse_line("{").is_err());
        assert!(CopilotProtocol::default().parse_line("not-json").is_err());
    }

    #[test]
    fn parses_recorded_copilot_jsonl_shapes() {
        let fixture = include_str!("../tests/fixtures/copilot-stream.jsonl");
        let mut protocol = CopilotProtocol::default();
        let events = fixture
            .lines()
            .flat_map(|line| protocol.parse_line(line).unwrap())
            .collect::<Vec<_>>();
        // toolRequests and tool.execution_start describe the same call once.
        let calls = events
            .iter()
            .filter(|event| matches!(event, AgentEvent::ToolCall { .. }))
            .count();
        assert_eq!(calls, 1);
        assert!(events.contains(&AgentEvent::ToolCall {
            name: "bash".to_owned(),
            arguments: r#"{"command":"echo TOOL-PROBE-OK","description":"Run the exact requested shell command once and capture its output","initial_wait":10,"mode":"sync"}"#.to_owned(),
        }));
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolResult { name, result }
                if name == "bash" && result.contains("TOOL-PROBE-OK")
        )));
        assert!(events.contains(&AgentEvent::Text("TOOL-PROBE-OK".to_owned())));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, AgentEvent::Cost { .. }))
        );
        assert_eq!(events.last(), Some(&AgentEvent::Done));
    }

    #[test]
    fn copilot_mcp_tool_names_strip_the_server_prefix() {
        let events = CopilotProtocol::default()
            .parse_line(
                r#"{"type":"assistant.message","data":{"messageId":"m","content":"","toolRequests":[{"toolCallId":"t","name":"kinewright-get_timeline_state","arguments":{}}]}}"#,
            )
            .unwrap();
        assert!(
            matches!(events.first(), Some(AgentEvent::ToolCall { name, .. }) if name == "get_timeline_state")
        );
    }

    #[test]
    fn copilot_failure_results_report_errors_and_done() {
        let events = CopilotProtocol::default()
            .parse_line(r#"{"type":"result","exitCode":1,"error":"model overloaded"}"#)
            .unwrap();
        assert_eq!(
            events,
            vec![
                AgentEvent::Error("Copilot error: model overloaded".to_owned()),
                AgentEvent::Done,
            ]
        );
    }

    #[test]
    fn claude_usage_normalizes_cache_reads_and_writes_into_total_input() {
        let events = ClaudeProtocol::default()
            .parse_line(
                r#"{"type":"result","is_error":false,"modelUsage":{"claude":{"inputTokens":20,"cacheReadInputTokens":80,"cacheCreationInputTokens":10,"outputTokens":12}},"total_cost_usd":0.01}"#,
            )
            .unwrap();
        assert_eq!(
            events[1],
            AgentEvent::Cost {
                input_tokens: 110,
                cached_input_tokens: Some(80),
                cache_creation_input_tokens: Some(10),
                output_tokens: 12,
                reasoning_output_tokens: None,
                cost_usd: Some(0.01),
            }
        );
    }

    #[test]
    fn s4b_c6_claude_display_cost_never_mixes_sources_or_zero_fills() {
        let cost = |line: &str| {
            ClaudeProtocol::default()
                .parse_line(line)
                .unwrap()
                .into_iter()
                .find(|event| matches!(event, AgentEvent::Cost { .. }))
        };
        // Only modelUsage is authoritative; overlapping main-loop usage is ignored.
        assert_eq!(
            cost(
                r#"{"type":"result","usage":{"input_tokens":5,"output_tokens":2},"modelUsage":{"m":{"inputTokens":9,"cacheReadInputTokens":70,"cacheCreationInputTokens":3,"outputTokens":9}}}"#
            ),
            Some(AgentEvent::Cost {
                input_tokens: 82,
                cached_input_tokens: Some(70),
                cache_creation_input_tokens: Some(3),
                output_tokens: 9,
                reasoning_output_tokens: None,
                cost_usd: None,
            }),
            "C6_NO_MIXED_USAGE_SOURCES"
        );
        // Unknown input or output shows no Cost instead of a zero.
        for line in [
            r#"{"type":"result","is_error":false}"#,
            r#"{"type":"result","usage":{"output_tokens":2}}"#,
            r#"{"type":"result","modelUsage":{"m":{"inputTokens":3}}}"#,
        ] {
            assert_eq!(cost(line), None, "C6_NO_ZERO_FILLED_COST {line}");
        }
        // Done still ends the legacy turn either way.
        assert!(matches!(
            ClaudeProtocol::default()
                .parse_line(r#"{"type":"result","is_error":false}"#)
                .unwrap()
                .last(),
            Some(AgentEvent::Done)
        ));
    }

    #[test]
    fn te13_fix1_unknown_cost_does_not_advance_display_watermarks() {
        let mut protocol = ClaudeProtocol::default();
        let first = protocol.parse_line(r#"{"type":"result","uuid":"a","modelUsage":{"m":{"inputTokens":10,"outputTokens":20,"cacheCreationInputTokens":3}}}"#).unwrap();
        assert!(
            !first
                .iter()
                .any(|event| matches!(event, AgentEvent::Cost { .. })),
            "TE13_FIX1_UNKNOWN_COST_DROPPED"
        );
        let second = protocol.parse_line(r#"{"type":"result","uuid":"b","modelUsage":{"m":{"inputTokens":14,"outputTokens":50,"cacheReadInputTokens":7,"cacheCreationInputTokens":8}}}"#).unwrap();
        let total = second
            .iter()
            .filter_map(|event| match event {
                AgentEvent::Cost {
                    input_tokens,
                    output_tokens,
                    ..
                } => Some(input_tokens + output_tokens),
                _ => None,
            })
            .sum::<u64>();
        assert_eq!(total, 79, "TE13_FIX1_DISPLAY_WATERMARK_79");
    }

    #[test]
    fn compact_dispatch_reports_the_underlying_capability_name() {
        let events = CodexProtocol::default()
            .parse_line(
                r#"{"type":"item.started","item":{"id":"tool-1","type":"mcp_tool_call","tool":"mcp__kinewright__invoke_capability","arguments":{"name":"get_timeline_transcript","arguments":{}}}}"#,
            )
            .unwrap();
        assert_eq!(
            events,
            vec![AgentEvent::ToolCall {
                name: "get_timeline_transcript".to_owned(),
                arguments: r#"{"arguments":{},"name":"get_timeline_transcript"}"#.to_owned(),
            }]
        );
    }
}
