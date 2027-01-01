use super::{NextSelection, Timeline};
use kinewright_core::{
    CaptionPreset, ClipContent, ClipId, Operation, ParamValue, TimeCode, Title, TrackKind,
    title_layout, title_parameter_value,
};

const LOOK: [&str; 5] = [
    "font_size_token",
    "color_token",
    "position",
    "alignment",
    "background_scrim",
];

impl Timeline {
    fn selected_title(&self) -> Result<(ClipId, &Title), String> {
        let id = self.selected.ok_or("Select a title")?;
        match self.editable()?.clip(id).map(|clip| &clip.content) {
            Some(ClipContent::Title(title)) => Ok((id, title)),
            _ => Err("Select a title".into()),
        }
    }

    pub fn lettering(&self) -> Option<&Title> {
        self.selected_title().ok().map(|(_, title)| title)
    }

    pub fn insert_lettering(
        &mut self,
        at: TimeCode,
        duration: TimeCode,
        text: &str,
        preset: Option<CaptionPreset>,
    ) -> Result<(), String> {
        check_text(text)?;
        let doc = self.editable()?;
        let clip = doc.next_clip_id().map_err(|e| e.to_string())?;
        let span = at..at.checked_add(duration).ok_or("Title ends too late")?;
        let free = doc
            .tracks
            .iter()
            .rev()
            .find(|track| track.kind == TrackKind::Video)
            .filter(|track| {
                !self.locked.contains(&track.id)
                    && doc.timeline().has_room_for_a_layer(track, &span)
            });
        let (track, mut operations) = match free {
            Some(track) => (track.id, Vec::new()),
            None => super::tracks::insert_track(doc, TrackKind::Video)?,
        };
        let title = match preset {
            Some(preset) => preset.title(text),
            None => Title {
                text: text.into(),
                ..Title::default()
            },
        };
        operations.push(Operation::AddTitle {
            track,
            at,
            duration,
            title,
        });
        self.apply_lettering(clip, operations, NextSelection::Single(clip))
    }

    pub fn rewrite_lettering(&mut self, text: &str) -> Result<(), String> {
        check_text(text)?;
        self.set_lettering("text", ParamValue::Text(text.into()))
    }

    pub fn style_lettering(&mut self, field: u64, value: u64) -> Result<(), String> {
        let choice = |names: &[&str]| {
            let name = names.get(usize::try_from(value).ok()?)?;
            Some(ParamValue::Text((*name).into()))
        };
        let number = || i64::try_from(value).ok().map(ParamValue::Integer);
        let (name, value) = match field {
            0 => ("font_size_token", number()),
            1 => ("color_token", number()),
            2 => ("position", choice(&["center", "lower_third", "top"])),
            3 => ("alignment", choice(&["center", "left", "right"])),
            4 => (
                "background_scrim",
                (value < 2).then_some(ParamValue::Boolean(value == 1)),
            ),
            5 => (
                "caption_preset",
                choice(&["none", "clean", "social", "minimal"]),
            ),
            _ => return Err("Unknown title style".into()),
        };
        self.set_lettering(name, value.ok_or("Unknown title style")?)
    }

    fn set_lettering(&mut self, name: &str, value: ParamValue) -> Result<(), String> {
        let (clip, title) = self.selected_title()?;
        if title_parameter_value(title, name).as_ref() == Some(&value) {
            return Ok(());
        }
        let set = |name: &str, value| Operation::SetTitleParam {
            clip,
            name: name.into(),
            value,
        };
        let plain = name == "caption_preset" && value == ParamValue::Text("none".into());
        let mut operations = vec![set(name, value)];
        if plain {
            let look = Title::default();
            operations.extend(
                LOOK.into_iter()
                    .filter_map(|name| Some(set(name, title_parameter_value(&look, name)?))),
            );
        }
        self.apply_lettering(clip, operations, NextSelection::Keep)
    }

    fn apply_lettering(
        &mut self,
        clip: ClipId,
        operations: Vec<Operation>,
        next: NextSelection,
    ) -> Result<(), String> {
        let preview = self.preview_ops(operations.clone())?;
        let Some(ClipContent::Title(title)) = preview.clip(clip).map(|clip| &clip.content) else {
            return Err("Missing title".into());
        };
        let movie = preview.resolution;
        let monitor = kinewright_media::monitor_resolution(movie);
        if title_layout(title, monitor).is_none()
            || (monitor != movie && title_layout(title, movie).is_none())
        {
            return Err("Text doesn’t fit the frame".into());
        }
        self.apply(operations, next)
    }
}

