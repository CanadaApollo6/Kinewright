use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{AutomationCurve, Keyframe, TimeCode};

pub const MOTION_EFFECT_NAMES: [&str; 10] = [
    "transform",
    "opacity",
    "crop",
    "reframe",
    "mask",
    "chroma_key",
    "gaussian_blur",
    "glow",
    "drop_shadow",
    crate::MODEL_EFFECT,
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProtectedFrames {
    pub intro: i64,
    pub outro: i64,
}

/// Original clip length and key positions in project frames. Trims reuse this
/// reference. Moving, adding or removing a key resets it to the current clip.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MotionTiming {
    pub(crate) protected: ProtectedFrames,
    #[serde(rename = "frames")]
    pub(crate) reference_frames: i64,
    #[serde(rename = "positions")]
    pub(crate) reference_positions: Vec<TimeCode>,
}

impl MotionTiming {
    #[must_use]
    pub fn protected(&self) -> ProtectedFrames {
        self.protected
    }

    fn project(&self, keys: &[Keyframe], duration: TimeCode) -> Result<Vec<Keyframe>, String> {
        if self.reference_positions.len() != keys.len() {
            return Err("Motion timing must reference every key exactly once.".into());
        }
        let ProtectedFrames { intro, outro } = self.protected;
        let protected = intro
            .checked_add(outro)
            .ok_or("Invalid protected frames.")?;
        if intro < 0 || outro < 0 || self.reference_frames <= protected || duration.0 <= protected {
            return Err("The clip is too short for the protected entrance and exit.".into());
        }

        let mut fitted_curve = AutomationCurve {
            keyframes: keys
                .iter()
                .zip(&self.reference_positions)
                .map(|(key, &at)| Keyframe { at, ..*key })
                .collect(),
            motion: None,
        };
        fitted_curve
            .validate_ordered()
            .map_err(|error| format!("Invalid motion timing reference: {error}"))?;

        let span = self.reference_frames - 1 - protected;
        let fit = duration.0 - 1 - protected;
        if self.reference_frames != duration.0 && (span == 0 || fit == 0) {
            let still = protected == 0 && self.reference_positions == [TimeCode::ZERO];
            if !still {
                return Err("The protected entrance and exit must not overlap.".into());
            }
        }
        for key in &mut fitted_curve.keyframes {
            let at = key.at.0;
            let mapped = if at <= intro {
                i128::from(at)
            } else if at >= self.reference_frames - 1 - outro {
                i128::from(at) + i128::from(duration.0) - i128::from(self.reference_frames)
            } else {
                let offset = i128::from(at) - i128::from(intro);
                let position = (offset * i128::from(fit) + i128::from(span) / 2) / i128::from(span);
                i128::from(intro) + position
            };
            key.at =
                TimeCode(i64::try_from(mapped).map_err(|_| "A key is too far outside the clip.")?);
        }
        fitted_curve.validate_ordered().map_err(|error| {
            format!("Motion timing cannot keep every key separate and in bounds: {error}")
        })?;
        Ok(fitted_curve.keyframes)
    }
}

impl AutomationCurve {
    /// Fit a motion preset and retain its current positions as a new reference.
    ///
    /// Entrance keys stay fixed. Exit keys keep their distance from the last
    /// frame. Interior positions round to the nearest frame, with ties upward.
    /// Values, interpolation, and tangents remain unchanged.
    ///
    /// # Errors
    ///
    /// Rejects invalid curves, durations, protected ranges, overlapping timing
    /// zones, and mappings that merge keys or exceed the key position bounds.
    /// An error leaves both the curve and its previous reference unchanged.
    pub fn fit_motion(
        &mut self,
        protected: ProtectedFrames,
        source: TimeCode,
        target: TimeCode,
    ) -> Result<(), String> {
        self.validate_ordered().map_err(|error| error.to_string())?;
        let motion = MotionTiming {
            protected,
            reference_frames: source.0,
            reference_positions: self.keyframes.iter().map(|key| key.at).collect(),
        };
        let keys = motion.project(&self.keyframes, target)?;
        self.keyframes = keys;
        self.motion = Some(Box::new(motion));
        Ok(())
    }

    pub(crate) fn refit_motion(&mut self, duration: TimeCode) -> Result<(), String> {
        let Some(motion) = &self.motion else {
            return Ok(());
        };
        self.validate_ordered().map_err(|error| error.to_string())?;
        let keys = motion.project(&self.keyframes, duration)?;
        self.keyframes = keys;
        Ok(())
    }

