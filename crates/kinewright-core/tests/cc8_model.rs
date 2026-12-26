use kinewright_core::*;

#[test]
fn hdr_profiles_accept_explicit_d65_assumption_without_changing_the_probe() {
    let mut description = ColorContext::default().delivery;
    description.primaries = ColorPrimaries::Bt2020;
    description.matrix = ColorMatrix::Bt2020Ncl;
    description.white_point = ColorWhitePoint::Unknown;
    description.bit_depth = ColorBitDepth::Ten;
    for (transfer, profile) in [
        (ColorTransfer::Smpte2084, "pq_rec2020"),
        (ColorTransfer::AribStdB67, "hlg_rec2020"),
    ] {
        description.transfer = transfer;
        assert_eq!(
            classify_source_with_assumption(&description, Some(ColorSourceProfileAssumption::D65))
                .unwrap()
                .id(),
            profile
        );
        assert_eq!(description.white_point, ColorWhitePoint::Unknown);
    }
}

#[test]
fn context_refuses_contradictory_working_description() {
    let mut doc = Document::default();
    doc.color_context.working.primaries = ColorPrimaries::Bt2020;
    assert!(doc.validate().is_err());
}

#[test]
fn hdr_input_matrix_depth_range_and_white_are_closed_sets() {
    for transfer in [ColorTransfer::Smpte2084, ColorTransfer::AribStdB67] {
        let hdr = ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer,
            matrix: ColorMatrix::Bt2020Ncl,
            bit_depth: ColorBitDepth::Ten,
            ..ColorContext::default().delivery
        };
        for matrix in [ColorMatrix::Rgb, ColorMatrix::Bt2020Ncl] {
            for range in [ColorRange::Limited, ColorRange::Full] {
                for bits in 8..=17 {
                    let description = ColorDescription {
                        matrix: matrix.clone(),
                        range: range.clone(),
                        bit_depth: ColorBitDepth::integer(bits),
                        ..hdr.clone()
                    };
                    if (10..=16).contains(&bits) {
                        assert!(classify_source(&description).is_ok());
                    } else {
                        assert_eq!(
                            classify_source(&description),
                            Err(ColorSourceError::UnsupportedBitDepth(description.bit_depth))
                        );
                    }
                }
            }
        }
        for invalid in [
            ColorDescription {
                matrix: ColorMatrix::Bt2020Cl,
                ..hdr.clone()
            },
            ColorDescription {
                matrix: ColorMatrix::Ictcp,
                ..hdr.clone()
            },
            ColorDescription {
                matrix: ColorMatrix::Identity,
                ..hdr.clone()
            },
            ColorDescription {
                matrix: ColorMatrix::Bt709,
                ..hdr.clone()
            },
            ColorDescription {
                range: ColorRange::Unknown,
                ..hdr.clone()
            },
            ColorDescription {
                white_point: ColorWhitePoint::D60,
                ..hdr.clone()
            },
            ColorDescription {
                primaries: ColorPrimaries::DisplayP3,
                ..hdr.clone()
            },
            ColorDescription {
                primaries: ColorPrimaries::Bt709,
                ..hdr.clone()
            },
            ColorDescription {
                transfer: ColorTransfer::Bt709,
                ..hdr.clone()
            },
        ] {
            let error =
                classify_source_with_assumption(&invalid, Some(ColorSourceProfileAssumption::D65))
                    .unwrap_err();
            for text in [
                error.field(),
                &error.observed(),
                error.allowed_values(),
                error.recovery_action(),
            ] {
                assert!(!text.is_empty());
            }
        }
    }
}
