//! Static HDR claims from the selected stream and the frame already decoded at import.

use std::collections::BTreeMap;

use ffmpeg_next as ffmpeg;
use kinewright_core::{
    HdrMetadataKind::{self, ContentLight, MasteringDisplay},
    HdrMetadataRecord,
    HdrMetadataScope::{self, Frame, Stream},
};

pub(crate) fn stream_records(stream: &ffmpeg::Stream<'_>) -> Vec<HdrMetadataRecord> {
    use ffmpeg::codec::packet::side_data::Type;

    stream
        .side_data()
        .filter_map(|side| {
            let kind = match side.kind() {
                Type::MasteringDisplayMetadata => MasteringDisplay,
                Type::ContentLightLevel => ContentLight,
                _ => return None,
            };
            Some(record(Stream, kind, side.data()))
        })
        .collect()
}

pub(crate) fn append_first_frame(
    records: &mut Vec<HdrMetadataRecord>,
    frame: &ffmpeg::frame::Video,
) {
    use ffmpeg::frame::side_data::Type;

    for (native, kind) in [
        (Type::MasteringDisplayMetadata, MasteringDisplay),
        (Type::ContentLightLevel, ContentLight),
    ] {
        if let Some(side) = frame.side_data(native) {
            records.push(record(Frame(0), kind, side.data()));
        }
    }
}

fn record(scope: HdrMetadataScope, kind: HdrMetadataKind, data: &[u8]) -> HdrMetadataRecord {
    // The bindings expose only bytes. FFmpeg 9's mastering_display_metadata.h
    // uses two unsigned ints for light and ten AVRationals followed by two
    // presence flags for mastering. Both layouts use native byte order.
    let (words, _) = data.as_chunks::<4>();
    let fields = match kind {
        ContentLight => ["max_content", "max_average"]
            .into_iter()
            .zip(words)
            .map(|(key, &bytes)| (key.to_owned(), u32::from_ne_bytes(bytes).to_string()))
            .collect(),
        MasteringDisplay => mastering_fields(words),
    };
    HdrMetadataRecord {
        scope,
        kind,
        fields,
    }
}

fn mastering_fields(words: &[[u8; 4]]) -> BTreeMap<String, String> {
    const PRIMARIES: &[&str] = &[
        "red_x",
        "red_y",
        "green_x",
        "green_y",
        "blue_x",
        "blue_y",
        "white_point_x",
        "white_point_y",
    ];
    const LUMINANCE: &[&str] = &["min_luminance", "max_luminance"];

    let mut fields = BTreeMap::new();
    let Some((values, flags)) = words.split_first_chunk::<20>() else {
        return fields;
    };
    let (ratios, _) = values.as_chunks::<2>();
    let (primaries, luminance) = ratios.split_at(PRIMARIES.len());
    for ((names, pairs), &flag) in [(PRIMARIES, primaries), (LUMINANCE, luminance)]
        .into_iter()
        .zip(flags)
    {
        if i32::from_ne_bytes(flag) == 0 {
            continue;
        }
        for (&name, &[num, den]) in names.iter().zip(pairs) {
            let raw = format!("{}/{}", i32::from_ne_bytes(num), i32::from_ne_bytes(den));
            fields.insert(name.to_owned(), raw);
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinewright_core::HdrMetadataStatus::{Malformed, Partial};

    #[test]
    fn mastering_presence_flags_guard_native_rationals() {
        let mut words = [0_i32; 22];
        words[16..].copy_from_slice(&[3, 10_000, 9_000_000, 10_000, 0, 1]);
        let read = |words: &[i32]| {
            let data: Vec<_> = words.iter().copied().flat_map(i32::to_ne_bytes).collect();
            record(Stream, MasteringDisplay, &data)
        };
        let luminance = read(&words);
        assert_eq!(luminance.status(), Partial);
        assert_eq!(luminance.fields.len(), 2);
        assert_eq!(luminance.fields["min_luminance"], "3/10000");
        assert_eq!(luminance.fields["max_luminance"], "9000000/10000");

        words[20..].copy_from_slice(&[1, 0]);
        words[..4].copy_from_slice(&[-1, 50_000, 32_000, 0]);
        let primaries = read(&words);
        assert_eq!(primaries.status(), Malformed);
        assert_eq!(primaries.fields.len(), 8);
        assert_eq!(primaries.fields["red_x"], "-1/50000");
        assert_eq!(primaries.fields["red_y"], "32000/0");
        assert!(!primaries.fields.contains_key("max_luminance"));
        assert_eq!(read(&words[..20]).status(), Partial);
    }

    #[test]
    fn incomplete_or_oversized_light_values_survive_without_narrowing() {
        let values = [1000_u32, u32::MAX];
        let data: Vec<_> = values.into_iter().flat_map(u32::to_ne_bytes).collect();
        let short = record(Stream, ContentLight, &data[..7]);
        assert_eq!(short.status(), Partial);
        assert_eq!(short.fields.len(), 1);
        assert_eq!(short.fields["max_content"], "1000");
        let large = record(Stream, ContentLight, &data);
        assert_eq!(large.status(), Malformed);
        assert_eq!(large.fields["max_average"], "4294967295");
    }
}
