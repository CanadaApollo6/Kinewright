//! What a check looked at travels from its row to the finding and the receipt.
use kinewright_core::ClipId;
use kinewright_media::test_support::{TempDirectory, workspace_target_dir};

use super::*;

const ROW: RequiredReviewRow = RequiredReviewRow::OverlayVerification;

fn range(result: ReviewRowResult, start: u64, reason: &str) -> ReviewedRange {
    ReviewedRange {
        start_micros: start,
        end_micros: start + 1_000_000,
        result,
        what: "Title “Jane Doe” in “Lower third”".into(),
        clips: vec![ClipId(7), ClipId(3)],
        reason: reason.into(),
    }
}

fn record(
    bundle: &mut ProjectBundle,
    ready: &C7Ready,
    result: ReviewRowResult,
    ranges: &[ReviewedRange],
) -> Result<ReviewStatus, BundleError> {
    bundle.update_review_job(
        &ready.token,
        UpdateReviewJob::RecordCheck {
            binding: ready.binding.clone(),
            row: ROW,
            result,
            ranges: ranges.to_vec(),
        },
    )
}

#[test]
fn a_seal_refusal_says_when_and_in_which_layer() {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "review-ranges");
    let (_core, mut bundle, _) = saved_bundle(&temp);
    let ready = c7_checked(&mut bundle, &temp, false, Some(ROW));
    let ranges = [
        range(ReviewRowResult::Pass, 0, ""),
        range(
            ReviewRowResult::Failed,
            4_000_000,
            "it is missing from the export",
        ),
        range(
            ReviewRowResult::Unknown,
            8_000_000,
            "it is under a blend mode",
        ),
    ];
    // A row that passed can hold nothing that was wrong or not checked.
    assert!(record(&mut bundle, &ready, ReviewRowResult::Pass, &ranges).is_err());
    record(&mut bundle, &ready, ReviewRowResult::Failed, &ranges).unwrap();

    let result = c7_seal(&mut bundle, &ready).unwrap();
    let findings: Vec<_> = c7_refused(&mut bundle, result)
        .into_iter()
        .filter(|finding| finding.row == Some(ROW))
        .collect();
    assert_eq!(findings.len(), 2, "{findings:?}");
    for (finding, range) in findings.iter().zip(&ranges[1..]) {
        assert_eq!(finding.clips, range.clips);
        let output = finding.output.as_ref().unwrap();
        assert_eq!(
            (output.start_micros, output.end_micros),
            (range.start_micros, range.end_micros)
        );
        assert_eq!(finding.note, format!("{}: {}.", range.what, range.reason));
    }
}

#[test]
fn a_sealed_version_keeps_what_was_checked() {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "review-ranges-sealed");
    let (_core, mut bundle, _) = saved_bundle(&temp);
    let ready = c7_checked(&mut bundle, &temp, false, Some(ROW));
    let ranges = vec![
        range(ReviewRowResult::Pass, 0, ""),
        range(ReviewRowResult::Unrun, 4_000_000, "a title is on screen"),
    ];
    record(&mut bundle, &ready, ReviewRowResult::Pass, &ranges).unwrap();
    let result = c7_seal(&mut bundle, &ready).unwrap();
    assert!(matches!(result, SealResult::Sealed(_)), "{result:?}");
    let receipts = c7_receipts(&bundle, &ready.token.snapshot);
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].ranges, BTreeMap::from([(ROW, ranges)]));
}

/// A record from before ranges has none, reads the same and is written back
/// byte for byte.
#[test]
fn a_record_sealed_before_ranges_reads_and_writes_the_same() {
    let temp = TempDirectory::new_in(&workspace_target_dir(), "review-ranges-old");
    let (_core, mut bundle, _) = saved_bundle(&temp);
    let ready = c7_checked(&mut bundle, &temp, false, None);
    assert!(matches!(
        c7_seal(&mut bundle, &ready).unwrap(),
        SealResult::Sealed(_)
    ));
    let receipt = &c7_receipts(&bundle, &ready.token.snapshot)[0];
    let old = serde_json::to_string(receipt).unwrap();
    assert!(!old.contains("ranges"), "{old}");
    let read: ReviewReceipt = serde_json::from_str(&old).unwrap();
    assert!(read.ranges.is_empty());
    assert_eq!(serde_json::to_string(&read).unwrap(), old);

    let check = r#"{"attempt":"ATTEMPT","result":"Pass"}"#
        .replace("ATTEMPT", ready.binding.reviewer_attempt.as_str());
    let read: ReportedReviewCheck = serde_json::from_str(&check).unwrap();
    assert!(read.ranges.is_empty());
    assert_eq!(serde_json::to_string(&read).unwrap(), check);
}
