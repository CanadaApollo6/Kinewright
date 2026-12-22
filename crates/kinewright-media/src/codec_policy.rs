//! The MS1 profile is shared with the source builder. Refuse before probe decoding.
use crate::ffmpeg;
use kinewright_core::MediaError;
pub(crate) use kinewright_media_input::codec_policy::{CODECS, FORMATS};

pub(crate) fn check(id: ffmpeg::codec::Id) -> Result<(), MediaError> {
    if kinewright_media_input::codec_policy::allows(id) {
        Ok(())
    } else {
        Err(MediaError::UnsupportedCodec {
            codec: id.name().into(),
        })
    }
}

/// Refuse a source whose picture or whose sound has no supported stream.
///
/// Cameras write more than one picture and one sound. Timecode, telemetry,
/// subtitle and chapter tracks are never decoded here, and phones put spatial
/// audio beside plain AAC. None of those may refuse the file they travel in.
/// The codec whitelist still keeps their decoders shut while probing.
pub(crate) fn admit(input: &ffmpeg::format::context::Input) -> Result<(), MediaError> {
    for medium in [ffmpeg::media::Type::Video, ffmpeg::media::Type::Audio] {
        let mut refused = Ok(());
        let mut supported = false;
        for stream in input.streams().filter(|stream| carries(stream, medium)) {
            match check(stream.parameters().id()) {
                Ok(()) => supported = true,
                Err(error) if refused.is_ok() => refused = Err(error),
                Err(_) => {}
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
pub(crate) fn best_stream(
    input: &ffmpeg::format::context::Input,
    medium: ffmpeg::media::Type,
) -> Option<ffmpeg::format::stream::Stream<'_>> {
    let usable = |stream: &ffmpeg::format::stream::Stream<'_>| {
        carries(stream, medium) && check(stream.parameters().id()).is_ok()
    };
    input
        .streams()
        .best(medium)
        .filter(usable)
        .or_else(|| input.streams().find(usable))
}

/// Cover art is a picture stream of one frame. It is not the programme, and
/// taking it for one turns a song into a one-frame video.
fn carries(stream: &ffmpeg::format::stream::Stream<'_>, medium: ffmpeg::media::Type) -> bool {
    stream.parameters().medium() == medium
        && !stream
            .disposition()
            .contains(ffmpeg::format::stream::Disposition::ATTACHED_PIC)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TempDirectory, run_ffmpeg};
    use kinewright_core::{AssetId, MediaKind};

    const PICTURE: [&str; 4] = ["-f", "lavfi", "-i", "color=s=64x32:r=30:d=0.5"];
    const SOUND: [&str; 4] = ["-f", "lavfi", "-i", "sine=duration=0.5"];

    fn made(directory: &TempDirectory, name: &str, arguments: &[&[&str]]) -> std::path::PathBuf {
        let path = directory.path(name);
        run_ffmpeg(&arguments.concat(), &path);
        path
    }

    #[test]
    fn a_camera_file_with_a_timecode_track_imports() {
        crate::initialize_ffmpeg().unwrap();
        let directory = TempDirectory::new("camera-timecode");
        let path = made(
            &directory,
            "camera.mov",
            &[
                &PICTURE,
                &SOUND,
                &["-c:v", "libx264", "-c:a", "aac", "-timecode", "01:00:00:00"],
            ],
        );
        let input = crate::decode::media_input(&path).unwrap();
        assert!(
            input
                .streams()
                .any(|stream| stream.parameters().medium() == ffmpeg::media::Type::Data),
            "the fixture carries a timecode track"
        );
        let asset = crate::decode::probe_path(&path, AssetId(1)).unwrap();
        assert_eq!(asset.kind, MediaKind::AudioVideo);
        assert_eq!(asset.resolution, Some((64, 32)));
    }

    #[test]
    fn a_supported_track_is_chosen_beside_an_unsupported_one() {
        crate::initialize_ffmpeg().unwrap();
        let directory = TempDirectory::new("camera-second-audio");
        let tracks = |name, codecs: [&str; 2]| {
            made(
                &directory,
                name,
                &[
                    &PICTURE,
                    &SOUND,
                    &[
                        "-map", "0:v", "-map", "1:a", "-map", "1:a", "-c:v", "libx264",
                    ],
                    &["-c:a:0", codecs[0], "-c:a:1", codecs[1], "-b:a:0", "192k"],
                ],
            )
        };
        let path = tracks("spatial.mov", ["ac3", "aac"]);
        let input = crate::decode::media_input(&path).unwrap();
        let chosen = best_stream(&input, ffmpeg::media::Type::Audio).unwrap();
        assert_eq!(chosen.parameters().id(), ffmpeg::codec::Id::AAC);
        assert_eq!(
            crate::audio::selected_audio_stream(&input, &path).unwrap(),
            chosen.index()
        );
        assert_eq!(
            crate::decode::probe_path(&path, AssetId(1)).unwrap().kind,
            MediaKind::AudioVideo
        );
        // With no supported sound at all the file is still refused by name.
        let path = tracks("dolby.mov", ["ac3", "ac3"]);
        assert!(matches!(
            crate::decode::media_input(&path),
            Err(MediaError::UnsupportedCodec { codec }) if codec == "ac3"
        ));
    }

    #[test]
    fn cover_art_does_not_turn_a_song_into_a_video() {
        crate::initialize_ffmpeg().unwrap();
        let directory = TempDirectory::new("cover-art");
        let path = made(
            &directory,
            "song.m4a",
            &[
                &PICTURE,
                &SOUND,
                &["-map", "1:a", "-map", "0:v", "-c:a", "aac", "-c:v", "mjpeg"],
                &["-frames:v", "1", "-disposition:v", "attached_pic"],
            ],
        );
        let asset = crate::decode::probe_path(&path, AssetId(1)).unwrap();
        assert_eq!(asset.kind, MediaKind::Audio);
        assert_eq!(asset.resolution, None);
    }

    #[test]
    fn ms1_fixture_video_codecs_decode() {
        crate::initialize_ffmpeg().unwrap();
        let directory = TempDirectory::new("ms1-video-codecs");
        for (encoder, container) in [
            ("libx264", "mov"),
            ("libx265", "mov"),
            ("ffv1", "mkv"),
            ("mpeg4", "avi"),
            ("mpeg2video", "mkv"),
            ("mjpeg", "mov"),
            ("png", "mov"),
            ("rawvideo", "nut"),
            ("libvpx-vp9", "mkv"),
        ] {
            let path = directory.path(&format!("{encoder}.{container}"));
            run_ffmpeg(
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "color=s=32x32:r=5:d=0.4",
                    "-c:v",
                    encoder,
                    "-threads",
                    "1",
                ],
                &path,
            );
            let mut input = crate::decode::media_input(&path).unwrap();
            let stream = input.streams().best(ffmpeg::media::Type::Video).unwrap();
            let index = stream.index();
            let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
                .unwrap()
                .decoder()
                .video()
                .unwrap();
            let mut frame = ffmpeg::frame::Video::empty();
            let mut produced_frame = false;
            for (stream, packet) in input.packets() {
                if stream.index() == index {
                    decoder.send_packet(&packet).unwrap();
                    produced_frame |= decoder.receive_frame(&mut frame).is_ok();
                }
            }
            decoder.send_eof().unwrap();
            produced_frame |= decoder.receive_frame(&mut frame).is_ok();
            assert!(produced_frame, "{encoder} must actually produce a frame");
        }
    }

    #[test]
    fn ms1_fixture_audio_codecs_decode() {
        crate::initialize_ffmpeg().unwrap();
        let directory = TempDirectory::new("ms1-audio-codecs");
        for codec in ["aac", "pcm_s16le", "pcm_f32le"] {
            let path = directory.path(&format!("{codec}.mov"));
            run_ffmpeg(
                &["-f", "lavfi", "-i", "sine=duration=0.1", "-c:a", codec],
                &path,
            );
            let mut input = crate::decode::media_input(&path).unwrap();
            let stream = input.streams().best(ffmpeg::media::Type::Audio).unwrap();
            let index = stream.index();
            let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
                .unwrap()
                .decoder()
                .audio()
                .unwrap();
            let mut frame = ffmpeg::frame::Audio::empty();
            let mut produced_frame = false;
            for (stream, packet) in input.packets() {
                if stream.index() == index {
                    decoder.send_packet(&packet).unwrap();
                    produced_frame |= decoder.receive_frame(&mut frame).is_ok();
                }
            }
            assert!(produced_frame, "{codec} must actually produce samples");
        }
    }
}
