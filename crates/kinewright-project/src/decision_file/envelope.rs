use std::{fmt::Write as _, num::NonZeroU32};

use kinewright_hash::Sha256;
use serde::{Deserialize, Serialize};

use super::Binding;
use crate::{
    LockfileClaim,
    decisions::{MAX_BODY_BYTES, MAX_EVENTS, MAX_LINE_BYTES},
};

const HEADER_LIMIT: usize = 2048;
pub(super) const FILE_LIMIT: usize = HEADER_LIMIT + MAX_BODY_BYTES;
const INVALID: &str = "The decision log is incomplete or damaged.";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "code", rename_all = "snake_case", deny_unknown_fields)]
enum Warning {
    LockReclaimed {
        claimed_at_unix: u64,
        previous_pid: Option<NonZeroU32>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Header {
    format_version: u8,
    log_id: String,
    project: Binding,
    count: usize,
    warning: Option<Warning>,
    sha256: String,
}

#[derive(Debug)]
pub(super) struct Envelope {
    header: Header,
    pub bytes: Vec<u8>,
    body_start: usize,
    pub head: String,
}

impl Warning {
    fn from_claim(claim: &LockfileClaim) -> Option<Self> {
        claim
            .reclaimed_from
            .as_ref()
            .map(|owner| Warning::LockReclaimed {
                claimed_at_unix: claim.started_at_unix,
                previous_pid: NonZeroU32::new(owner.pid),
            })
    }
}

impl Envelope {
    pub(super) fn has_warning(&self, claim: &LockfileClaim) -> bool {
        self.header.warning == Warning::from_claim(claim)
    }

    pub fn body(&self) -> &[u8] {
        &self.bytes[self.body_start..]
    }

    pub fn project(&self) -> &Binding {
        &self.header.project
    }

    pub fn warning(&self) -> Option<serde_json::Value> {
        let Warning::LockReclaimed {
            claimed_at_unix,
            previous_pid,
        } = self.header.warning.as_ref()?;
        let mut warning =
            serde_json::json!({"code": "lock_reclaimed", "claimed_at_unix": claimed_at_unix});
        if let Some(pid) = previous_pid {
            warning["previous_pid"] = serde_json::json!(pid);
        } else {
            warning["previous_unreadable"] = true.into();
        }
        Some(warning)
    }

    pub fn decode(bytes: Vec<u8>) -> Result<Self, String> {
        let body_start = bytes.iter().position(|b| *b == b'\n').ok_or(INVALID)? + 1;
        if body_start > HEADER_LIMIT {
            return Err(INVALID.into());
        }
        let (line, body) = bytes.split_at(body_start);
        let header: Header = serde_json::from_slice(line).map_err(|_| INVALID)?;
        if header.format_version != 1
            || !hex(&header.log_id, 32)
            || !hex(&header.project.sha256, 64)
            || header.count != record_count(body)?
            || header.sealed_line(body)? != line
        {
            return Err(INVALID.into());
        }
        let head = digest(header.log_id.as_bytes(), body);
        Ok(Self {
            header,
            bytes,
            body_start,
            head,
        })
    }

    pub fn encode(
        previous: Option<&Self>,
        claim: &LockfileClaim,
        project: &Binding,
        body: &[u8],
        fresh_id: bool,
    ) -> Result<Self, String> {
        let count = record_count(body)?;
        let log_id = match previous {
            Some(log) if !fresh_id => log.header.log_id.clone(),
            _ => random_id()?,
        };
        let warning = Warning::from_claim(claim)
            .or_else(|| previous.and_then(|log| log.header.warning.clone()));
        let header = Header {
            format_version: 1,
            log_id,
            project: project.clone(),
            count,
            warning,
            sha256: String::new(),
        };
        let mut bytes = header.sealed_line(body)?;
        let body_start = bytes.len();
        let head = digest(header.log_id.as_bytes(), body);
        bytes.extend_from_slice(body);
        Ok(Self {
            header,
            bytes,
            body_start,
            head,
        })
    }
}

impl Header {
    // The checksum covers the canonical header with an empty checksum slot and the exact body.
    fn sealed_line(&self, body: &[u8]) -> Result<Vec<u8>, String> {
        let mut header = self.clone();
        header.sha256.clear();
        header.sha256 = digest(&serde_json::to_vec(&header).map_err(|_| INVALID)?, body);
        let mut line = serde_json::to_vec(&header).map_err(|_| INVALID)?;
        line.push(b'\n');
        if line.len() > HEADER_LIMIT {
            return Err(INVALID.into());
        }
        Ok(line)
    }
}

fn record_count(body: &[u8]) -> Result<usize, String> {
    if body.len() > MAX_BODY_BYTES {
        return Err("The decision log exceeds 512 KiB.".into());
    }
    let mut count = 0;
    for line in body.split_inclusive(|b| *b == b'\n') {
        count += 1;
        if count > MAX_EVENTS || line.len() > MAX_LINE_BYTES {
            return Err("Decision logs allow 256 records of up to 2048 bytes each.".into());
        }
        if !line.ends_with(b"\n")
            || line.contains(&b'\r')
            || serde_json::from_slice::<&serde_json::value::RawValue>(line).is_err()
        {
            return Err(INVALID.into());
        }
    }
    Ok(count)
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(super) fn random_id() -> Result<String, String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

pub(super) fn digest(prefix: &[u8], body: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(prefix);
    hash.update(body);
    let mut result = String::with_capacity(64);
    for byte in hash.finalize() {
        let _ = write!(result, "{byte:02x}");
    }
    result
}
