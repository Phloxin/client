use pylon_chat_api::{AttachmentKind, ServerLimits, UploadSource};

use super::super::*;

const MB: u64 = 1024 * 1024;
const MAX_ATTACHMENT_BYTES: u64 = 25 * MB;
const MAX_MESSAGE_UPLOAD_BYTES: u64 = 100 * MB;
const MAX_ATTACHMENTS_PER_MESSAGE: usize = 10;
const MAX_FILENAME_CHARS: usize = 256;
const MAX_DESCRIPTION_CHARS: usize = 512;

fn limits() -> ServerLimits {
    ServerLimits {
        attachment_bytes: Some(MAX_ATTACHMENT_BYTES),
        message_upload_bytes: Some(MAX_MESSAGE_UPLOAD_BYTES),
        attachments_per_message: Some(MAX_ATTACHMENTS_PER_MESSAGE),
        attachment_filename_chars: Some(MAX_FILENAME_CHARS),
        attachment_description_chars: Some(MAX_DESCRIPTION_CHARS),
        ..ServerLimits::default()
    }
}

fn file(name: &str, size: u64) -> NewFile {
    NewFile {
        source: UploadSource::Path(name.into()),
        name: name.to_owned(),
        content_type: "application/octet-stream".to_owned(),
        size,
    }
}

fn pending(sizes: &[u64]) -> Vec<PendingFile> {
    sizes
        .iter()
        .enumerate()
        .map(|(i, &size)| PendingFile {
            id: i as u64 + 1,
            source: UploadSource::Path(format!("p{i}").into()),
            name: format!("p{i}"),
            content_type: String::new(),
            size,
            description: String::new(),
            public: false,
        })
        .collect()
}

fn fit(held: &[PendingFile], files: Vec<NewFile>) -> Fit {
    fit_attachments(Some(&limits()), held, files).unwrap()
}

#[test]
fn format_bytes_picks_a_readable_unit() {
    assert_eq!(format_bytes(512), "512 B");
    assert_eq!(format_bytes(1536), "1.5 KB");
    assert_eq!(format_bytes(25 * MB), "25.0 MB");
    assert_eq!(format_bytes(1519 * MB / 10), "152 MB");
    assert_eq!(format_bytes(None), "");
}

#[test]
fn a_size_at_the_edge_of_a_unit_or_a_rounding() {
    assert_eq!(format_bytes(1023), "1023 B");
    assert_eq!(format_bytes(1024), "1.0 KB");
    // A half goes up.
    assert_eq!(format_bytes(1280), "1.3 KB");
    assert_eq!(format_bytes(100 * 1024), "100 KB");
    assert_eq!(format_bytes(MB - 1), "1024 KB");
    assert_eq!(format_bytes(MB), "1.0 MB");
    assert_eq!(format_bytes(3 * 1024 * MB), "3.0 GB");
    assert_eq!(format_bytes(5000 * 1024 * MB), "5000 GB");
}

#[test]
fn a_file_over_the_per_file_limit_is_rejected() {
    let fit = fit(&[], vec![file("archive.zip", 1519 * MB / 10)]);
    assert!(fit.accepted.is_empty());
    assert_eq!(fit.rejected.len(), 1);
    assert_eq!(
        fit.rejected[0].reason,
        "archive.zip is 152 MB; files can be at most 25.0 MB."
    );
}

#[test]
fn a_file_exactly_at_the_per_file_limit_is_accepted() {
    let edge = file("edge.bin", MAX_ATTACHMENT_BYTES);
    assert_eq!(fit(&[], vec![edge.clone()]).accepted, [edge]);
    let over = fit(&[], vec![file("over.bin", MAX_ATTACHMENT_BYTES + 1)]);
    assert!(over.accepted.is_empty());
}

#[test]
fn pending_attachments_count_toward_the_message_total() {
    assert_eq!(4 * MAX_ATTACHMENT_BYTES, MAX_MESSAGE_UPLOAD_BYTES);
    let fit = fit(
        &pending(&[MAX_ATTACHMENT_BYTES; 4]),
        vec![file("one-more", 1)],
    );
    assert!(fit.accepted.is_empty());
    assert_eq!(
        fit.rejected[0].reason,
        "one-more would take this message past the 100 MB upload limit."
    );
}

