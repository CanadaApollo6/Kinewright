//! Shared wire limits and validation helpers for the Blender protocol.

pub(super) const MAX_WIRE_BYTES: usize = 65_536;
pub(super) const MIN_FRAME: i32 = -1_048_574;
pub(super) const MAX_FRAME: i32 = 1_048_574;
pub(super) const MAX_CAMERAS: usize = 256;
pub(super) const MAX_UNPACKED: usize = 32;
pub(super) const MAX_NAME_BYTES: usize = 256;
pub(super) const MAX_VIEW_BYTES: usize = 128;
pub(super) const MAX_DIMENSION: u32 = 8_192;
pub(super) const MAX_PIXELS: u64 = 33_554_432;
pub(super) const MAX_RENDER_FRAMES: u32 = 100_000;
pub(super) const MAX_SAMPLES: u32 = 4_096;
pub(super) const MAX_FPS: u64 = 240;
pub(super) const MAX_FPS_NUM: u32 = 1_000_000;
pub(super) const MAX_FPS_DEN: u32 = 100_000;

pub(super) fn check_wire_size(bytes: &[u8], label: &str) -> Result<(), String> {
    if bytes.len() > MAX_WIRE_BYTES {
        return Err(format!("{label} exceeds {MAX_WIRE_BYTES} bytes"));
    }
    if bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err(format!("{label} must be a JSON object"));
    }
    Ok(())
}

pub(super) fn validate_text(value: &str, max_bytes: usize, label: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if value.len() > max_bytes {
        return Err(format!("{label} exceeds {max_bytes} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{label} contains control characters"));
    }
    Ok(())
}

pub(super) fn validate_unpacked_name(name: &str) -> Result<(), String> {
    validate_text(name, MAX_NAME_BYTES, "unpacked resource name")?;
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err("unpacked resource name must not contain a host path".to_owned());
    }
    Ok(())
}

pub(super) fn validate_frame_bounds(start: i32, end: i32, label: &str) -> Result<(), String> {
    if !(MIN_FRAME..=MAX_FRAME).contains(&start) || !(MIN_FRAME..=MAX_FRAME).contains(&end) {
        return Err(format!(
            "{label} frames must stay within {MIN_FRAME}..={MAX_FRAME}"
        ));
    }
    if start > end {
        return Err(format!("{label} start frame must not exceed end frame"));
    }
    Ok(())
}

pub(super) const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let rem = a % b;
        a = b;
        b = rem;
    }
    a
}

pub(super) fn validate_fps_reduced(fps_num: u32, fps_den: u32) -> Result<(), String> {
    if fps_num == 0 || fps_den == 0 {
        return Err("frame rate must be positive".to_owned());
    }
    if gcd(fps_num, fps_den) != 1 {
        return Err("frame rate ratio must be reduced".to_owned());
    }
    Ok(())
}

pub(super) fn validate_render_fps(fps_num: u32, fps_den: u32) -> Result<(), String> {
    validate_fps_reduced(fps_num, fps_den)?;
    if fps_num > MAX_FPS_NUM || fps_den > MAX_FPS_DEN {
        return Err("frame rate ratio exceeds driver limits".to_owned());
    }
    let num = u64::from(fps_num);
    let den = u64::from(fps_den);
    if num < den || num > den * MAX_FPS {
        return Err(format!("frame rate must be between 1 and {MAX_FPS} fps"));
    }
    Ok(())
}

pub(super) const fn is_lower_hex_byte(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}

pub(super) fn is_canonical_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(is_lower_hex_byte)
}

pub(super) fn validate_sha256(value: &str, label: &str) -> Result<(), String> {
    if !is_canonical_sha256(value) {
        return Err(format!(
            "{label} must be a 64-character lowercase SHA-256 hex digest"
        ));
    }
    Ok(())
}

pub(super) fn validate_supported_view(view: &str) -> Result<(), String> {
    validate_text(view, MAX_VIEW_BYTES, "colour view")?;
    let trimmed = view.trim();
    if trimmed.eq_ignore_ascii_case("unsupported")
        || trimmed.eq_ignore_ascii_case("raw")
        || trimmed.eq_ignore_ascii_case("filmic log")
        || trimmed.eq_ignore_ascii_case("false color")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return Err(format!("unsupported colour view: {view}"));
    }
    Ok(())
}