    pub(crate) fn validate_motion(&self, duration: TimeCode) -> Result<(), String> {
        let Some(motion) = &self.motion else {
            return Ok(());
        };
        self.validate_ordered().map_err(|error| error.to_string())?;
        let keys = motion.project(&self.keyframes, duration)?;
        if keys
            .iter()
            .zip(&self.keyframes)
            .any(|(expected, actual)| expected.at != actual.at)
        {
            return Err("Motion timing does not match the curve's key positions.".into());
        }
        Ok(())
    }

    /// Anchor a time edit to the displayed clip before submitting it. Value
    /// edits and replacements with their own reference keep their timing.
    pub fn reanchor_moved_keys(&mut self, displayed: &Self, duration: TimeCode) {
        if self.motion.is_some()
            && self.motion == displayed.motion
            && !self
                .keyframes
                .iter()
                .map(|key| key.at)
                .eq(displayed.keyframes.iter().map(|key| key.at))
        {
            self.reanchor_motion(duration);
        }
    }

    pub(crate) fn reanchor_motion(&mut self, duration: TimeCode) {
        if let Some(motion) = &mut self.motion {
            motion.reference_frames = duration.0;
            motion.reference_positions = self.keyframes.iter().map(|key| key.at).collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{KeyframeInterpolation, MAX_KEY_FRAME_OFFSET};

    const PROTECTED: ProtectedFrames = ProtectedFrames {
        intro: 10,
        outro: 10,
    };

    fn with_positions(positions: &[i64]) -> AutomationCurve {
        AutomationCurve {
            keyframes: positions
                .iter()
                .map(|&at| Keyframe {
                    at: TimeCode(at),
                    value: at,
                    interpolation: KeyframeInterpolation::Bezier {
                        x1: 25,
                        y1: 30,
                        x2: 90,
                        y2: 255,
                    },
                    tangent_in: i64::MIN,
                    tangent_out: i64::MAX,
                })
                .collect(),
            motion: None,
        }
    }

    fn positions(curve: &AutomationCurve) -> Vec<i64> {
        curve.keyframes.iter().map(|key| key.at.0).collect()
    }

    fn fitted() -> AutomationCurve {
        let mut curve = with_positions(&[-1, 0, 8, 30, 50, 60, 65]);
        curve
            .fit_motion(PROTECTED, TimeCode(61), TimeCode(121))
            .unwrap();
        curve
    }

    #[test]
    fn fit_protects_both_ends_outside_keys_and_key_payloads() {
        let mut curve = with_positions(&[-1, 0, 8, 10, 11, 30, 49, 50, 60, 65]);
        let original = curve.clone();
        let expected = [-1, 0, 8, 10, 13, 60, 108, 110, 120, 125];
        curve
            .fit_motion(PROTECTED, TimeCode(61), TimeCode(121))
            .unwrap();
        assert_eq!(positions(&curve), expected);
        for ((actual, old), at) in curve
            .keyframes
            .iter()
            .zip(&original.keyframes)
            .zip(expected)
        {
            assert_eq!(
                *actual,
                Keyframe {
                    at: TimeCode(at),
                    ..*old
                }
            );
        }
        assert_eq!(
            curve.motion.as_ref().unwrap().reference_positions,
            original
                .keyframes
                .iter()
                .map(|key| key.at)
                .collect::<Vec<_>>()
        );
        curve.validate_motion(TimeCode(121)).unwrap();
        assert!(curve.validate_motion(TimeCode(120)).is_err());
    }

    #[test]
    fn repeated_short_and_long_fits_always_use_the_original_reference() {
        let original = with_positions(&[-1, 0, 8, 11, 29, 50, 60, 65]);
        let mut curve = original.clone();
        curve
            .fit_motion(PROTECTED, TimeCode(61), TimeCode(121))
            .unwrap();
        let reference = curve.motion.clone();
        for duration in [31, 121, 83, 31, 121, 61, 31, 61] {
            let mut direct = original.clone();
            direct
                .fit_motion(PROTECTED, TimeCode(61), TimeCode(duration))
                .unwrap();
            curve.refit_motion(TimeCode(duration)).unwrap();
            assert_eq!(curve, direct);
            assert_eq!(curve.motion, reference);
            curve.validate_motion(TimeCode(duration)).unwrap();
        }
        assert_eq!(curve.keyframes, original.keyframes);
    }

    #[test]
    fn reanchor_after_move_add_and_remove_preserves_the_edited_round_trip() {
        let mut curve = fitted();
        curve.keyframes[3].at = TimeCode(59);
        let mut added = curve.keyframes[3];
        added.at = TimeCode(80);
        curve.keyframes.insert(4, added);
        curve.keyframes.remove(1);
        assert!(curve.validate_motion(TimeCode(121)).is_err());
        curve.reanchor_motion(TimeCode(121));
        curve.validate_motion(TimeCode(121)).unwrap();
        let edited = curve.clone();
        let mut direct = edited.clone();
        direct
            .fit_motion(PROTECTED, TimeCode(121), TimeCode(61))
            .unwrap();
        curve.refit_motion(TimeCode(61)).unwrap();
        assert_eq!(curve, direct);
        curve.refit_motion(TimeCode(121)).unwrap();
        assert_eq!(curve, edited);
    }

    #[test]
    fn fitting_again_discards_the_previous_reference() {
        let mut curve = fitted();
        let current = curve.keyframes.clone();
        let protected = ProtectedFrames { intro: 3, outro: 7 };
        curve
            .fit_motion(protected, TimeCode(121), TimeCode(91))
            .unwrap();
        let motion = curve.motion.as_ref().unwrap();
        assert_eq!(motion.protected, protected);
        assert_eq!(motion.reference_frames, 121);
        assert_eq!(
            motion.reference_positions,
            current.iter().map(|key| key.at).collect::<Vec<_>>()
        );
        curve.refit_motion(TimeCode(121)).unwrap();
        assert_eq!(curve.keyframes, current);
    }

    #[test]
    fn ordinary_curves_are_untouched_by_timing_methods() {
        let mut curve = with_positions(&[-3, 0, 20]);
        let original = curve.clone();
        curve.refit_motion(TimeCode::ZERO).unwrap();
        curve.reanchor_motion(TimeCode(-1));
        curve.validate_motion(TimeCode::ZERO).unwrap();
        assert_eq!(curve, original);
    }

    #[test]
    fn same_duration_is_identity_including_a_shared_protected_boundary() {
        for (frames, protected, offsets) in [
            (61, PROTECTED, vec![-1, 0, 8, 30, 50, 60, 65]),
            (21, PROTECTED, vec![-1, 0, 10, 20, 25]),
            (1, ProtectedFrames::default(), vec![-1, 0, 1]),
        ] {
            let mut curve = with_positions(&offsets);
            let original = curve.keyframes.clone();
            curve
                .fit_motion(protected, TimeCode(frames), TimeCode(frames))
                .unwrap();
            assert_eq!(curve.keyframes, original);
            curve.validate_motion(TimeCode(frames)).unwrap();
        }
    }

    #[test]
    fn a_constant_at_zero_can_fit_and_reanchor_a_one_frame_still() {
        let mut curve = with_positions(&[0]);
        curve
            .fit_motion(ProtectedFrames::default(), TimeCode(1), TimeCode(61))
            .unwrap();
        for duration in [1, 121, 1] {
            curve.refit_motion(TimeCode(duration)).unwrap();
            curve.validate_motion(TimeCode(duration)).unwrap();
            assert_eq!(positions(&curve), [0]);
        }
        curve.reanchor_motion(TimeCode(1));
        curve.validate_motion(TimeCode(1)).unwrap();
        curve.refit_motion(TimeCode(61)).unwrap();
        curve.reanchor_motion(TimeCode(61));
        curve.refit_motion(TimeCode(1)).unwrap();
        curve.validate_motion(TimeCode(1)).unwrap();
    }

    #[test]
    fn invalid_ranges_and_ambiguous_zones_fail_without_mutating() {
        let invalid = [
            (PROTECTED, 0, 121),
            (PROTECTED, -1, 121),
            (PROTECTED, 61, 0),
            (PROTECTED, 61, i64::MIN),
            (PROTECTED, 20, 121),
            (PROTECTED, 61, 20),
            (PROTECTED, 21, 121),
            (PROTECTED, 61, 21),
            (
                ProtectedFrames {
                    intro: -1,
                    outro: 0,
                },
                61,
                121,
            ),
            (
                ProtectedFrames {
                    intro: 0,
                    outro: i64::MIN,
                },
                61,
                121,
            ),
            (
                ProtectedFrames {
                    intro: i64::MAX,
                    outro: 1,
                },
                61,
                121,
            ),
            (
                ProtectedFrames {
                    intro: 0,
                    outro: i64::MAX,
                },
                61,
                121,
            ),
        ];
        for (protected, source, target) in invalid {
            let mut curve = fitted();
            let original = curve.clone();
            assert!(
                curve
                    .fit_motion(protected, TimeCode(source), TimeCode(target))
                    .is_err()
            );
            assert_eq!(curve, original);
        }
        for (source, target) in [(1, 61), (61, 1)] {
            let mut curve = with_positions(&[0, 1]);
            let original = curve.clone();
            assert!(
                curve
                    .fit_motion(
                        ProtectedFrames::default(),
                        TimeCode(source),
                        TimeCode(target)
                    )
                    .is_err()
            );
            assert_eq!(curve, original);
        }
    }

    #[test]
    fn collisions_and_out_of_bounds_projections_are_atomic() {
        let mut curve = fitted();
        let original = curve.clone();
        assert!(curve.refit_motion(TimeCode(22)).is_err());
        assert_eq!(curve, original);
        assert!(curve.refit_motion(TimeCode(i64::MAX)).is_err());
        assert_eq!(curve, original);

        let mut outside = with_positions(&[MAX_KEY_FRAME_OFFSET]);
        let original = outside.clone();
        assert!(
            outside
                .fit_motion(PROTECTED, TimeCode(61), TimeCode(121))
                .is_err()
        );
        assert_eq!(outside, original);

        let mut constant = with_positions(&[0]);
        constant
            .fit_motion(ProtectedFrames::default(), TimeCode(i64::MAX), TimeCode(2))
            .unwrap();
        constant.refit_motion(TimeCode(i64::MAX)).unwrap();
        assert_eq!(positions(&constant), [0]);
    }

    #[test]
    fn serialized_timing_round_trips_and_preserves_protected_frames_json() {
        assert_eq!(
            serde_json::to_value(PROTECTED).unwrap(),
            json!({"intro": 10, "outro": 10})
        );
        let curve = fitted();
        let encoded = serde_json::to_vec(&curve).unwrap();
        let mut decoded: AutomationCurve = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, curve);
        decoded.validate_motion(TimeCode(121)).unwrap();
        decoded.refit_motion(TimeCode(61)).unwrap();
        assert_eq!(positions(&decoded), [-1, 0, 8, 30, 50, 60, 65]);
    }

    #[test]
    fn serialized_bad_references_fail_validation_and_refitting_atomically() {
        let original = serde_json::to_value(fitted()).unwrap();
        let invalid: [(&str, Value); 10] = [
            ("frames", json!(0)),
            ("frames", json!(i64::MIN)),
            ("frames", json!(21)),
            ("positions", json!([])),
            ("positions", json!([-1, 0, 8, 30, 50, 60])),
            ("positions", json!([-1, 0, 8, 30, 50, 50, 65])),
            ("positions", json!([-1, 0, 8, 50, 30, 60, 65])),
            ("positions", json!([i64::MIN, 0, 8, 30, 50, 60, 65])),
            ("positions", json!([-1, 0, 8, 30, 50, 60, i64::MAX])),
            ("protected", json!({"intro": i64::MAX, "outro": 1})),
        ];
        for (field, bad) in invalid {
            let mut encoded = original.clone();
            encoded["motion"][field] = bad;
            let mut curve: AutomationCurve = serde_json::from_value(encoded).unwrap();
            let unchanged = curve.clone();
            assert!(curve.validate_motion(TimeCode(121)).is_err());
            assert!(curve.refit_motion(TimeCode(121)).is_err());
            assert_eq!(curve, unchanged);
        }
    }

    #[test]
    fn serialized_stale_positions_and_unknown_timing_fields_are_rejected() {
        let original = serde_json::to_value(fitted()).unwrap();
        let mut stale = original.clone();
        stale["keyframes"][3]["at"] = json!(61);
        let curve: AutomationCurve = serde_json::from_value(stale).unwrap();
        curve.validate_ordered().unwrap();
        assert!(curve.validate_motion(TimeCode(121)).is_err());

        for field in ["motion", "protected"] {
            let mut unknown = original.clone();
            if field == "motion" {
                unknown["motion"]["extra"] = json!(true);
            } else {
                unknown["motion"]["protected"]["extra"] = json!(true);
            }
            assert!(serde_json::from_value::<AutomationCurve>(unknown).is_err());
        }
    }
}