#[test]
fn the_file_count_is_capped_and_what_fits_is_kept() {
    let held = pending(&[1; MAX_ATTACHMENTS_PER_MESSAGE - 1]);
    let fit = fit(&held, vec![file("a", 1), file("b", 1)]);
    let names: Vec<_> = fit.accepted.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["a"]);
    assert_eq!(fit.rejected[0].file.name, "b");
    assert_eq!(
        fit.rejected[0].reason,
        "A message can carry at most 10 files."
    );
}

#[test]
fn markdown_and_text_are_recognised_by_extension_or_type() {
    use PreviewKind::{Markdown, Text};
    assert_eq!(
        preview_kind("README.md", "application/octet-stream"),
        Some(Markdown)
    );
    assert_eq!(
        preview_kind("notes", "text/markdown; charset=utf-8"),
        Some(Markdown)
    );
    assert_eq!(preview_kind("notes.TXT", ""), Some(Text));
    assert_eq!(
        preview_kind("main.rs", "application/octet-stream"),
        Some(Text)
    );
    assert_eq!(preview_kind("data", "application/json"), Some(Text));
    assert_eq!(preview_kind("archive.zip", "application/zip"), None);
    assert_eq!(preview_kind("photo.png", "image/png"), None);
}

#[test]
fn only_the_last_extension_is_split_off() {
    assert_eq!(split_file_name("a.tar.gz"), ("a.tar", ".gz"));
    assert_eq!(split_file_name("photo.png"), ("photo", ".png"));
}

#[test]
fn a_hidden_file_is_all_name() {
    assert_eq!(split_file_name(".env"), (".env", ""));
}

#[test]
fn there_is_no_extension_without_a_dot_or_after_a_trailing_dot() {
    assert_eq!(split_file_name("noext"), ("noext", ""));
    assert_eq!(split_file_name("trailing."), ("trailing.", ""));
}

/// Each emoji is one character to the server.
fn emoji_name(chars: usize) -> String {
    "😀".repeat(chars - 4) + ".png"
}

fn name_error(name: &str) -> Option<String> {
    check_attachment_name(Some(&limits()), name).err()
}

#[test]
fn a_name_exactly_at_the_limit_counted_in_characters_is_accepted() {
    let name = emoji_name(MAX_FILENAME_CHARS);
    assert!(name.len() > MAX_FILENAME_CHARS);
    assert_eq!(name_error(&name), None);
}

#[test]
fn a_name_one_character_past_the_limit_is_rejected() {
    assert_eq!(
        name_error(&emoji_name(MAX_FILENAME_CHARS + 1)).as_deref(),
        Some("The name can be at most 256 characters.")
    );
}

#[test]
fn a_name_is_trimmed_before_checking() {
    let padded = format!("  {}  ", emoji_name(MAX_FILENAME_CHARS));
    assert_eq!(name_error(&padded), None);
    assert_eq!(name_error("   ").as_deref(), Some("The file needs a name."));
    assert_eq!(name_error("").as_deref(), Some("The file needs a name."));
}

#[test]
fn a_description_may_be_empty_and_is_capped_in_characters() {
    let error = |text: &str| check_attachment_description(Some(&limits()), text).err();
    assert_eq!(error(""), None);
    assert_eq!(error(&"é".repeat(MAX_DESCRIPTION_CHARS)), None);
    assert_eq!(error(&"😀".repeat(MAX_DESCRIPTION_CHARS)), None);
    assert_eq!(
        error(&"😀".repeat(MAX_DESCRIPTION_CHARS + 1)).as_deref(),
        Some("The description can be at most 512 characters.")
    );
}

#[test]
fn the_name_and_description_checks_need_server_limits() {
    let not_connected = |error: String| assert!(error.contains("not connected"), "{error}");
    not_connected(check_attachment_name(None, "a.png").unwrap_err());
    not_connected(check_attachment_description(None, "").unwrap_err());
    not_connected(attachment_usage(None, &[]).unwrap_err());
    not_connected(fit_attachments(None, &[], vec![file("a", 1)]).unwrap_err());
}

