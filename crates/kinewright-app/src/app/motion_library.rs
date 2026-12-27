use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use kinewright_core::{
    Clip, ClipId, Document, Effect, EffectId, MASK_WINDOW_COUNT_PARAMETER, MODEL_EFFECT, Operation,
    TimeCode, TrackKind, apply_batch, drop_unused_mask_windows,
};
use serde::{Deserialize, Serialize};

use crate::inspector_ui::is_motion_effect;

const MAX_BYTES: usize = 1024 * 1024;

pub(super) use kinewright_core::ProtectedFrames as Timing;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SavedMove {
    pub frames: i64,
    pub timing: Timing,
    pub effects: Vec<Effect>,
    pub curves_only: bool,
}

pub(super) fn has_animation(effect: &Effect) -> bool {
    !effect.keyframes.is_empty() || effect.enabled_curve.is_some()
}

impl SavedMove {
    pub fn capture(
        clip: &Clip,
        frames: i64,
        card: Option<EffectId>,
        timing: Timing,
    ) -> Result<Self, String> {
        let mut effects = Vec::new();
        for effect in clip.effects.iter().filter(|e| is_motion_effect(&e.name)) {
            if card.map_or(!has_animation(effect), |id| id != effect.id) {
                continue;
            }
            let mut saved = effect.clone();
            saved.id = EffectId(0);
            for curve in saved.keyframes.values_mut().chain(&mut saved.enabled_curve) {
                curve.motion = None;
            }
            if card.is_none() {
                saved.parameters.clear();
                saved.enabled = true;
            }
            effects.push(saved);
        }
        let result = Self {
            frames,
            timing,
            effects,
            curves_only: card.is_none(),
        };
        result.validate()?;
        Ok(result)
    }

    fn validate(&self) -> Result<(), String> {
        if self.timing.intro < 0
            || self.timing.outro < 0
            || self
                .timing
                .intro
                .checked_add(self.timing.outro)
                .is_none_or(|total| total >= self.frames)
        {
            return Err("The protected entrance and exit need more frames.".into());
        }
        if self.effects.is_empty() {
            return Err("Add keyframes first, or choose a whole motion effect.".into());
        }
        if !self.curves_only && self.effects.len() != 1 {
            return Err("Choose a single complete motion effect.".into());
        }
        if self.curves_only
            && self.effects.iter().any(|effect| {
                !effect.enabled || !effect.parameters.is_empty() || !has_animation(effect)
            })
        {
            return Err("An animation preset must contain only animated channels.".into());
        }
        let mut names = BTreeSet::new();
        for effect in &self.effects {
            if !is_motion_effect(&effect.name) || !names.insert(&effect.name) {
                return Err("Choose one motion effect of each kind.".into());
            }
        }
        Ok(())
    }

