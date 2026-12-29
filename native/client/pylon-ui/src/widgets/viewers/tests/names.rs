use super::super::names::{middle_ellipsis, size_text};

/// Cuts to `letters` characters.
fn cut(name: &str, letters: usize) -> String {
    middle_ellipsis(name, |text| text.chars().count() <= letters)
}

#[test]
fn a_long_name_is_cut_before_its_extension() {
    assert_eq!(cut("holiday-in-the-mountains.jpeg", 14), "holiday-….jpeg");
    assert_eq!(cut("archive.tar.gz", 8), "arch….gz");
    assert_eq!(cut("short.txt", 9), "short.txt");
}

#[test]
fn a_long_name_without_an_extension_loses_its_end() {
    assert_eq!(cut("Makefile-of-the-old-build", 10), "Makefile-…");
    // Hidden files and trailing dots have none.
    assert_eq!(cut(".environment", 6), ".envi…");
    assert_eq!(cut("notes-of-today.", 6), "notes…");
}

#[test]
fn letters_of_any_script_are_cut_whole() {
    assert_eq!(cut("übergrößenträger.pdf", 10), "überg….pdf");
    assert_eq!(cut("写真の長い名前です.png", 8), "写真の….png");
    // An accent of its own stays with its letter, and a joined emoji in one piece.
    assert_eq!(cut("re\u{301}sume\u{301}.txt", 8), "re\u{301}….txt");
    assert_eq!(cut("a👩\u{200d}💻bc.txt", 7), "a….txt");
    assert_eq!(cut("a👩\u{200d}💻bc.txt", 9), "a👩\u{200d}💻….txt");
}

#[test]
fn an_extension_is_kept_where_nothing_else_fits() {
    assert_eq!(cut("picture.jpeg", 2), "….jpeg");
    assert_eq!(cut("x", 0), "…");
}

#[test]
fn sizes_read_as_in_the_rest_of_the_program() {
    for (bytes, text) in [
        (0, "0 B"),
        (1023, "1023 B"),
        (1024, "1.0 KB"),
        (1536, "1.5 KB"),
        (100 * 1024, "100 KB"),
        (1024 * 1024 - 1, "1024 KB"),
        (1024 * 1024, "1.0 MB"),
        (25 * 1024 * 1024 + 300 * 1024, "25.3 MB"),
        (3 * 1024 * 1024 * 1024, "3.0 GB"),
        (2048 * 1024 * 1024 * 1024, "2048 GB"),
    ] {
        assert_eq!(size_text(bytes), text);
    }
}

#[test]
fn a_cut_leaves_no_half_of_a_flag_or_of_a_keycap() {
    // The flag is two characters and the keycap three: a cut falls before or after all of them.
    assert_eq!(cut("a🇩🇪bc.txt", 7), "a….txt");
    assert_eq!(cut("a🇩🇪bc.txt", 8), "a🇩🇪….txt");
    assert_eq!(cut("a3\u{fe0f}\u{20e3}bc.txt", 8), "a….txt");
    assert_eq!(
        cut("a3\u{fe0f}\u{20e3}bc.txt", 9),
        "a3\u{fe0f}\u{20e3}….txt"
    );
}
