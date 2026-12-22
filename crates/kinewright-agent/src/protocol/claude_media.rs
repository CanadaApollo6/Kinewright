use super::limits::{EchoAdapter, Frames};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::io;

const MAX_ECHO_BYTES: usize = 8 * 1024 * 1024;
const SUMMARY: &str =
    r#"[{"type":"text","text":"Media returned by Kinewright. Model receipt unconfirmed."}]"#;

impl<R: io::Read> Frames<R> {
    pub(crate) fn claude(reader: R) -> Self {
        Self::with_echo(
            reader,
            EchoAdapter {
                prefix: br#"{"type":"user","message":"#,
                limit: MAX_ECHO_BYTES,
                compact,
            },
        )
    }
}

#[derive(Deserialize)]
struct Echo<'a> {
    #[serde(borrow)]
    message: Message<'a>,
    #[serde(borrow)]
    tool_use_result: &'a RawValue,
}

#[derive(Deserialize)]
struct Message<'a> {
    role: &'a str,
    #[serde(borrow)]
    content: [ToolResult<'a>; 1],
}

#[derive(Deserialize)]
struct ToolResult<'a> {
    r#type: &'a str,
    tool_use_id: &'a str,
    #[serde(default)]
    is_error: bool,
    #[serde(borrow)]
    content: &'a RawValue,
}

#[derive(Deserialize)]
struct StructuredResult<'a> {
    #[serde(borrow)]
    content: &'a RawValue,
    #[serde(borrow, rename = "structuredContent")]
    _manifest: &'a RawValue,
}

fn compact(frame: &[u8]) -> io::Result<String> {
    let refused = || io::Error::new(io::ErrorKind::InvalidData, "ingress: frame_capacity");
    let line = std::str::from_utf8(frame).map_err(|_| refused())?;
    let echo: Echo<'_> = serde_json::from_str(line).map_err(|_| refused())?;
    let [result] = echo.message.content;
    let blocks = result.content.get();
    let duplicate = echo.tool_use_result.get();
    let duplicate = if duplicate.starts_with('{') {
        let wrapped: StructuredResult<'_> =
            serde_json::from_str(duplicate).map_err(|_| refused())?;
        wrapped.content.get()
    } else {
        duplicate
    };
    if echo.message.role != "user"
        || result.r#type != "tool_result"
        || result.tool_use_id.is_empty()
        || result.is_error
        || !blocks.starts_with('[')
        || blocks != duplicate
        || !(blocks.contains(
            r#"{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":""#,
        ) || blocks.contains(
            r#"{"type":"image","source":{"type":"base64","media_type":"image/png","data":""#,
        ))
    {
        return Err(refused());
    }
    Ok(line.replacen(blocks, SUMMARY, 2))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ClaudeProtocol, limits::FRAME_BYTES};
    use kinewright_core::AgentEvent;

    fn echo(mime: &str, bytes: usize) -> String {
        let data = "a".repeat(bytes);
        let blocks = format!(
            r#"[{{"type":"image","source":{{"type":"base64","media_type":"{mime}","data":"{data}"}}}}]"#
        );
        format!(
            r#"{{"type":"user","message":{{"role":"user","content":[{{"tool_use_id":"t1","type":"tool_result","content":{blocks}}}]}},"tool_use_result":{blocks}}}"#
        )
    }

    #[test]
    fn duplicate_pictures_keep_tool_identity_and_the_following_event() {
        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__kinewright__invoke_capability","input":{"name":"get_review_range"}}]}}"#;
        let line = echo("image/jpeg", FRAME_BYTES * 8);
        let stream = format!(
            "{call}\n{line}\n{}\n",
            r#"{"type":"result","is_error":false}"#
        );
        let mut frames = Frames::claude(stream.as_bytes());
        let mut protocol = ClaudeProtocol::default();
        protocol
            .parse_line(&frames.next().unwrap().unwrap())
            .unwrap();
        let result = frames.next().unwrap().unwrap();
        assert!(result.len() < FRAME_BYTES);
        let events = protocol.parse_line(&result).unwrap();
        assert!(events.iter().any(|event| matches!(event,
            AgentEvent::ToolResult { name, result }
                if name == "get_review_range" && result.contains("unconfirmed")
        )));
        let next = protocol
            .parse_line(&frames.next().unwrap().unwrap())
            .unwrap();
        assert!(next.contains(&AgentEvent::Done));
    }

    #[test]
    fn overview_echo_keeps_the_manifest_without_the_contact_sheet() {
        let mut line = echo("image/png", FRAME_BYTES);
        line.pop();
        let line = line.replace(r#""tool_use_result":"#, r#""tool_use_result":{"content":"#)
            + r#","structuredContent":{"format":"frames_and_audio"}}}"#;
        let summary = Frames::claude(line.as_bytes()).next().unwrap().unwrap();
        assert!(summary.contains("frames_and_audio"));
        assert!(!summary.contains("base64"));
    }

    #[test]
    fn oversized_nonmedia_or_mismatched_results_still_stop_the_reader() {
        let line = echo("image/png", FRAME_BYTES);
        for invalid in [
            echo("text/plain", FRAME_BYTES),
            line.replace("\"image\"", "\"text\""),
            line.replacen("image/png", "image/jpeg", 1),
            line.replace("tool_result", "other"),
            line.replace("\"tool_use_id\"", "\"is_error\":true,\"tool_use_id\""),
            line.replace("\"user\"", "\"assistant\""),
            echo("image/png", MAX_ECHO_BYTES / 2),
        ] {
            let mut frames = Frames::claude(invalid.as_bytes());
            assert!(frames.next().unwrap().is_err());
            assert!(frames.next().is_none());
        }
    }
}
