use super::*;
use std::os::unix::fs::symlink;
use std::{fs, path::PathBuf};

fn fixture() -> (PathBuf, Directory) {
    let path = std::env::temp_dir().join(format!("kw-files-{}", random().unwrap()));
    fs::create_dir(&path).unwrap();
    let dir = Directory::open(&path).unwrap();
    (path, dir)
}

#[test]
fn installing_identical_content_is_idempotent_and_never_clobbers_a_conflict() {
    let (path, dir) = fixture();
    let dir = dir.child("scenes", true).unwrap();
    for _ in 0..2 {
        dir.install("test.blend", b"one").unwrap();
    }
    assert!(dir.install("test.blend", b"two").is_err());
    assert_eq!(dir.read("test.blend", 3).unwrap(), b"one");
    assert!(dir.read("test.blend", 2).is_err());
    assert_eq!(fs::read_dir(path.join("scenes")).unwrap().count(), 1);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn partial_media_is_not_discoverable_and_published_files_cannot_be_links() {
    let (path, dir) = fixture();
    {
        let mut part = dir.temporary().unwrap();
        part.file.write_all(b"partial").unwrap();
        assert!(dir.find("movie.mov", 10).unwrap().is_none());
    }
    assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
    symlink(&path, path.join("scenes")).unwrap();
    assert!(dir.child("scenes", true).is_err());
    fs::write(path.join("single"), b"data").unwrap();
    symlink("single", path.join("link")).unwrap();
    assert!(dir.find("link", 10).is_err());
    fs::hard_link(path.join("single"), path.join("duplicate")).unwrap();
    assert!(dir.find("duplicate", 10).is_err());
    for name in [".", "..", "", "a/b", "/"] {
        assert!(dir.find(name, 10).is_err());
    }
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn copied_scene_comes_from_the_checked_bytes_only() {
    let (path, dir) = fixture();
    let content = b"scene";
    let digest = kinewright_hash::sha256_bytes(content);
    dir.install("original", content).unwrap();
    let read = || dir.find("original", 10).unwrap().unwrap();
    let copy = |file| dir.copy_scene(file, &digest, 5, &|| false);
    copy(read()).unwrap();
    let name = format!("{digest}.blend");
    assert_eq!(dir.read(&name, 5).unwrap(), content);
    fs::write(path.join("original"), b"other").unwrap();
    assert!(copy(read()).is_err());
    fs::write(path.join(&name), b"wrong").unwrap();
    fs::write(path.join("original"), content).unwrap();
    assert!(copy(read()).is_err());
    assert!(dir.copy_scene(read(), &digest, 5, &|| true).is_err());
    fs::remove_dir_all(path).unwrap();
}
