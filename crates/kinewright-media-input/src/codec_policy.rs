//! The format and decoder policy from the pinned `FFmpeg` build profile, and the
//! one stream choice the ordinary editor, Studio and its confined helper share.
use ffmpeg_next::{
    codec::Id,
    format::{context::Input, stream::Disposition, stream::Stream},
    media::Type,
};
use std::{ffi::CString, sync::LazyLock};

#[derive(serde::Deserialize)]
struct Profile {
    decoders: Vec<String>,
    demuxers: Vec<String>,
}
static PROFILE: LazyLock<Profile> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../scripts/ffmpeg-profile.json"))
        .expect("compiled FFmpeg profile")
});
pub static CODECS: LazyLock<CString> =
    LazyLock::new(|| CString::new(PROFILE.decoders.join(",")).expect("codec names"));
pub static FORMATS: LazyLock<CString> = LazyLock::new(|| {
    // libavformat's registered name differs from its configure component name.
    CString::new(
        PROFILE
            .demuxers
            .iter()
            .map(|name| match name.as_str() {
                "image_png_pipe" => "png_pipe",
                "image_jpeg_pipe" => "jpeg_pipe",
                "matroska" => "matroska,webm",
                name => name,
            })
            .collect::<Vec<_>>()
            .join(","),
    )
    .expect("format names")
});

#[must_use]
pub fn allows(id: Id) -> bool {
    let name = id.name();
    PROFILE
        .decoders
        .iter()
        .any(|decoder| decoder == name || (decoder == "libdav1d" && name == "av1"))
}

/// Refuse a source whose picture or whose sound has no supported stream.
///
/// Cameras write more than one picture and one sound. Timecode, telemetry,
/// subtitle and chapter tracks are never decoded here, and phones put spatial
/// audio beside plain AAC. None of those may refuse the file they travel in.
/// The codec whitelist still keeps their decoders shut while probing.
///
/// # Errors
/// The first unsupported codec of a medium that has no supported stream.
pub fn admit(input: &Input) -> Result<(), Id> {
    for medium in [Type::Video, Type::Audio] {
        let mut refused = Ok(());
        let mut supported = false;
        for stream in input.streams().filter(|stream| carries(stream, medium)) {
            let id = stream.parameters().id();
            if allows(id) {
                supported = true;
            } else if refused.is_ok() {
                refused = Err(id);
            }
        }
        if !supported {
            refused?;
        }
    }
    Ok(())
}

/// The stream to decode for `medium`: `FFmpeg`'s own choice when it is one this
/// build supports, else the first that is.
#[must_use]
pub fn best_stream(input: &Input, medium: Type) -> Option<Stream<'_>> {
    let usable = |stream: &Stream<'_>| carries(stream, medium) && allows(stream.parameters().id());
    input
        .streams()
        .best(medium)
        .filter(usable)
        .or_else(|| input.streams().find(usable))
}

/// Whether [`best_stream`] could ever choose `stream`. A bounded probe opens
/// decoders for these alone.
#[must_use]
pub fn selectable(stream: &Stream<'_>) -> bool {
    [Type::Video, Type::Audio]
        .into_iter()
        .any(|medium| carries(stream, medium))
        && allows(stream.parameters().id())
}

/// Cover art is a picture stream of one frame. It is not the programme, and
/// taking it for one turns a song into a one-frame video.
fn carries(stream: &Stream<'_>, medium: Type) -> bool {
    stream.parameters().medium() == medium
        && !stream.disposition().contains(Disposition::ATTACHED_PIC)
}
