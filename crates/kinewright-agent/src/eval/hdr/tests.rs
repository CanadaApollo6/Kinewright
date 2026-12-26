use super::*;

const QUANTITIES: [&str; 5] = [
    "hdr_import",
    "insertion",
    "programme_light",
    "lane_tags",
    "sdr_regression",
];

#[test]
fn cc8_hdr_assertions_round_trip_as_colour_quantities() {
    for name in QUANTITIES {
        let wire = serde_json::json!({"hdr": name});
        let assertion: EvalAssertion = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&assertion).unwrap(), wire);
        assert!(is_color_assertion(&assertion));
        assert!(!is_audio_assertion(&assertion));
    }
}
