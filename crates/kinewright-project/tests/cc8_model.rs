use kinewright_core::Document;
use kinewright_project::serialize_project_document;

#[test]
fn legacy_sdr_saves_match_the_pre_cc8_writer() {
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../kinewright-core/tests/support/history_operation_cases.json"
    ))
    .unwrap();
    let mut bytes = Vec::new();
    for case in cases.as_object().unwrap().values() {
        let doc: Document = serde_json::from_value(case["document"].clone()).unwrap();
        bytes.extend(serialize_project_document(&doc).unwrap().bytes());
    }
    assert_eq!(bytes.len(), 244_139);
    assert_eq!(kinewright_project::digest_bytes(&bytes), "4dc92bd903f446e3");
}
