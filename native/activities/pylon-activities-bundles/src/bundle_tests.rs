use std::{collections::BTreeSet, fs};

use super::*;
use crate::{
    bridge::THEME_VARS,
    test_files::{crate_dir, electron_dir, files_under},
};

const DUEL: &[&str] = &["bridge", "room", "seats", "duel"];
const CASINO: &[&str] = &["bridge", "room", "cards"];
const PLAIN: &[&str] = &["bridge", "room"];

/// The shared scripts each bundle loads, in order, and whether it has the casino's stylesheet.
const LAYERS: [(&str, &[&str], bool); 10] = [
    ("tic_tac_toe", DUEL, false),
    ("connect4", DUEL, false),
    ("chess", DUEL, false),
    ("uno", CASINO, true),
    ("watch_together", &["bridge", "room", "player"], false),
    ("blackjack", CASINO, true),
    ("poker", CASINO, true),
    ("whiteboard", PLAIN, false),
    ("lucky_seven", CASINO, true),
    ("codewords", PLAIN, false),
];

fn source(id: &str) -> &'static Source {
    SOURCES.iter().find(|s| s.activity_id == id).unwrap()
}

impl Source {
    fn file(&self, name: &str) -> &'static str {
        let mut files = SHARED.iter().chain(self.files);
        files.find(|(path, _)| *path == name).unwrap().1
    }

    fn scripts(&self) -> impl Iterator<Item = &'static File> {
        self.files.iter().filter(|(path, _)| path.ends_with(".js"))
    }

    /// The files its index.html names, in order.
    fn references(&self) -> Vec<&'static str> {
        let after = |attribute: &'static str| {
            self.html.match_indices(attribute).map(move |(at, found)| {
                let value = &self.html[at + found.len()..];
                (at, value.split_once('"').unwrap().0)
            })
        };
        let mut found: Vec<_> = after("<link rel=\"stylesheet\" href=\"")
            .chain(after("<script src=\""))
            .collect();
        found.sort();
        // A tag written any other way would be left in the document, and not be found here.
        let tags = self.html.matches("<link").count() + self.html.matches("<script").count();
        assert_eq!(found.len(), tags, "{}", self.activity_id);
        found.into_iter().map(|(_, path)| path).collect()
    }
}

#[test]
fn there_is_a_bundle_for_each_activity_and_none_for_another_id() {
    assert_eq!(SOURCES.len(), LAYERS.len());
    for (id, ..) in LAYERS {
        let bundle = bundle(id).unwrap();
        assert_eq!(bundle.activity_id, id);
        assert!(bundle.srcdoc.contains("Content-Security-Policy"));
    }
    for id in ["", "shared", "chess ", "Chess", "toString"] {
        assert_eq!(bundle(id), None, "{id}");
    }
}

#[test]
fn each_bundle_builds_into_one_document_with_nothing_left_to_fetch() {
    for (id, layers, casino) in LAYERS {
        let source = source(id);
        let doc = source.srcdoc();
        assert!(!doc.contains("<link") && !doc.contains("<script "), "{id}");
        let scripts = layers.len() + source.scripts().count();
        assert_eq!(doc.matches("<script>").count(), scripts, "{id}");
        // base.css, the casino's and style.css; a script may carry `<style>` as text.
        let in_scripts: usize = source
            .scripts()
            .map(|(_, text)| text.matches("<style>").count())
            .sum();
        let styles = 2 + usize::from(casino) + in_scripts;
        assert_eq!(doc.matches("<style>").count(), styles, "{id}");
    }
}

#[test]
fn each_bundle_loads_the_shared_files_in_order_before_its_own() {
    for (id, layers, casino) in LAYERS {
        let source = source(id);
        let mut expected = vec!["../shared/base.css".to_owned()];
        expected.extend(casino.then(|| "../shared/casino.css".to_owned()));
        expected.push("style.css".to_owned());
        expected.extend(layers.iter().map(|name| format!("../shared/{name}.js")));
        expected.extend(source.scripts().map(|(path, _)| (*path).to_owned()));
        assert_eq!(source.references(), expected, "{id}");
        assert_eq!(source.files.last().unwrap().0, "main.js", "{id}");
    }
}

#[test]
fn every_file_in_ui_is_one_some_bundle_loads() {
    let mut loaded = BTreeSet::new();
    for source in &SOURCES {
        let id = source.activity_id;
        loaded.insert(format!("{id}/index.html"));
        for path in source.references() {
            assert!(!source.file(path).is_empty(), "{id} loads {path}");
            loaded.insert(match path.strip_prefix("../") {
                Some(shared) => shared.to_owned(),
                None => format!("{id}/{path}"),
            });
        }
    }
    let on_disk: BTreeSet<_> = files_under(&crate_dir().join("ui")).into_keys().collect();
    assert_eq!(loaded, on_disk);
}

