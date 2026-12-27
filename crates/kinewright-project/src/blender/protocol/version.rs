//! Blender version banner parsing and validation.

use super::limits::{MAX_WIRE_BYTES, is_canonical_sha256, is_lower_hex_byte};
use serde::{Deserialize, Serialize};

const MIN_BUILD_HEX_LEN: usize = 7;
const MAX_BUILD_HEX_LEN: usize = 64;
const UNKNOWN_BUILD_PREFIX: &str = "unknown-sha256:";
const VERSION_OUTPUT_DOMAIN: &[u8] = b"kinewright/blender-version-output/v1\0";

#[derive(Clone, Debug, PartialEq, Eq)]
enum RawBuildHash {
    Hex(String),
    Unknown,
}

/// Supported Blender release version and build identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    /// Canonical numeric release string, such as `"5.2.6"` or `"5.3.1"`.
    pub version: String,
    /// Upstream lowercase hexadecimal build hash, or a domain-separated SHA-256
    /// digest of the bounded version output when a distro build reports
    /// `unknown`.
    pub build: String,
}

impl Version {
    /// Parse `blender --version` output into a supported Blender release.
    ///
    /// Accepts Blender 5.2.3 or newer in the 5.2 LTS line and any 5.3.x
    /// release, rejects prereleases and conflicting banners, ignores extra
    /// system diagnostics, and maps a distro `build hash: unknown` line to a
    /// prefixed SHA-256 digest of the bounded version output.
    ///
    /// # Errors
    /// Returns a short message if the output is empty, exceeds 65,536 bytes,
    /// contains NUL bytes, is malformed or ambiguous, reports a prerelease or
    /// unsupported version, or lacks an unambiguous build hash line.
    pub fn parse(output: &str) -> Result<Self, String> {
        if output.is_empty() {
            return Err("Blender version output is empty".to_owned());
        }
        if output.len() > MAX_WIRE_BYTES {
            return Err(format!(
                "Blender version output exceeds {MAX_WIRE_BYTES} bytes"
            ));
        }
        if output.contains('\0') {
            return Err("Blender version output contains NUL byte".to_owned());
        }

        let mut parsed_version: Option<String> = None;
        let mut banner_hash: Option<RawBuildHash> = None;
        let mut build_hash_line: Option<RawBuildHash> = None;

        for raw_line in output.lines() {
            let line = raw_line.trim_end_matches([' ', '\t', '\r']);
            if let Some(rest) = line.strip_prefix("Blender ") {
                if rest == "quit" {
                    continue;
                }
                let (ver, hash) = parse_banner_line(rest)?;
                record_banner(&mut parsed_version, &mut banner_hash, ver, hash)?;
            } else if let Some(rest) = line
                .trim_start_matches([' ', '\t'])
                .strip_prefix("build hash:")
            {
                if rest.chars().any(char::is_control) {
                    return Err("Blender build hash line contains control characters".to_owned());
                }
                if build_hash_line.is_some() {
                    return Err("duplicate build hash line in Blender version output".to_owned());
                }
                build_hash_line = Some(parse_build_hash_token(rest.trim())?);
            }
        }

        let version = parsed_version.ok_or_else(|| "missing Blender version banner".to_owned())?;
        let line_hash =
            build_hash_line.ok_or_else(|| "missing Blender build hash line".to_owned())?;
        if let Some(ref header_hash) = banner_hash
            && header_hash != &line_hash
        {
            return Err("Blender banner hash conflicts with build hash line".to_owned());
        }

        let build = match line_hash {
            RawBuildHash::Hex(hex) => hex,
            RawBuildHash::Unknown => unknown_build_digest(output),
        };
        Ok(Self { version, build })
    }
}

pub(super) fn validate_version(version: &Version) -> Result<(), String> {
    parse_supported_numeric_version(&version.version)?;
    if let Some(digest) = version.build.strip_prefix(UNKNOWN_BUILD_PREFIX) {
        if !is_canonical_sha256(digest) {
            return Err("invalid fallback Blender build digest".to_owned());
        }
        return Ok(());
    }
    if !(MIN_BUILD_HEX_LEN..=MAX_BUILD_HEX_LEN).contains(&version.build.len())
        || !version.build.bytes().all(is_lower_hex_byte)
    {
        return Err("Blender build hash must be lowercase hexadecimal".to_owned());
    }
    Ok(())
}