    pub fn plan(
        &self,
        doc: &Document,
        clip_id: ClipId,
        replace: bool,
    ) -> Result<Vec<Operation>, String> {
        self.validate()?;
        let clip = doc
            .tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == clip_id)
            .ok_or("Select a video clip for this preset.")?;
        let target = doc.clip_duration(clip).map_err(|e| e.to_string())?;
        let mut last_id = doc
            .every_clip()
            .flat_map(|c| &c.effects)
            .map(|e| e.id.0)
            .max()
            .unwrap_or(0);
        let mut ops = Vec::new();
        for mut saved in self.effects.iter().cloned() {
            for curve in saved.keyframes.values_mut().chain(&mut saved.enabled_curve) {
                curve.fit_motion(self.timing, TimeCode(self.frames), target)?;
            }
            let mut matches = clip
                .effects
                .iter()
                .enumerate()
                .filter(|(_, e)| e.name == saved.name);
            if let Some((index, current)) = matches.next() {
                if matches.next().is_some() {
                    return Err(format!("More than one {} effect on this clip.", saved.name));
                }
                if !self.curves_only && saved.name == MODEL_EFFECT {
                    if !replace {
                        return Err("Choose Replace to overwrite the model controls.".into());
                    }
                    replace_model(clip_id, current, saved, &mut ops)?;
                } else if self.curves_only {
                    if !current.enabled {
                        return Err(format!(
                            "Enable {} before applying animation.",
                            current.name
                        ));
                    }
                    if let Some(curve) = saved.enabled_curve {
                        saved.keyframes.insert("enabled".into(), curve);
                    }
                    // A window takes keys only once the mask shows it.
                    let mut curves: Vec<_> = saved.keyframes.into_iter().collect();
                    curves.sort_by_key(|(name, _)| name != MASK_WINDOW_COUNT_PARAMETER);
                    for (name, curve) in curves {
                        if !replace
                            && (current.keyframes.contains_key(&name)
                                || (name == "enabled" && current.enabled_curve.is_some()))
                        {
                            return Err(format!("Choose Replace to overwrite the {name} keys."));
                        }
                        ops.push(Operation::SetEffectKeyframes {
                            clip: clip_id,
                            effect: current.id,
                            name,
                            curve,
                        });
                    }
                } else {
                    if !replace {
                        return Err(format!(
                            "Choose Replace to overwrite the entire {} effect.",
                            current.name
                        ));
                    }
                    saved.id = current.id;
                    drop_unused_mask_windows(&mut saved);
                    ops.push(Operation::RemoveEffect {
                        clip: clip_id,
                        effect: current.id,
                    });
                    ops.push(Operation::InsertEffect {
                        clip: clip_id,
                        index,
                        effect: saved,
                    });
                }
            } else {
                if saved.name == MODEL_EFFECT {
                    return Err("Select a model clip for this preset.".into());
                }
                last_id = last_id.checked_add(1).ok_or("No effect IDs left.")?;
                saved.id = EffectId(last_id);
                drop_unused_mask_windows(&mut saved);
                ops.push(Operation::AddEffect {
                    clip: clip_id,
                    effect: saved,
                });
            }
        }
        apply_batch(&mut doc.clone(), &ops).map_err(|e| e.to_string())?;
        Ok(ops)
    }
}

// Each operation must leave the model's intrinsic effect present and enabled.
fn replace_model(
    clip: ClipId,
    current: &Effect,
    saved: Effect,
    ops: &mut Vec<Operation>,
) -> Result<(), String> {
    if !saved.enabled
        || saved.enabled_curve.is_some()
        || saved.parameters.keys().ne(current.parameters.keys())
    {
        return Err("The preset needs a complete set of model controls.".into());
    }
    let effect = current.id;
    for (name, value) in saved.parameters {
        ops.push(Operation::SetEffectParam {
            clip,
            effect,
            name,
            value,
        });
    }
    for name in current.keyframes.keys() {
        if !saved.keyframes.contains_key(name) {
            ops.push(Operation::ClearEffectKeyframes {
                clip,
                effect,
                name: name.clone(),
            });
        }
    }
    for (name, curve) in saved.keyframes {
        ops.push(Operation::SetEffectKeyframes {
            clip,
            effect,
            name,
            curve,
        });
    }
    Ok(())
}

fn folder(root: &Path) -> Result<PathBuf, String> {
    kinewright_media::data_subdirectory(root, Path::new("motion-presets"))
        .map_err(|e| e.to_string())
}

fn path(root: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || name.len() > 160
        || name.contains('/')
        || name.chars().any(char::is_control)
    {
        return Err("Choose a short name without a slash or line break.".into());
    }
    Ok(folder(root)?.join(format!("{name}.json")))
}

pub(super) fn names(root: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(folder(root)?).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry.file_type().map_err(|e| e.to_string())?.is_file()
            && let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".json"))
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

pub(super) fn save(root: &Path, name: &str, preset: &SavedMove) -> Result<(), String> {
    let path = path(root, name)?;
    let bytes = serde_json::to_vec(preset).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("This preset exceeds 1 MiB. Save a single effect instead.".into());
    }
    let mut file = fs::File::create_new(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => "That name is in use. Choose a different name.".into(),
        _ => e.to_string(),
    })?;
    if let Err(e) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(path);
        return Err(e.to_string());
    }
    Ok(())
}