#[test]
fn a_bundle_has_the_capability_of_what_its_scripts_ask_for_and_no_other() {
    for source in &SOURCES {
        let id = source.activity_id;
        let loads = |path: &str| source.references().contains(&path);
        let calls = |call: &str| source.scripts().any(|(_, text)| text.contains(call));
        let used: Vec<_> = [
            (Capability::Player, loads("../shared/player.js")),
            (Capability::Export, calls("bridge.exportImage(")),
            // The shared cards' effects ask for sounds too.
            (
                Capability::Sound,
                calls("bridge.sound(") || calls(".effects("),
            ),
        ]
        .into_iter()
        .filter_map(|(capability, used)| used.then_some(capability))
        .collect();
        assert_eq!(source.capabilities, used, "{id}");
    }
}

/// The names after each `prefix` in `text`, of the characters a CSS variable's name has here.
fn names_after<'a>(text: &'a str, prefix: &'a str) -> impl Iterator<Item = &'a str> {
    text.match_indices(prefix).filter_map(move |(at, _)| {
        let rest = &text[at + prefix.len()..];
        let end = rest
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
            .unwrap_or(rest.len());
        rest[..end].starts_with("--").then(|| &rest[..end])
    })
}

/// Variables a bundle sets for itself: every name set in a stylesheet or named in a script.
fn sets(css: &str, scripts: &[&'static str], name: &str) -> bool {
    let set_in_css = css.match_indices(name).any(|(at, _)| {
        let starts = !css[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '-');
        starts && css[at + name.len()..].trim_start().starts_with(':')
    });
    set_in_css
        || ['\'', '"', '`']
            .into_iter()
            .any(|quote| scripts.iter().any(|js| js.contains(&format!("{quote}{name}{quote}"))))
        // As an inline style in markup a script writes.
        || scripts.iter().any(|js| js.contains(&format!("{name}:")))
}

#[test]
fn the_variables_the_bundles_read_are_the_themes_and_ones_they_set() {
    let files = || SHARED.iter().chain(SOURCES.iter().flat_map(|s| s.files));
    let of = |extension: &'static str| {
        let files = files().filter(move |(path, _)| path.ends_with(extension));
        files.map(|(_, text)| *text).collect::<Vec<_>>()
    };
    let (css, scripts) = (of(".css").join("\n"), of(".js"));
    let read: BTreeSet<_> = names_after(&css, "var(").collect();
    let theme: BTreeSet<_> = THEME_VARS.into_iter().collect();
    let not_theirs: BTreeSet<_> = read
        .into_iter()
        .filter(|name| !sets(&css, &scripts, name))
        .collect();
    // Two are read and set by nobody: the first with a fallback, the second a size in Watch
    // Together that is then the inherited one.
    let unset = BTreeSet::from(["--cloth-radius", "--screen-h"]);
    assert_eq!(not_theirs, &theme | &unset);
}

#[test]
fn a_bundle_that_prefixes_its_own_variables_sets_each_one_it_reads() {
    for (id, prefix) in [
        ("whiteboard", "--wb-"),
        ("lucky_seven", "--l7-"),
        ("uno", "--uno-"),
        ("codewords", "--cw-"),
    ] {
        let source = source(id);
        let css = source.file("style.css");
        let reads: BTreeSet<_> = names_after(css, "var(")
            .filter(|name| name.starts_with(prefix))
            .collect();
        assert!(!reads.is_empty(), "{id}");
        for name in reads {
            let in_css = css
                .match_indices(name)
                .any(|(at, _)| css[at + name.len()..].trim_start().starts_with(':'));
            let quoted = format!("'{name}'");
            let in_scripts = source.scripts().any(|(_, js)| js.contains(&quoted));
            assert!(in_css || in_scripts, "{id} reads {name}, set nowhere");
        }
    }
}

#[test]
fn the_electron_client_defines_every_theme_variable() {
    let Some(electron) = electron_dir() else {
        return;
    };
    let css = ["themes.css", "base.css"]
        .map(|name| fs::read_to_string(electron.join("styles").join(name)).unwrap())
        .concat();
    for name in THEME_VARS {
        assert!(css.contains(&format!("{name}:")), "{name}");
    }
}

#[test]
fn the_bundles_are_the_electron_clients_byte_for_byte() {
    let Some(electron) = electron_dir() else {
        return;
    };
    let mut theirs = files_under(&electron.join("activities/ui"));
    // How Vite finds the files; the table in this crate takes its place.
    theirs.remove("index.js").unwrap();
    let ours = files_under(&crate_dir().join("ui"));
    let names = |files: &std::collections::BTreeMap<String, Vec<u8>>| -> Vec<String> {
        files.keys().cloned().collect()
    };
    assert_eq!(names(&ours), names(&theirs));
    for (path, text) in &ours {
        assert!(text == &theirs[path], "{path} is not the same");
    }
}
