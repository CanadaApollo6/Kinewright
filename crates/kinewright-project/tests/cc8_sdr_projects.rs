//! CC8 G2 ordinary project files for the media test's exact timelines.

use std::{fs, path::PathBuf};

use kinewright_core::Document;
use kinewright_project::{load_document, serialize_project_document, write_project_document};

#[test]
#[ignore = "run via scripts/cc8_sdr.py"]
fn save_sdr() {
    let dir = PathBuf::from(std::env::var_os("KINEWRIGHT_CC8_OUTPUT").unwrap());
    let documents: Vec<Document> =
        serde_json::from_slice(&fs::read(dir.join("documents.json")).unwrap()).unwrap();
    assert!(!documents.is_empty());
    for (index, document) in documents.iter().enumerate() {
        let path = dir.join(format!("{index:02}.kinewright"));
        assert!(!path.exists());
        write_project_document(document, &path, None).unwrap();
        let (reopened, version, _) = load_document(&path).unwrap();
        assert_eq!(version, 4);
        assert_eq!(reopened, *document);
        assert_eq!(
            serialize_project_document(&reopened).unwrap(),
            fs::read_to_string(path).unwrap()
        );
    }
}
