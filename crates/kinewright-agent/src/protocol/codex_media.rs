//! Codex echoes MCP results on stdout after forwarding them to the model.
//! Discard large media copies before parsing progress and usage events.
//! This adapter only runs in the ordinary Codex driver.
use super::limits::FRAME_BYTES;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::io;

// Six seconds of stereo PCM16 plus twelve RGBA thumbnails, base64 and JSON.
const MAX_ECHO_BYTES: usize = 4 * 1024 * 1024;
const SUMMARY: &str = r#"{"content":[{"type":"text","text":"Media returned by Kinewright. Model receipt unconfirmed."}]}"#;

impl<R: io::Read> super::limits::Frames<R> {
    pub(crate) fn codex(reader: R) -> Self {
        Self::with_echo(
            reader,
            super::limits::EchoAdapter {
                prefix: br#"{"type":"item.completed","item":{"#,
                limit: MAX_ECHO_BYTES,
                compact,
            },
        )
    }
}

// Borrow only the fields needed to identify an echo. Preserve every field
// outside the result, including arguments, event identity and accounting.
#[derive(Deserialize)]
struct Completion<'a> {
    r#type: &'a str,
    #[serde(borrow)]
    item: ToolCall<'a>,
}

#[derive(Deserialize)]
struct ToolCall<'a> {
    r#type: &'a str,
    server: &'a str,
    tool: &'a str,
    #[serde(borrow)]
    arguments: Invocation<'a>,
    #[serde(borrow)]
    result: &'a RawValue,
    #[serde(rename = "error")]
    _error: (),
    status: &'a str,
}

#[derive(Deserialize)]
struct Invocation<'a> {
    name: &'a str,
}

fn compact(frame: &[u8]) -> io::Result<String> {
    let refused = || io::Error::new(io::ErrorKind::InvalidData, "ingress: frame_capacity");
    let raw = std::str::from_utf8(frame).map_err(|_| refused())?;
    let event: Completion<'_> = serde_json::from_str(raw).map_err(|_| refused())?;
    let item = event.item;
    let result = item.result.get();
    if event.r#type != "item.completed"
        || item.r#type != "mcp_tool_call"
        || item.server != "kinewright"
        || item.tool != "invoke_capability"
        || item.status != "completed"
        || !result.starts_with('{')
        || !matches!(
            item.arguments.name,
            "get_review_range"
                | "get_frame_at"
                | "get_composite_shot"
                | "get_timeline_storyboard"
                | "get_source_storyboard"
                | "get_source_shot_board"
                | "get_cut_neighborhoods"
                | "get_delivery_variant_storyboard"
                | "render_color_proof"
                | "inspect_grade_matte"
        )
        || !(result.contains("image/png")
            || result.contains("image/jpeg")
            || result.contains("audio/wav"))
        || raw.len() - result.len() + SUMMARY.len() > FRAME_BYTES
    {
        return Err(refused());
    }
    Ok(raw.replacen(result, SUMMARY, 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{CodexProtocol, limits::Frames};
    use kinewright_core::AgentEvent;

    fn completion(kind: &str, bytes: usize) -> String {
        format!(
            r#"{{"type":"item.completed","item":{{"id":"item_0","type":"mcp_tool_call","server":"kinewright","tool":"invoke_capability","arguments":{{"name":"{kind}"}},"result":{{"content":[{{"type":"audio","data":"{}","mimeType":"audio/wav"}}],"structured_content":null}},"error":null,"status":"completed"}}}}"#,
            "A".repeat(bytes)
        )
    }

    #[test]
    fn verbose_media_echo_preserves_tool_identity_and_the_next_event() {
        let echo = completion("get_review_range", FRAME_BYTES * 16);
        let stream = format!(
            "{echo}\n{}\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":2}}"#
        );
        assert!(Frames::new(stream.as_bytes()).next().unwrap().is_err());
        let mut frames = Frames::codex(stream.as_bytes());
        let mut protocol = CodexProtocol::default();
        let first = frames.next().unwrap().unwrap();
        assert!(first.len() < FRAME_BYTES);
        assert!(!first.contains("AAAA"));
        let events = protocol.parse_line(&first).unwrap();
        assert!(events.iter().any(|event| matches!(event, AgentEvent::ToolResult {name, result} if name == "get_review_range" && result.contains("unconfirmed"))));
        let next = protocol
            .parse_line(&frames.next().unwrap().unwrap())
            .unwrap();
        assert!(next.contains(&AgentEvent::Done));
        assert!(frames.next().is_none());
    }

    #[test]
    fn malformed_or_unrelated_lines_still_stop_the_reader() {
        let echo = completion("get_review_range", FRAME_BYTES);
        for line in [
            completion("get_timeline_state", FRAME_BYTES),
            completion("get_review_range", MAX_ECHO_BYTES),
            echo.replace("kinewright", "other"),
            echo.replace("audio/wav", "text/plain"),
            echo.replace("item.completed", "item.started"),
            echo.replace(r#""status":"completed""#, r#""status":"failed""#),
            echo.replace(r#""error":null"#, r#""error":"denied""#),
            echo.replace("AAAA", "A\\zA"),
            echo[..echo.len() - 1].to_owned(),
        ] {
            let mut frames = Frames::codex(line.as_bytes());
            assert!(frames.next().unwrap().is_err());
            assert!(frames.next().is_none());
        }
    }
}
