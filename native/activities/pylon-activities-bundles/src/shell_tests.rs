use std::{fs, path::Path, process::Command};

use super::*;
use crate::test_files::{crate_dir, electron_dir, files_under, skipped};

const VIDEO: &str = "M7lc1UVf-VE";

fn theme(background: &str) -> ThemeVars {
    ThemeVars([("--color-background-soft".to_owned(), background.to_owned())].into())
}

#[test]
fn there_is_a_page_for_every_bundle_and_every_video_id_and_for_nothing_else() {
    for id in ["tic_tac_toe", "connect4", "chess", "uno", "blackjack"]
        .into_iter()
        .chain([
            "poker",
            "lucky_seven",
            "codewords",
            "whiteboard",
            "watch_together",
        ])
    {
        assert!(activity_shell(id, &theme(""), PlayerChoice::default()).is_some());
    }
    assert_eq!(
        activity_shell("go", &theme(""), PlayerChoice::default()),
        None
    );
    assert!(youtube_shell(VIDEO).is_some());
    for bad in ["", "M7lc1UVf-V", "M7lc1UVf\"VE"] {
        assert_eq!(youtube_shell(bad), None);
    }
}

#[test]
fn nothing_a_page_starts_with_can_end_its_element() {
    let hostile = "</script><script>alert(1)</script><!--";
    let page = activity_shell("whiteboard", &theme(hostile), PlayerChoice::default()).unwrap();
    // Those of the page's own markup.
    assert_eq!(page.matches("</script").count(), 2);
    assert!(!page.contains("alert(1)</script"));
}

#[test]
fn each_page_has_every_script_it_imports_each_after_the_ones_it_needs() {
    for scripts in [ACTIVITY_SCRIPTS.as_slice(), &VIDEO_SCRIPTS] {
        let mut before: Vec<&str> = Vec::new();
        for (name, text) in scripts {
            for (_, rest) in text
                .match_indices(" from './")
                .map(|(at, m)| text.split_at(at + m.len()))
            {
                let imported = rest.split_once('\'').unwrap().0;
                assert!(before.contains(&imported), "{name} imports {imported}");
            }
            before.push(name);
        }
    }
}

#[test]
fn every_file_in_shell_is_part_of_a_page_or_its_description() {
    let mut known: Vec<&str> = ACTIVITY_SCRIPTS
        .iter()
        .chain(&VIDEO_SCRIPTS)
        .map(|(name, _)| *name)
        .chain(["activity.html", "video.html", "PROTOCOL.md"])
        .collect();
    known.sort();
    known.dedup();
    let on_disk: Vec<_> = files_under(&crate_dir().join("shell"))
        .into_keys()
        .collect();
    assert_eq!(on_disk, known);
}

/// The pages run in node over stand-ins for the browser: the scripts hold together as the one
/// module they are joined into.
#[test]
fn the_pages_run_as_one_module_each() {
    if Command::new("node").arg("--version").output().is_err() {
        skipped("there is no node here to run the pages in");
        return;
    }
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("js-tests");
    let out = std::env::temp_dir().join(format!("pylon-shell-pages-{}", std::process::id()));
    fs::create_dir_all(&out).unwrap();
    let choice = PlayerChoice {
        volume: 200,
        muted: true,
        captions: true,
    };
    for id in ["chess", "watch_together"] {
        let page = activity_shell(id, &theme("a \"<b>\" </script>"), choice).unwrap();
        fs::write(out.join(format!("{id}.html")), page).unwrap();
        fs::write(out.join(format!("{id}.srcdoc")), bundle(id).unwrap().srcdoc).unwrap();
    }
    fs::write(out.join("video.html"), youtube_shell(VIDEO).unwrap()).unwrap();
    let ran = Command::new("node")
        .arg(folder.join("documents.mjs"))
        .arg(&out)
        .output()
        .unwrap();
    fs::remove_dir_all(&out).unwrap();
    let errors = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{errors}");
}

#[test]
fn the_embeds_script_is_the_electron_clients_byte_for_byte() {
    let Some(electron) = electron_dir() else {
        return;
    };
    let theirs = fs::read(electron.join("lib/activities/youtube.js")).unwrap();
    assert!(theirs == include_bytes!("../shell/youtube.js"));
}