fn check_text(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("Enter some text".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::open;
    use super::*;
    use crate::cut::tests::linked;
    use kinewright_core::{
        Command, Document, Lettering, ModelAsset, TextMove, TextOffsets, TitleAlignment,
        TitlePosition, Track, TrackId, TrackMatte,
    };

    const AT: TimeCode = TimeCode(15);
    const LONG: TimeCode = TimeCode(40);

    fn blank() -> (tempfile::TempDir, Timeline) {
        let mut doc = linked();
        doc.tracks.push(Track {
            id: TrackId(3),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        doc.tracks.swap(1, 2);
        open(&doc)
    }

    fn order(doc: &Document) -> Vec<u64> {
        doc.tracks.iter().map(|track| track.id.0).collect()
    }

    fn undo_then_redo(t: &mut Timeline, before: &Document) {
        let after = t.document().clone();
        t.execute(Command::Undo).unwrap();
        assert_eq!(t.document().as_ref(), before);
        t.execute(Command::Redo).unwrap();
        assert_eq!(t.document(), &after);
    }

    #[test]
    fn a_title_uses_the_free_top_video_track_and_survives_a_save() {
        let (_dir, mut t) = blank();
        let before = t.document().clone();
        t.select(1);
        t.insert_lettering(AT, LONG, "Rush\nhour", None).unwrap();
        let title = Title {
            text: "Rush\nhour".into(),
            ..Title::default()
        };
        assert_eq!(t.lettering(), Some(&title));
        assert_eq!(order(t.document()), [1, 3, 2]);
        let clip = &t.document().tracks[1].clips[0];
        assert_eq!(t.inspected(), Some(clip.id));
        assert_eq!(clip.timeline_start, AT);
        assert_eq!(t.document().clip_duration(clip).unwrap(), LONG);
        assert_eq!(t.document().tracks[0], before.tracks[0]);
        assert_eq!(t.document().tracks[2], before.tracks[2]);
        undo_then_redo(&mut t, &before);
        t.save().unwrap();
        let saved = kinewright_project::load_document(t.path().unwrap())
            .unwrap()
            .0;
        assert_eq!(&saved, t.document().as_ref());
    }

    #[test]
    fn a_busy_or_locked_top_track_gets_a_new_one_above_it_in_one_undo_step() {
        let mut doc = linked();
        let mut bed = doc.tracks[1].clone();
        bed.id = TrackId(3);
        bed.clips.clear();
        doc.tracks.push(bed);
        let (_dir, mut t) = open(&doc);
        for (at, locked) in [(AT, false), (TimeCode(70), true)] {
            if locked {
                (0..3).for_each(|lane| t.toggle_lock(lane).unwrap());
            }
            let before = t.document().clone();
            t.insert_lettering(at, LONG, "Over", Some(CaptionPreset::Social))
                .unwrap();
            assert_eq!(order(t.document()), [1, 4, 2, 3]);
            assert_eq!(t.document().tracks[0], doc.tracks[0]);
            assert_eq!(t.document().tracks[2..], doc.tracks[1..]);
            assert_eq!(t.lettering(), Some(&CaptionPreset::Social.title("Over")));
            undo_then_redo(&mut t, &before);
            t.execute(Command::Undo).unwrap();
            assert!(!t.can_undo());
        }
    }

    #[test]
    fn touching_titles_share_a_track_but_an_overlap_or_a_matte_needs_a_new_one() {
        let (_dir, mut t) = blank();
        t.insert_lettering(AT, LONG, "One", None).unwrap();
        t.insert_lettering(TimeCode(55), LONG, "Two", None).unwrap();
        assert_eq!(order(t.document()), [1, 3, 2]);
        t.insert_lettering(TimeCode(80), LONG, "Three", None)
            .unwrap();
        assert_eq!(order(t.document()), [1, 3, 4, 2]);

        let mut doc = blank().1.document().as_ref().clone();
        doc.tracks[0].clips[0].track_matte = Some(TrackMatte {
            track: TrackId(3),
            channel: Default::default(),
            invert: false,
        });
        let (_dir, mut t) = open(&doc);
        t.insert_lettering(AT, LONG, "Seen", None).unwrap();
        assert_eq!(order(t.document()), [1, 3, 4, 2]);
        assert!(t.document().tracks[1].clips.is_empty());
    }

    #[test]
    fn refused_text_times_and_styles_change_nothing() {
        let (_dir, mut t) = blank();
        let long = "a".repeat(513);
        for (at, duration, text) in [
            (AT, LONG, " \n\t"),
            (AT, LONG, ""),
            (AT, LONG, long.as_str()),
            (AT, TimeCode(0), "Title"),
            (AT, TimeCode(-1), "Title"),
            (TimeCode(-1), LONG, "Title"),
            (TimeCode(i64::MAX), LONG, "Title"),
        ] {
            assert!(t.insert_lettering(at, duration, text, None).is_err());
        }
        assert!(!t.dirty() && !t.can_undo());

        t.select(1);
        assert_eq!(t.lettering(), None);
        assert!(t.rewrite_lettering("Media").is_err());
        assert!(t.style_lettering(0, 2).is_err());
        t.select(0);
        assert!(t.rewrite_lettering("Nothing").is_err());

        t.insert_lettering(AT, LONG, "Title", None).unwrap();
        let before = t.document().clone();
        for text in [" \n", "", long.as_str()] {
            assert!(t.rewrite_lettering(text).is_err());
        }
        for (field, value) in [
            (0, 7),
            (1, 3),
            (2, 3),
            (3, 3),
            (4, 2),
            (5, 4),
            (6, 0),
            (0, u64::MAX),
            (2, u64::MAX),
        ] {
            assert!(t.style_lettering(field, value).is_err());
        }
        assert_eq!(t.document(), &before);
    }

    #[test]
    fn text_must_fit_the_monitor_as_well_as_the_movie_before_it_enters_history() {
        let (_dir, mut t) = blank();
        let line = "W".repeat(230);
        let title = Title {
            text: line.clone().into(),
            ..Title::default()
        };
        assert!(kinewright_core::title_layout(&title, (1920, 1080)).is_some());
        assert!(kinewright_core::title_layout(&title, (1280, 720)).is_none());
        assert!(t.insert_lettering(AT, LONG, &line, None).is_err());
        assert!(!t.dirty() && !t.can_undo());

        t.insert_lettering(AT, LONG, "Title", None).unwrap();
        t.style_lettering(5, 1).unwrap();
        t.execute(Command::Undo).unwrap();
        assert!(t.rewrite_lettering(&line).is_err());
        assert_eq!(t.lettering().unwrap().text.as_ref(), "Title");
        t.execute(Command::Redo).unwrap();
        t.rewrite_lettering(&line).unwrap();
        let wrapped = t.document().clone();
        assert!(t.style_lettering(5, 0).is_err());
        assert_eq!(t.document(), &wrapped);
    }

    #[test]
    fn locks_and_external_assets_refuse_edits_and_keep_redo() {
        let (_dir, mut t) = blank();
        t.insert_lettering(AT, LONG, "Title", None).unwrap();
        t.rewrite_lettering("Changed").unwrap();
        t.execute(Command::Undo).unwrap();
        t.toggle_lock(1).unwrap();
        let before = t.document().clone();
        assert!(t.rewrite_lettering("No").unwrap_err().contains("locked"));
        for (field, value) in [(0, 2), (5, 2)] {
            assert!(
                t.style_lettering(field, value)
                    .unwrap_err()
                    .contains("locked")
            );
        }
        assert_eq!(t.document(), &before);
        assert!(t.can_redo());
        assert_eq!(&*t.lettering().unwrap().text, "Title");

        let mut doc = before.as_ref().clone();
        doc.model_assets.push(ModelAsset {
            id: Default::default(),
            sha256: "a".repeat(64),
            title: "Mug".into(),
            byte_len: 1,
            source_path: String::new(),
            triangles: 1,
            animation: None,
            ignored_extensions: Vec::new(),
            parts: None,
            cameras: None,
        });
        let mut t = Timeline::new(
            kinewright_project::bundle::BundleWriteAdmission::new_document(),
            doc.into(),
        );
        t.select(2);
        assert_eq!(t.lettering(), None);
        assert!(t.insert_lettering(AT, LONG, "No", None).is_err());
        assert!(t.rewrite_lettering("No").is_err());
        assert!(t.style_lettering(0, 2).is_err());
        assert!(!t.dirty());
    }

    fn animated() -> (tempfile::TempDir, Timeline) {
        let (_dir, mut t) = blank();
        t.insert_lettering(AT, LONG, "Caption", Some(CaptionPreset::Clean))
            .unwrap();
        let mut doc = t.document().as_ref().clone();
        let clip = &mut doc.tracks[1].clips[0];
        clip.blend_mode = kinewright_core::BlendMode::Screen;
        let ClipContent::Title(title) = &mut clip.content else {
            unreachable!()
        };
        title.fade_in_frames = TimeCode(5);
        title.fade_out_frames = TimeCode(6);
        title.words_revealed = 3;
        title.lettering = Some(Box::new(Lettering {
            spacing: 40,
            entrance: Some(TextMove {
                unit: Default::default(),
                order: Default::default(),
                delay_hundredths: 100,
                length_frames: 4,
                offsets: TextOffsets {
                    y_hundredths: 50,
                    ..TextOffsets::REST
                },
                easing: Default::default(),
            }),
            ..Lettering::default()
        }));
        let (dir, mut t) = open(&doc);
        t.select(2);
        (dir, t)
    }

    #[test]
    fn new_words_keep_the_caption_preset_animation_and_every_other_clip() {
        let (_dir, mut t) = animated();
        let before = t.document().clone();
        let id = t.inspected().unwrap();
        t.rewrite_lettering("Two lines\nof words").unwrap();
        let mut expected = before.as_ref().clone();
        let ClipContent::Title(title) = &mut expected.tracks[1].clips[0].content else {
            unreachable!()
        };
        title.text = "Two lines\nof words".into();
        assert_eq!(title.caption_preset, Some(CaptionPreset::Clean));
        assert_eq!(t.document().as_ref(), &expected);
        assert_eq!(t.inspected(), Some(id));
        undo_then_redo(&mut t, &before);
        t.execute(Command::Undo).unwrap();
        assert!(!t.can_undo());
    }

    #[test]
    fn each_style_changes_its_own_field_in_one_undo_step() {
        let (_dir, mut t) = animated();
        type Change = fn(&mut Title);
        let steps: [(u64, u64, Change); 8] = [
            (0, 6, |t| t.font_size_token = 6),
            (1, 2, |t| t.color_token = 2),
            (2, 2, |t| t.position = TitlePosition::Top),
            (2, 0, |t| t.position = TitlePosition::Center),
            (2, 1, |t| t.position = TitlePosition::LowerThird),
            (3, 1, |t| t.alignment = TitleAlignment::Left),
            (3, 2, |t| t.alignment = TitleAlignment::Right),
            (4, 0, |t| t.background_scrim = false),
        ];
        for (field, value, change) in steps {
            let before = t.document().clone();
            let mut expected = t.lettering().unwrap().clone();
            change(&mut expected);
            expected.caption_preset = None;
            t.style_lettering(field, value).unwrap();
            assert_eq!(t.lettering(), Some(&expected));
            undo_then_redo(&mut t, &before);
            t.execute(Command::Undo).unwrap();
            t.style_lettering(field, value).unwrap();
            assert!(!t.can_redo());
        }
    }

    #[test]
    fn repeating_the_current_text_or_style_keeps_the_preset_and_redo() {
        let (_dir, mut t) = animated();
        t.style_lettering(5, 2).unwrap();
        t.execute(Command::Undo).unwrap();
        let before = t.document().clone();
        t.rewrite_lettering("Caption").unwrap();
        for (field, value) in [(0, 0), (1, 0), (2, 1), (3, 0), (4, 1), (5, 1)] {
            t.style_lettering(field, value).unwrap();
        }
        assert_eq!(t.document(), &before);
        assert!(!t.can_undo() && t.can_redo());
    }

    #[test]
    fn presets_restyle_in_one_step_and_title_restores_the_default_look() {
        let (_dir, mut t) = animated();
        for (value, look) in [
            (2, CaptionPreset::Social.title("Caption")),
            (3, CaptionPreset::Minimal.title("Caption")),
            (1, CaptionPreset::Clean.title("Caption")),
            (
                0,
                Title {
                    text: "Caption".into(),
                    ..Title::default()
                },
            ),
        ] {
            let before = t.document().clone();
            let old = t.lettering().unwrap().clone();
            t.style_lettering(5, value).unwrap();
            let expected = Title {
                fade_in_frames: old.fade_in_frames,
                fade_out_frames: old.fade_out_frames,
                words_revealed: old.words_revealed,
                words_revealed_curve: old.words_revealed_curve,
                lettering: old.lettering,
                ..look
            };
            assert_eq!(t.lettering(), Some(&expected));
            undo_then_redo(&mut t, &before);
        }
        t.style_lettering(0, 5).unwrap();
        let custom = t.document().clone();
        t.style_lettering(5, 0).unwrap();
        assert_eq!(t.document(), &custom);
    }
}
