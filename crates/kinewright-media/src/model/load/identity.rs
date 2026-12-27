//! What a file calls its own parts. A stable key is built from node names alone.
//! Any other key includes the digest of the whole file.

use super::{Node, check_cancel, valid_name};
use kinewright_core::MediaError;

/// One digest for each rig node whose name and ancestors' names are all usable.
pub(super) fn paths(
    root: &gltf::json::Root,
    nodes: &[Node],
    sources: &[usize],
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Option<String>>, MediaError> {
    // Chain digests from parent to child, so a deep hierarchy is never spelled out per node.
    let mut paths: Vec<Option<String>> = Vec::with_capacity(nodes.len());
    for (node, &source) in nodes.iter().zip(sources) {
        check_cancel(cancelled)?;
        let parent = node
            .parent
            .map_or(Some(""), |index| paths[index].as_deref());
        let name = root.nodes[source].name.as_deref().filter(|s| named(s));
        let path = parent.zip(name).map(|(parent, name)| {
            let fields = ["kinewright model path 1", parent, name];
            digest(&fields.map(str::as_bytes))
        });
        paths.push(path);
    }
    Ok(paths)
}

/// Hashes the file the first time a key needs it, and never again.
pub(super) struct FileDigest<'a> {
    bytes: &'a [u8],
    hex: Option<String>,
}

impl<'a> FileDigest<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, hex: None }
    }

    pub fn hex(&mut self, cancelled: &dyn Fn() -> bool) -> Result<&str, MediaError> {
        let hex = match self.hex.take() {
            Some(hex) => hex,
            None => file_digest(self.bytes, cancelled)?,
        };
        Ok(self.hex.insert(hex))
    }
}

pub(super) fn named(name: &str) -> bool {
    valid_name(name) && !name.trim().is_empty()
}

fn file_digest(bytes: &[u8], cancelled: &dyn Fn() -> bool) -> Result<String, MediaError> {
    use std::fmt::Write as _;
    let mut hash = kinewright_hash::Sha256::new();
    for chunk in bytes.chunks(1024 * 1024) {
        check_cancel(cancelled)?;
        hash.update(chunk);
    }
    let mut encoded = String::with_capacity(64);
    for byte in hash.finalize() {
        let _ = write!(encoded, "{byte:02x}");
    }
    Ok(encoded)
}

pub(super) fn digest(fields: &[&[u8]]) -> String {
    let mut data = Vec::new();
    for field in fields {
        data.extend((field.len() as u64).to_le_bytes());
        data.extend_from_slice(field);
    }
    crate::sha256_bytes(&data)
}

/// Up to 31 bytes of readable text. Many draws can share one very long name.
pub(super) fn label(name: &str) -> Option<String> {
    let mut text = String::new();
    for c in name.chars().take(256) {
        let c = if c.is_control() || matches!(c, '"' | '\\' | '#' | '@') {
            ' '
        } else {
            c
        };
        if text.is_empty() && c.is_whitespace() {
            continue;
        }
        if text.len() + c.len_utf8() > 31 {
            break;
        }
        text.push(c);
    }
    text.truncate(text.trim_end().len());
    (!text.is_empty()).then_some(text)
}
