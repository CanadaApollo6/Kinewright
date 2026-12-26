#[cfg(test)]
mod tests {
    use crate::{
        cc1_fixtures::simple_document,
        decode::probe_path,
        export::{ExportChecks, Output},
        test_support::GeneratedMedia,
    };
    use kinewright_core::{
        AssetId, ColorContext, ColorDescription, DeliveryEncodeDepth, DeliveryProfile,
        ExportCancellation, TimeCode,
    };

    #[test]
    fn stored_fingerprints_cannot_vouch_for_the_current_recording() {
        crate::initialize_ffmpeg().unwrap();
        let file = GeneratedMedia::ffmpeg(
            "cc8-light-binding",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=black:s=64x64:r=24",
                "-frames:v",
                "2",
                "-c:v",
                "libx264",
                "-x264-params",
                "colorprim=bt709:transfer=bt709:colormatrix=bt709",
                "-pix_fmt",
                "yuv420p",
                "-color_primaries",
                "bt709",
                "-colorspace",
                "bt709",
                "-color_trc",
                "bt709",
                "-color_range",
                "tv",
            ],
            "mp4",
        );
        let asset = probe_path(file.path(), AssetId(1)).unwrap();
        assert!(asset.source_fingerprint.is_verified());
        let mut doc = simple_document(asset, (64, 64));
        doc.color_context = ColorContext::hdr_rec2020();
        let mut job = DeliveryProfile::SourceMaster.export_settings(
            &doc,
            DeliveryEncodeDepth::Ten,
            ExportCancellation::default(),
        );
        job.delivery_color = ColorDescription::youtube_hlg();
        let mut light = Output::preflight(
            &doc,
            &ExportChecks::legacy(&job),
            TimeCode::ZERO..doc.duration,
        )
        .unwrap()
        .light
        .unwrap();
        assert_eq!(doc.duration, TimeCode(2));
        for _ in 0..2 {
            light.record_frame(4096, 0.0, 0.0, 0.0).unwrap();
        }
        assert!(light.complete);
        let mut bytes = std::fs::read(file.path()).unwrap();
        bytes[0] ^= 1;
        std::fs::write(file.path(), bytes).unwrap();
        assert!(!light.is_complete_for(&doc, &job, None));
    }
}
