//! The files on disk the tests compare with: this crate's own, and the Electron client's while the
//! repository still has them.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// The Electron client's `src/renderer/src`. None, with a line that says so, once it is gone.
pub fn electron_dir() -> Option<PathBuf> {
    let dir = crate_dir().join("../../../src/renderer/src");
    if dir.is_dir() {
        return Some(dir);
    }
    skipped("the Electron client is not in this checkout, so nothing was compared");
    None
}

/// Says that a test checked nothing, and why. Written to stderr itself: cargo keeps back what a
/// passing test prints with the macros.
pub fn skipped(why: &str) {
    let _ = writeln!(std::io::stderr(), "skipped: {why}");
}

/// Every file under `dir`, by its path from there with `/` between the parts.
pub fn files_under(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, files);
                continue;
            }
            let parts: Vec<_> = path
                .strip_prefix(root)
                .unwrap()
                .iter()
                .map(|part| part.to_str().unwrap())
                .collect();
            files.insert(parts.join("/"), fs::read(&path).unwrap());
        }
    }
    let mut files = BTreeMap::new();
    walk(dir, dir, &mut files);
    files
}