#[test]
fn usage_totals_the_pending_files_against_the_message_limits() {
    let usage = |sizes: &[u64]| attachment_usage(Some(&limits()), &pending(sizes)).unwrap();
    assert_eq!(
        usage(&[3 * MB, 1024, 0]),
        Usage {
            count: 3,
            max_count: Some(MAX_ATTACHMENTS_PER_MESSAGE),
            bytes: 3 * MB + 1024,
            max_bytes: Some(MAX_MESSAGE_UPLOAD_BYTES),
        }
    );
    assert_eq!(
        usage(&[]),
        Usage {
            count: 0,
            max_count: Some(MAX_ATTACHMENTS_PER_MESSAGE),
            bytes: 0,
            max_bytes: Some(MAX_MESSAGE_UPLOAD_BYTES),
        }
    );
}

fn moved(entries: &[&'static str], id: &str, to: isize) -> Option<Vec<&'static str>> {
    move_attachment(entries, entries.iter().position(|&e| e == id), to)
}

#[test]
fn moving_an_entry_to_where_it_is_changes_nothing() {
    assert_eq!(moved(&["a", "b", "c"], "b", 1), None);
}

#[test]
fn an_entry_moves_to_either_end() {
    let entries = ["a", "b", "c"];
    assert_eq!(moved(&entries, "b", 0).unwrap(), ["b", "a", "c"]);
    assert_eq!(moved(&entries, "a", 2).unwrap(), ["b", "c", "a"]);
    assert_eq!(moved(&entries, "c", 0).unwrap(), ["c", "a", "b"]);
    assert_eq!(entries, ["a", "b", "c"]);
}

#[test]
fn an_index_past_either_end_is_held_to_it() {
    let entries = ["a", "b", "c"];
    assert_eq!(moved(&entries, "a", 9).unwrap(), ["b", "c", "a"]);
    assert_eq!(moved(&entries, "c", -1).unwrap(), ["c", "a", "b"]);
    assert_eq!(moved(&entries, "c", 9), None);
}

#[test]
fn moving_an_unknown_entry_changes_nothing() {
    assert_eq!(moved(&["a", "b"], "zzz", 0), None);
}

#[test]
fn a_server_that_names_no_limit_has_it_unchecked() {
    let none = ServerLimits::default();
    let many = (0..20).map(|_| file("big", 900 * MB)).collect();
    let fit = fit_attachments(Some(&none), &[], many).unwrap();
    assert_eq!(fit.accepted.len(), 20);
    assert_eq!(
        check_attachment_name(Some(&none), &"n".repeat(1000)),
        Ok(())
    );
}

#[test]
fn a_refused_file_is_told_of_once_or_counted() {
    let mut files = PendingFiles::default();
    let limits = limits();
    let big = |name: &str| file(name, MAX_ATTACHMENT_BYTES + 1);
    assert_eq!(files.add(Some(&limits), vec![file("ok", 1)]), Ok(None));
    assert_eq!(
        files.add(Some(&limits), vec![big("a")]).unwrap().unwrap(),
        "Couldn't attach file: a is 25.0 MB; files can be at most 25.0 MB."
    );
    let both = files
        .add(Some(&limits), vec![big("a"), file("two", 1), big("b")])
        .unwrap()
        .unwrap();
    assert!(
        both.starts_with("2 files weren't attached. a is "),
        "{both}"
    );
    assert_eq!(files.files().len(), 2);
}

fn three() -> PendingFiles {
    let mut files = PendingFiles::default();
    files
        .add(
            Some(&limits()),
            vec![file("a", 1), file("b", 2), file("c", 3)],
        )
        .unwrap();
    files
}

fn names(files: &PendingFiles) -> Vec<&str> {
    files.files().iter().map(|f| f.name.as_str()).collect()
}

#[test]
fn removing_a_file_gives_the_focus_to_the_next_else_the_previous_else_none() {
    let mut files = three();
    let [a, b, c] = [0, 1, 2].map(|i| files.files()[i].id);
    assert_eq!(files.remove(b), Some(c));
    assert_eq!(files.remove(c), Some(a));
    assert_eq!(files.remove(a), None);
    assert!(files.is_empty());
}

#[test]
fn the_order_of_the_list_is_the_order_of_the_upload() {
    let mut files = three();
    let c = files.files()[2].id;
    assert!(files.move_to(c, 0));
    assert!(!files.move_to(c, -1));
    let uploads = files.take_uploads();
    let sent: Vec<_> = uploads.iter().map(|u| u.filename.as_str()).collect();
    assert_eq!(sent, ["c", "a", "b"]);
    assert!(files.is_empty());
}

#[test]
fn a_new_file_is_private_and_the_dialog_saves_its_trimmed_name_or_nothing() {
    let mut files = three();
    let a = files.files()[0].id;
    assert!(!files.get(a).unwrap().public);
    let limits = limits();
    let long = "d".repeat(MAX_DESCRIPTION_CHARS + 1);
    assert!(files.edit(Some(&limits), a, "new", &long, true).is_err());
    assert!(files.edit(Some(&limits), a, "  ", "", true).is_err());
    assert_eq!(names(&files), ["a", "b", "c"]);
    assert!(!files.get(a).unwrap().public);
    files.edit(Some(&limits), a, " new ", "alt", true).unwrap();
    let edited = files.get(a).unwrap();
    assert_eq!(
        (
            edited.name.as_str(),
            edited.description.as_str(),
            edited.public
        ),
        ("new", "alt", true)
    );
}

#[test]
fn a_long_name_is_cut_in_the_middle_with_its_extension_whole() {
    let within = |max: usize| move |text: &str| text.chars().count() <= max;
    assert_eq!(fit_name("photo.png", within(9)), "photo.png");
    assert_eq!(fit_name("long-file-name.png", within(12)), "long-fi….png");
    assert_eq!(fit_name("ééééé😀😀.md", within(7)), "ééé….md");
    assert_eq!(fit_name("noextension", within(4)), "noe…");
    // Not even the extension fits: all of the base goes.
    assert_eq!(fit_name("abc.png", within(2)), "….png");
}

#[test]
fn a_cut_name_keeps_a_flag_a_family_and_a_keycap_whole_or_leaves_it_out() {
    let within = |max: usize| move |text: &str| text.chars().count() <= max;
    // The family is seven characters, the flag two and the keycap three.
    assert_eq!(fit_name("ab👨‍👩‍👧‍👦.txt", within(10)), "ab….txt");
    assert_eq!(fit_name("ab👨‍👩‍👧‍👦cd.txt", within(14)), "ab👨‍👩‍👧‍👦….txt");
    assert_eq!(fit_name("a🇩🇪b.txt", within(7)), "a….txt");
    assert_eq!(fit_name("a3️⃣bc.txt", within(8)), "a….txt");
    // White space before the cut stays.
    assert_eq!(fit_name("ab cd.txt", within(8)), "ab ….txt");
    assert_eq!(
        fit_name("ab\u{a0}\u{3000}cd.txt", within(9)),
        "ab\u{a0}\u{3000}….txt"
    );
}

#[test]
fn a_tile_shows_a_picture_a_film_or_a_glyph_with_the_extension() {
    assert_eq!(composer_kind("image/gif"), AttachmentKind::Image);
    assert_eq!(composer_kind("video/mp4"), AttachmentKind::Video);
    assert_eq!(composer_kind("audio/ogg"), AttachmentKind::File);
    assert_eq!(extension_label("a.torrent").as_deref(), Some("TORR"));
    assert_eq!(extension_label("a.7z").as_deref(), Some("7Z"));
    assert_eq!(extension_label(".env"), None);
    assert_eq!(file_extension("A.TXT"), "txt");
    assert_eq!(file_extension("none"), "");
}

#[test]
fn the_dialog_cuts_a_text_preview_at_64_kib_and_counts_from_80_percent() {
    assert_eq!(TEXT_PREVIEW_BYTES, 65_536);
    assert!(!preview_is_truncated(TEXT_PREVIEW_BYTES));
    assert!(preview_is_truncated(TEXT_PREVIEW_BYTES + 1));
    assert!(!show_description_counter(409, 512));
    assert!(show_description_counter(410, 512));
    assert!(show_description_counter(80, 100));
    assert!(!show_description_counter(79, 100));
}

#[test]
fn a_pasted_picture_is_named_by_the_time_and_its_type() {
    assert_eq!(
        pasted_image_name(1234, "image/webp"),
        "pasted-image-1234.webp"
    );
    assert_eq!(pasted_image_name(1234, ""), "pasted-image-1234.png");
    assert_eq!(LONG_TEXT_NAME, "message.txt");
}
