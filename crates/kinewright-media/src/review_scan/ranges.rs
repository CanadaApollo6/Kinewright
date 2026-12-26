//! Which stretches of the picture the scan compared, for a person to read.
use kinewright_core::{
    ExactMicros,
    output_review::{ReviewExpectations, ReviewRowResult, ReviewedRange},
};

use super::{ExcludedSpan, ExclusionReason, ReviewCheckReport};

impl ExclusionReason {
    /// Why the picture was not compared with its source.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Composited => "more than one picture is on screen",
            Self::Effect => "the clip has effects",
            Self::Transition => "a transition is playing",
            Self::OverlayUnresolved => "a graphic covers it whose place is not known",
            Self::OverlayCovered => "graphics cover all of it",
            Self::Generated => "it is not a recording",
            Self::CompositeShot => "a composite shot is on screen",
            Self::SpeedCurve => "the clip changes speed",
        }
    }
}

impl ReviewCheckReport {
    /// The picture from the start of the export to its end: what was compared
    /// with its source, and what was left to the visual review. When the row
    /// did not pass, its reason speaks for the rest.
    #[must_use]
    pub fn picture_ranges(&self, expectations: &ReviewExpectations) -> Vec<ReviewedRange> {
        let end = ExactMicros::frames(expectations.output_frames, expectations.output_fps)
            .map_or(0, ExactMicros::ceil);
        let compared = self.defects.result == ReviewRowResult::Pass && self.excluded_omitted == 0;
        ReviewedRange::listed(picture(&self.excluded, compared.then_some(end)))
    }
}

/// The excluded spans and, up to `end`, the compared stretches between them.
fn picture(excluded: &[ExcludedSpan], end: Option<u64>) -> Vec<ReviewedRange> {
    let range = |[start_micros, end_micros]: [u64; 2], reason: Option<ExclusionReason>| {
        (start_micros < end_micros).then(|| ReviewedRange {
            start_micros,
            end_micros,
            result: reason.map_or(ReviewRowResult::Pass, |_| ReviewRowResult::Unrun),
            what: "Picture".into(),
            clips: Vec::new(),
            reason: reason.map_or_else(String::new, |reason| reason.words().into()),
        })
    };
    let mut spans: Vec<_> = excluded.iter().collect();
    spans.sort_by_key(|span| span.output_us);
    let mut ranges = Vec::new();
    let mut reached = 0;
    for span in spans {
        if end.is_some() {
            ranges.extend(range([reached, span.output_us[0]], None));
        }
        ranges.extend(range(span.output_us, Some(span.reason)));
        reached = reached.max(span.output_us[1]);
    }
    ranges.extend(end.and_then(|end| range([reached, end], None)));
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compared_picture_fills_what_was_not_skipped() {
        let span = |reason, output_us| ExcludedSpan { reason, output_us };
        // Spans come grouped by reason, not in time order.
        let excluded = [
            span(ExclusionReason::Composited, [70, 80]),
            span(ExclusionReason::CompositeShot, [20, 40]),
            span(ExclusionReason::CompositeShot, [80, 90]),
        ];
        let seen = |end| -> Vec<_> {
            (picture(&excluded, end).iter())
                .inspect(|range| assert!(range.is_valid(), "{range:?}"))
                .map(|range| (range.start_micros, range.end_micros, range.result))
                .collect()
        };
        let (checked, left) = (ReviewRowResult::Pass, ReviewRowResult::Unrun);
        assert_eq!(
            seen(Some(100)),
            [
                (0, 20, checked),
                (20, 40, left),
                (40, 70, checked),
                (70, 80, left),
                (80, 90, left),
                (90, 100, checked),
            ]
        );
        // Nothing is called checked when the row did not pass.
        assert_eq!(seen(None), [(20, 40, left), (70, 80, left), (80, 90, left)]);
        assert_eq!(picture(&[], Some(50)).len(), 1);
    }
}