fn record_banner(
    parsed_version: &mut Option<String>,
    banner_hash: &mut Option<RawBuildHash>,
    ver: String,
    hash: Option<RawBuildHash>,
) -> Result<(), String> {
    if let Some(existing) = parsed_version.as_deref() {
        if existing != ver {
            return Err("ambiguous Blender versions in version output".to_owned());
        }
    } else {
        *parsed_version = Some(ver);
    }
    if let Some(found_hash) = hash {
        if let Some(existing_hash) = banner_hash.as_ref() {
            if existing_hash != &found_hash {
                return Err("conflicting build hashes in Blender version banners".to_owned());
            }
        } else {
            *banner_hash = Some(found_hash);
        }
    }
    Ok(())
}

fn parse_banner_line(rest: &str) -> Result<(String, Option<RawBuildHash>), String> {
    if rest.chars().any(char::is_control) {
        return Err("Blender version banner contains control characters".to_owned());
    }
    let (version_token, mut tail) = rest.split_once(' ').unwrap_or((rest, ""));
    let version = parse_supported_numeric_version(version_token)?;
    if tail.is_empty() || tail == "LTS" {
        return Ok((version, None));
    }
    if let Some(after_lts) = tail.strip_prefix("LTS ") {
        tail = after_lts;
    }
    let Some(inner) = tail.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
        return Err(format!(
            "unsupported or prerelease Blender banner: Blender {rest}"
        ));
    };
    if inner.contains('(') || inner.contains(')') {
        return Err("malformed Blender banner metadata".to_owned());
    }
    let Some(after_hash) = inner.strip_prefix("hash ") else {
        return Err(format!(
            "unsupported or prerelease Blender banner: Blender {rest}"
        ));
    };
    let (hash_token, meta) = after_hash.split_once(' ').unwrap_or((after_hash, ""));
    if !meta.is_empty() && !meta.starts_with("built ") {
        return Err("malformed Blender banner build metadata".to_owned());
    }
    let hash = parse_build_hash_token(hash_token)?;
    Ok((version, Some(hash)))
}

fn parse_supported_numeric_version(raw: &str) -> Result<String, String> {
    let mut parts = raw.split('.');
    let (Some(major_str), Some(minor_str), Some(patch_str), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("invalid Blender version number: {raw}"));
    };
    let major = parse_canonical_component(major_str, raw)?;
    let minor = parse_canonical_component(minor_str, raw)?;
    let patch = parse_canonical_component(patch_str, raw)?;
    let supported = (major == 5 && minor == 2 && patch >= 3) || (major == 5 && minor == 3);
    if !supported {
        return Err(format!(
            "unsupported Blender version {raw}; requires 5.2.3+ or 5.3.x"
        ));
    }
    Ok(format!("{major}.{minor}.{patch}"))
}

fn parse_canonical_component(part: &str, full: &str) -> Result<u32, String> {
    if part.is_empty()
        || !part.bytes().all(|byte| byte.is_ascii_digit())
        || (part.len() > 1 && part.starts_with('0'))
    {
        return Err(format!("invalid Blender version number: {full}"));
    }
    part.parse::<u32>()
        .map_err(|_| format!("invalid Blender version number: {full}"))
}

fn parse_build_hash_token(raw: &str) -> Result<RawBuildHash, String> {
    if raw.eq_ignore_ascii_case("unknown") {
        return Ok(RawBuildHash::Unknown);
    }
    if (MIN_BUILD_HEX_LEN..=MAX_BUILD_HEX_LEN).contains(&raw.len())
        && raw.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Ok(RawBuildHash::Hex(raw.to_ascii_lowercase()));
    }
    Err("invalid Blender build hash".to_owned())
}

fn unknown_build_digest(output: &str) -> String {
    let mut preimage = Vec::with_capacity(VERSION_OUTPUT_DOMAIN.len() + output.len());
    preimage.extend_from_slice(VERSION_OUTPUT_DOMAIN);
    preimage.extend_from_slice(output.as_bytes());
    format!(
        "{UNKNOWN_BUILD_PREFIX}{}",
        kinewright_hash::sha256_bytes(&preimage)
    )
}
