use super::*;

fn visible(ui: &mut Inspector, label: &str) -> bool {
    texts(&ui.frame(vec![])).iter().any(|row| row.0 == label)
}

fn save(ui: &mut Inspector) {
    ui.app
        .write_project(&ui._root.path("edit.kinewright"))
        .unwrap();
}

#[test]
fn isolation_is_opt_in_and_needs_a_saved_project_and_configured_model() {
    let mut ui = Inspector::new(paged_recording);
    let before = ui.doc().clone();
    assert!(!visible(&mut ui, "Render"));
    ui.click("Voice isolation");
    assert!(visible(&mut ui, "Save the project first."));
    save(&mut ui);
    assert!(visible(&mut ui, "Voice model unavailable."));
    assert!(!visible(&mut ui, "Render"));
    assert_eq!(ui.doc(), &before);
}
