#[test]
fn cc8_import_authored_spaces_reuses_only_like_records_and_preserves_legacy_binding() {
    let directory = cc4_project_directory("import-space");
    let source = cc4_write_source_cube(&directory);
    let broker = ConfirmationBroker::with_timeout(Duration::from_secs(2));
    let service = cc4_legacy_service(
        vec![cc4_look_lut(5, 1, 50)],
        broker.clone(),
        Some(directory.join("edit.kinewright")),
    );
    for (revision, space, id, reuse) in [
        (0, Some("hdr2020"), 1, false),
        (1, None, 2, false),
        (2, Some("hdr2020"), 1, true),
        (2, Some("sdr709"), 2, true),
    ] {
        let mut args = serde_json::Map::from_iter([
            ("expected_revision".to_owned(), serde_json::json!(revision)),
            ("path".to_owned(), serde_json::json!(source)),
        ]);
        if let Some(space) = space {
            args.insert("authored_space".to_owned(), serde_json::json!(space));
        }
        let request = CallToolRequestParams::new("import_lut_asset").with_arguments(args);
        let result = invoke_in_background(service.clone(), request);
        let approval = wait_for_request(&broker);
        assert!(
            approval
                .description
                .contains(if id == 1 { "Rec.2020" } else { "Rec.709" })
        );
        assert!(broker.approve(approval.id));
        let result = result
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{:?}", result.content);
        let value = result.structured_content.unwrap();
        assert_eq!(value["reused_existing_asset"], reuse);
        assert_eq!(value["applied"], !reuse);
        assert_eq!(value["lut_asset"]["lut_asset_id"], id);
        assert_eq!(
            value["lut_asset"]["authored_space"],
            space.unwrap_or("sdr709")
        );
    }
    let listed = service
        .list_look_assets()
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(listed["assets"][0]["authored_space"], "hdr2020");
    assert_eq!(listed["assets"][1]["authored_space"], "sdr709");
    let converted = service.call_blocking(cc4_convert_request(2, 1, 5)).unwrap();
    assert_eq!(converted.is_error, Some(false), "{:?}", converted.content);
    let result = converted.structured_content.unwrap();
    assert_eq!(result["conversion"]["lut_asset_id"], 2);
    assert_eq!(result["conversion"]["reused_existing_asset"], true);
    let document = cc4_document_of(&service);
    assert_eq!(document.lut_assets.len(), 2);
    assert_eq!(document.lut_assets[0].sha256, document.lut_assets[1].sha256);
    assert_eq!(
        document.tracks[0].clips[0].effects[0].parameters["lut_asset_id"],
        ParamValue::Integer(2)
    );
    let _ = std::fs::remove_dir_all(directory);
}
