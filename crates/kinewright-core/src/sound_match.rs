//! Where recordings of one event fall against each other, measured from sound.

use serde::Serialize;

use crate::{AssetId, MediaAsset, Rational, TimeCode, TrackKind};

/// The longest recording that is matched. It bounds the time and memory a match
/// can take.
pub const LONGEST_SOUND_MATCH_HOURS: i64 = 5;

/// A measured place on the reference recording's clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SoundOffset {
    /// When this recording began, on the reference's clock. Negative when it
    /// began first. Taken at the middle of the shared sound.
    pub offset_microseconds: i64,
    /// How far the best match stands above the next best one: 0 when they are
    /// as good as each other, 10000 when nothing else matches at all.
    pub confidence_basis_points: u16,
    /// How much sound the two recordings share.
    pub overlap_milliseconds: i64,
    /// How far the offset moves from the start of the shared sound to its end.
    pub drift_microseconds: i64,
}

impl SoundOffset {
    /// The offset in whole frames at `fps`, to the nearest one.
    #[must_use]
    pub fn frames(self, fps: Rational) -> TimeCode {
        let scaled = i128::from(self.offset_microseconds) * i128::from(fps.numerator());
        let unit = 1_000_000 * i128::from(fps.denominator());
        let nearest = (2 * scaled + unit).div_euclid(2 * unit);
        TimeCode(i64::try_from(nearest).unwrap_or(0))
    }
}

/// What listening to one recording against the reference found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundMatch {
    Matched(SoundOffset),
    /// The sound matches, but one clock runs faster, so no single offset holds
    /// from start to end.
    Drifts(SoundOffset),
    /// Nothing stood out, or several places matched as well as each other.
    Unclear,
    NoSound,
    /// Too little sound to tell a match from chance.
    TooShort,
    /// Past [`LONGEST_SOUND_MATCH_HOURS`].
    TooLong,
}

impl SoundMatch {
    /// Why no offset can be offered, in plain words, or `None` for a match.
    #[must_use]
    pub const fn refusal(self) -> Option<&'static str> {
        match self {
            Self::Matched(_) => None,
            Self::Drifts(_) => Some("The clocks run apart."),
            Self::Unclear => Some("No clear match in the sound."),
            Self::NoSound => Some("This recording has no sound."),
            Self::TooShort => Some("There is too little sound to match."),
            Self::TooLong => Some("Longer than 5 hours."),
        }
    }

    /// The measured offset, also when the clocks drift.
    #[must_use]
    pub const fn offset(self) -> Option<SoundOffset> {
        match self {
            Self::Matched(offset) | Self::Drifts(offset) => Some(offset),
            Self::Unclear | Self::NoSound | Self::TooShort | Self::TooLong => None,
        }
    }
}

fn microseconds(asset: &MediaAsset) -> i128 {
    i128::from(asset.duration.0) * i128::from(asset.fps.denominator()) * 1_000_000
        / i128::from(asset.fps.numerator().max(1))
}

#[must_use]
pub fn sound_match_too_long(asset: &MediaAsset) -> bool {
    microseconds(asset) > i128::from(LONGEST_SOUND_MATCH_HOURS) * 3_600 * 1_000_000
}

/// The recording to measure the others against: the longest one with sound,
/// which has the best chance of overlapping them all. One past the limit is
/// only the reference when there is no other.
#[must_use]
pub fn sound_match_reference<'a>(
    assets: impl IntoIterator<Item = &'a MediaAsset>,
) -> Option<AssetId> {
    let rank = |asset: &MediaAsset| (!sound_match_too_long(asset), microseconds(asset));
    let mut best: Option<&MediaAsset> = None;
    for asset in assets {
        if asset.kind.supports(TrackKind::Audio) && best.is_none_or(|best| rank(asset) > rank(best))
        {
            best = Some(asset);
        }
    }
    best.map(|asset| asset.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offset_rounds_to_the_nearest_frame_on_both_sides_of_zero() {
        let frames = |offset_microseconds, numerator, denominator| {
            SoundOffset {
                offset_microseconds,
                confidence_basis_points: 0,
                overlap_milliseconds: 0,
                drift_microseconds: 0,
            }
            .frames(Rational::new(numerator, denominator).unwrap())
            .0
        };
        assert_eq!(frames(1_000_000, 30, 1), 30);
        assert_eq!(frames(-1_000_000, 30, 1), -30);
        assert_eq!(frames(-49_000, 30, 1), -1);
        assert_eq!(frames(-51_000, 30, 1), -2);
        assert_eq!(frames(1_001_000, 30_000, 1_001), 30);
    }

    #[test]
    fn a_recording_past_the_limit_is_not_the_reference() {
        let asset = |id, hours: i64| MediaAsset {
            remote_locator: None,
            id: AssetId(id),
            path: format!("{id}.wav").into(),
            name: format!("{id}"),
            duration: TimeCode(hours * 3_600 * 25),
            fps: Rational::new(25, 1).unwrap(),
            kind: crate::MediaKind::Audio,
            resolution: None,
            source_fingerprint: crate::MediaSourceFingerprint::unknown(),
            color_description: crate::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let limit = LONGEST_SOUND_MATCH_HOURS;
        assert!(!sound_match_too_long(&asset(1, limit)));
        assert!(sound_match_too_long(&asset(1, limit + 1)));
        let reference = |assets: &[MediaAsset]| sound_match_reference(assets);
        assert_eq!(
            reference(&[asset(1, 1), asset(2, limit + 1), asset(3, 2)]),
            Some(AssetId(3))
        );
        assert_eq!(reference(&[asset(2, limit + 1)]), Some(AssetId(2)));
    }
}