pub(super) fn load(root: &Path, name: &str) -> Result<SavedMove, String> {
    let path = path(root, name)?;
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("The preset file is missing or unavailable.".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("This preset exceeds 1 MiB.".into());
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub(super) fn delete(root: &Path, name: &str) -> Result<(), String> {
    fs::remove_file(path(root, name)?).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::{
        AutomationCurve, Keyframe, KeyframeInterpolation, ParamValue, SolidColor, Track, TrackId,
    };
    use kinewright_media::test_support::TempDirectory;

    fn solid(frames: i64) -> Document {
        let mut doc = Document {
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            }],
            ..Document::default()
        };
        apply_batch(
            &mut doc,
            &[Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode::ZERO,
                duration: TimeCode(frames),
                color: SolidColor {
                    r: 10,
                    g: 20,
                    b: 30,
                },
            }],
        )
        .unwrap();
        doc
    }

    fn animated() -> Effect {
        Effect {
            id: EffectId(8),
            name: "transform".into(),
            enabled: true,
            enabled_curve: None,
            parameters: [("scale_percent".into(), ParamValue::Integer(75))].into(),
            keyframes: [(
                "x_basis_points".into(),
                AutomationCurve {
                    motion: None,
                    keyframes: [
                        (-1, -1000),
                        (0, 0),
                        (8, 400),
                        (30, 500),
                        (50, 400),
                        (60, 0),
                        (65, -1000),
                    ]
                    .into_iter()
                    .map(|(at, value)| Keyframe {
                        at: TimeCode(at),
                        value,
                        interpolation: KeyframeInterpolation::Bezier {
                            x1: 25,
                            y1: 30,
                            x2: 90,
                            y2: 255,
                        },
                        tangent_in: 3,
                        tangent_out: 0,
                    })
                    .collect(),
                },
            )]
            .into(),
        }
    }

    fn source() -> Document {
        let mut doc = solid(61);
        let clip = doc.tracks[0].clips[0].id;
        apply_batch(
            &mut doc,
            &[Operation::AddEffect {
                clip,
                effect: animated(),
            }],
        )
        .unwrap();
        doc
    }

    #[test]
    fn saved_model_moves_fit_only_models_and_replace_in_place() {
        use crate::inspector_ui::model_tests::{MODEL, model_project};
        use kinewright_core::model_effect;

        let mut doc = model_project();
        let id = model_effect(doc.clip(MODEL).unwrap()).unwrap().id;
        let curve = |name: &str| Operation::SetEffectKeyframes {
            clip: MODEL,
            effect: id,
            name: name.into(),
            curve: animated().keyframes.remove("x_basis_points").unwrap(),
        };
        apply_batch(
            &mut doc,
            &[
                curve("rotation_z_tenths"),
                Operation::SetEffectParam {
                    clip: MODEL,
                    effect: id,
                    name: "lens_mm".into(),
                    value: ParamValue::Integer(85),
                },
            ],
        )
        .unwrap();
        for card in [None, Some(id)] {
            let saved =
                SavedMove::capture(doc.clip(MODEL).unwrap(), 60, card, Timing::default()).unwrap();
            let mut target = model_project();
            assert!(saved.plan(&target, ClipId(1), true).is_err());
            curve("x_basis_points").apply(&mut target).unwrap();
            if card.is_some() {
                assert!(saved.plan(&target, MODEL, false).is_err());
            }
            let ops = saved.plan(&target, MODEL, card.is_some()).unwrap();
            apply_batch(&mut target, &ops).unwrap();
            let effect = model_effect(target.clip(MODEL).unwrap()).unwrap();
            assert_eq!(effect.id, id);
            assert_eq!(
                effect.static_integer_parameter("lens_mm"),
                Some(if card.is_some() { 85 } else { 50 })
            );
            assert_eq!(
                effect.keyframes.contains_key("x_basis_points"),
                card.is_none()
            );
            assert_eq!(
                effect.integer_parameter_at("rotation_z_tenths", TimeCode(30)),
                Some(500)
            );
            assert!(saved.plan(&target, MODEL, false).is_err());
            assert!(saved.plan(&target, MODEL, true).is_ok());
        }
    }

    #[test]
    fn saved_animation_fits_another_project_and_keeps_both_ends_and_custom_handles() {
        const NAME: &str = "Title · blue";
        let temp = TempDirectory::new("motion-save");
        let doc = source();
        let preset = SavedMove::capture(
            &doc.tracks[0].clips[0],
            61,
            None,
            Timing {
                intro: 10,
                outro: 10,
            },
        )
        .unwrap();
        save(temp.root(), NAME, &preset).unwrap();
        assert!(save(temp.root(), NAME, &preset).is_err());
        assert!(save(temp.root(), "../outside", &preset).is_err());
        assert_eq!(names(temp.root()).unwrap(), [NAME]);
        let preset = load(temp.root(), NAME).unwrap();
        let mut other = solid(121);
        let clip = other.tracks[0].clips[0].id;
        let ops = preset.plan(&other, clip, false).unwrap();
        apply_batch(&mut other, &ops).unwrap();
        let effect = &other.clip(clip).unwrap().effects[0];
        assert_ne!(effect.id, EffectId(8));
        assert!(effect.parameters.is_empty());
        let keys = &effect.keyframes["x_basis_points"].keyframes;
        assert_eq!(
            keys.iter().map(|k| k.at.0).collect::<Vec<_>>(),
            [-1, 0, 8, 60, 110, 120, 125]
        );
        assert_eq!(keys[3].tangent_in, 3);
        assert_eq!(
            keys[3].interpolation,
            animated().keyframes["x_basis_points"].keyframes[3].interpolation
        );
        assert!(preset.plan(&other, clip, false).is_err());
        assert!(preset.plan(&other, clip, true).is_ok());
        delete(temp.root(), NAME).unwrap();
        assert!(names(temp.root()).unwrap().is_empty());
        assert!(preset.plan(&solid(15), clip, false).is_err());
        assert!(preset.plan(&solid(21), clip, false).is_err());
    }

    #[test]
    fn applied_motion_survives_a_handle_edit_save_reopen_and_both_trims() {
        let preset = SavedMove::capture(
            &source().tracks[0].clips[0],
            61,
            None,
            Timing {
                intro: 10,
                outro: 10,
            },
        )
        .unwrap();
        let mut doc = solid(121);
        let clip = doc.tracks[0].clips[0].id;
        let ops = preset.plan(&doc, clip, false).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        let effect = &doc.clip(clip).unwrap().effects[0];
        let mut curve = effect.keyframes["x_basis_points"].clone();
        let adjusted = KeyframeInterpolation::Bezier {
            x1: 11,
            y1: 47,
            x2: 130,
            y2: 201,
        };
        curve.keyframes[3].interpolation = adjusted;
        Operation::SetEffectKeyframes {
            clip,
            effect: effect.id,
            name: "x_basis_points".into(),
            curve,
        }
        .apply(&mut doc)
        .unwrap();
        let mut reopened: Document =
            serde_json::from_slice(&serde_json::to_vec(&doc).unwrap()).unwrap();
        for (first, end, middle) in [(0, 81, 40), (20, 81, 30), (20, 121, 50), (0, 121, 60)] {
            Operation::TrimClip {
                clip,
                new_source: TimeCode(first)..TimeCode(end),
            }
            .apply(&mut reopened)
            .unwrap();
            let keys =
                &reopened.clip(clip).unwrap().effects[0].keyframes["x_basis_points"].keyframes;
            let last = end - first - 1;
            assert_eq!(
                keys.iter().map(|k| k.at.0).collect::<Vec<_>>(),
                [-1, 0, 8, middle, last - 10, last, last + 5]
            );
            assert_eq!(keys[3].interpolation, adjusted);
        }
        assert_eq!(doc, reopened);
        assert!(
            Operation::TrimClip {
                clip,
                new_source: TimeCode(0)..TimeCode(15)
            }
            .apply(&mut reopened)
            .is_err()
        );
        assert_eq!(doc, reopened);
    }

    #[test]
    fn replacing_a_whole_effect_preserves_its_position_id_and_siblings() {
        let original = source();
        let preset = SavedMove::capture(
            &original.tracks[0].clips[0],
            61,
            Some(EffectId(8)),
            Timing::default(),
        )
        .unwrap();
        let mut doc = solid(61);
        let clip = doc.tracks[0].clips[0].id;
        let mut existing = animated();
        existing.id = EffectId(3);
        existing.parameters.clear();
        existing.keyframes.clear();
        let opacity = Effect {
            id: EffectId(5),
            name: "opacity".into(),
            ..existing.clone()
        };
        apply_batch(
            &mut doc,
            &[
                Operation::AddEffect {
                    clip,
                    effect: existing,
                },
                Operation::AddEffect {
                    clip,
                    effect: opacity.clone(),
                },
            ],
        )
        .unwrap();
        assert!(preset.plan(&doc, clip, false).is_err());
        let ops = preset.plan(&doc, clip, true).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        let mut replaced = doc.clip(clip).unwrap().effects[0].clone();
        assert!(
            replaced
                .keyframes
                .get_mut("x_basis_points")
                .unwrap()
                .motion
                .take()
                .is_some()
        );
        assert_eq!(
            replaced,
            Effect {
                id: EffectId(3),
                ..animated()
            }
        );
        assert_eq!(doc.clip(clip).unwrap().effects[1..], [opacity]);
    }

    /// A preset with windows brings their count along, and one that never
    /// showed a window leaves such values behind.
    #[test]
    fn a_saved_mask_brings_only_windows_that_show() {
        let hold = |value| AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(0),
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            }],
        };
        let mask = |keyed: &[(&str, i64)]| Effect {
            id: EffectId(8),
            name: "mask".into(),
            enabled: true,
            enabled_curve: None,
            parameters: [].into(),
            keyframes: (keyed.iter())
                .map(|(name, value)| ((*name).into(), hold(*value)))
                .collect(),
        };
        let preset = |effect: Effect, whole: bool| {
            let mut clip = source().tracks[0].clips[0].clone();
            clip.effects = vec![effect];
            let card = whole.then_some(EffectId(8));
            SavedMove::capture(&clip, 61, card, Timing::default()).unwrap()
        };
        let mut doc = solid(61);
        let clip = doc.tracks[0].clips[0].id;

        let hidden = mask(&[("window0_invert", 1), ("invert", 1)]);
        let ops = preset(hidden, true).plan(&doc, clip, false).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        let names = |doc: &Document| -> Vec<String> {
            let effect = &doc.clip(clip).unwrap().effects[0];
            effect.keyframes.keys().cloned().collect()
        };
        assert_eq!(names(&doc), ["invert"]);

        // `combine_token` comes before the count in a preset.
        let shown = mask(&[("window_count", 2), ("combine_token", 1)]);
        let ops = preset(shown, false).plan(&doc, clip, true).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        assert_eq!(names(&doc), ["combine_token", "invert", "window_count"]);

        // Saved keys that show no window take the old windows' keys away.
        let none = mask(&[("window_count", 0)]);
        let ops = preset(none, false).plan(&doc, clip, true).unwrap();
        apply_batch(&mut doc, &ops).unwrap();
        assert_eq!(names(&doc), ["invert", "window_count"]);
    }

    #[test]
    fn a_saved_animation_cannot_smuggle_in_static_values() {
        let mut preset =
            SavedMove::capture(&source().tracks[0].clips[0], 61, None, Timing::default()).unwrap();
        preset.effects[0]
            .parameters
            .insert("scale_percent".into(), ParamValue::Integer(75));
        let other = solid(61);
        assert!(
            preset
                .plan(&other, other.tracks[0].clips[0].id, true)
                .is_err()
        );
    }
}
