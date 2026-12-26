//! Work on many parents grows with their number, not with its square.

use super::cuts::paste;
use super::*;

/// The CPU time of this thread, which other work on the computer does not add
/// to. The system brings the count up to date when the thread gives way.
fn cpu_ns() -> u64 {
    std::thread::yield_now();
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
    stat.split_whitespace().next().unwrap().parse().unwrap()
}

/// What `work` costs, done over and over until the count is large enough to
/// trust.
fn cost(work: impl Fn()) -> u64 {
    let mut runs = 1;
    loop {
        let from = cpu_ns();
        (0..runs).for_each(|_| work());
        let spent = cpu_ns() - from;
        if spent > 40_000_000 {
            return spent / runs;
        }
        runs *= 2;
    }
}

const FEW: u64 = 300;

/// Four times as many parents may cost up to seven times as much. Work that
/// grows with the square costs sixteen times as much.
#[track_caller]
fn grows_with_the_number<T>(prepare: impl Fn(u64) -> T, work: impl Fn(&T)) {
    let [few, many] = [FEW, 4 * FEW].map(|many| {
        let given = prepare(many);
        cost(|| work(&given))
    });
    assert!(many < 7 * few, "{few} ns, then {many} ns");
}

/// `many` clips of 10 frames on track 1, and as many on track 2 that each
/// follow the one below.
fn pairs(many: u64) -> Document {
    let mut document = project(&[&[], &[], &[]]);
    let scaled = transform(1, &[("scale_percent", 50)]);
    let Operation::AddEffect { effect, .. } = scaled else {
        unreachable!()
    };
    let black = SolidColor { r: 0, g: 0, b: 0 };
    for index in 0..many {
        let at = TimeCode(i64::try_from(index).unwrap() * 10);
        let solid = |id| {
            let content = ClipContent::Solid(black);
            Clip::showing(ClipId(id), content, TimeCode(0)..TimeCode(10), at)
        };
        let (mut below, mut above) = (solid(index + 1), solid(many + index + 1));
        below.effects.push(effect.clone());
        above.parent = Some(Box::new(ParentLink {
            clip: Some(below.id),
            ..ParentLink::default()
        }));
        document.tracks[0].clips.push(below);
        document.tracks[1].clips.push(above);
    }
    document.duration = TimeCode(i64::try_from(many).unwrap() * 10);
    document.validate().unwrap();
    document
}

/// Every parent is cut in two and loses its first part in one edit.
#[test]
fn many_parents_are_handed_over_at_once() {
    let prepare = |many: u64| {
        let mut document = pairs(many);
        let next = document.next_clip_id().unwrap().0;
        let mut cut = Vec::new();
        for (id, clip) in (next..).zip(document.tracks[0].clips.drain(..)) {
            let mut right = clip.clone();
            right.id = ClipId(id);
            right.source_range.start.0 += 5;
            right.timeline_start.0 += 5;
            let mut left = clip;
            left.source_range.end.0 = right.source_range.start.0;
            cut.extend([left, right]);
        }
        document.tracks[0].clips = cut;
        document.validate().unwrap();
        let source = project(&[&[], &[], &[(0, 5)]]);
        let at = i64::try_from(many).unwrap() * 10;
        let plan = paste(&source, &[1], &document, at, ThreePointMode::Overwrite);
        let mut edits = plan.operations;
        let Some(Operation::PasteClips { remove, .. }) = edits.last_mut() else {
            panic!("{edits:?}")
        };
        remove.extend((1..=many).map(ClipId));
        (document, edits)
    };
    let after = |(document, edits): &(Document, Vec<Operation>)| {
        let mut document = document.clone();
        apply_batch(&mut document, edits).unwrap();
        document
    };
    let given = prepare(20);
    for (index, child) in after(&given).tracks[1].clips.iter().enumerate() {
        let right = given.0.tracks[0].clips[2 * index + 1].id;
        assert_eq!(child.parent_clip(), Some(right));
    }
    grows_with_the_number(prepare, |given| drop(after(given)));
}

#[test]
fn many_parents_are_copied_and_pasted() {
    grows_with_the_number(pairs, |document| {
        let clips = (document.timeline().video_clips())
            .map(|clip| clip.id)
            .collect();
        let copied = CopiedClips::copy(document, &clips).unwrap();
        let end = document.duration;
        let plan = (copied.paste(document, end, ThreePointMode::Overwrite)).unwrap();
        assert_eq!(plan.operations.len(), 1);
    });
}

/// Which layers an edit left out of step, and whether an edit of one clip
/// touched the others.
#[test]
fn many_parents_are_compared() {
    let prepare = |many| {
        let before = pairs(many);
        let mut after = before.clone();
        for clip in &mut after.tracks[1].clips {
            clip.effects.clone_from(&before.tracks[0].clips[0].effects);
        }
        (before, after)
    };
    grows_with_the_number(prepare, |(before, after)| {
        assert_eq!(slipped_layers(before, after), []);
    });
}

#[test]
fn many_carried_titles_are_checked() {
    let prepare = |many| {
        let mut document = pairs(many);
        for clip in &mut document.tracks[1].clips {
            clip.content = ClipContent::Title(CaptionPreset::Clean.title("Name"));
        }
        document.validate().unwrap();
        document
    };
    grows_with_the_number(prepare, |document| {
        let report = qa_document(document);
        assert_eq!(report.document_duration, document.duration);
    });
}
