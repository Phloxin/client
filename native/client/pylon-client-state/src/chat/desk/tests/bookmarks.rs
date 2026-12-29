use pylon_chat_api::Bookmark;

use super::super::*;

fn form(nickname: &str, host: &str, username: &str) -> BookmarkForm {
    BookmarkForm {
        nickname: nickname.to_owned(),
        host: host.to_owned(),
        username: username.to_owned(),
    }
}

fn two() -> Bookmarks {
    let mut saved = Bookmarks::default();
    saved
        .add("a", &form(" Lab ", " lab.example ", " ana "))
        .unwrap();
    saved.add("b", &form("Home", "home.example", "bo")).unwrap();
    saved
}

fn read(bytes: &[u8]) -> BookmarkFile {
    serde_json::from_slice(bytes).unwrap_or_default()
}

#[test]
fn an_added_bookmark_is_trimmed_and_goes_at_the_end() {
    let saved = two();
    assert_eq!(
        saved.list()[0],
        Bookmark {
            id: "a".to_owned(),
            nickname: "Lab".to_owned(),
            host: "lab.example".to_owned(),
            username: "ana".to_owned(),
        }
    );
    assert_eq!(saved.list()[1].id, "b");
}

#[test]
fn nickname_address_and_username_are_required() {
    let mut saved = two();
    let before = saved.clone();
    for bad in [
        form("", "h", "u"),
        form("n", " ", "u"),
        form("n", "h", "\t"),
    ] {
        assert_eq!(saved.add("c", &bad), Err(BOOKMARK_REQUIRED));
        assert_eq!(saved.edit("a", &bad), Err(BOOKMARK_REQUIRED));
    }
    assert_eq!(saved, before);
    assert_eq!(
        BOOKMARK_REQUIRED,
        "Server nickname, address, and username are required."
    );
}

#[test]
fn an_edit_changes_one_where_it_stands_and_a_delete_removes_it() {
    let mut saved = two();
    saved.edit("a", &form("Work", "w.example", "ann")).unwrap();
    assert_eq!(saved.list()[0].nickname, "Work");
    assert_eq!(saved.list()[0].id, "a");
    saved.edit("zz", &form("x", "y", "z")).unwrap();
    assert_eq!(saved.list().len(), 2);
    assert_eq!(saved.delete("a").unwrap().host, "w.example");
    assert_eq!(saved.delete("a"), None);
    assert_eq!(saved.list().len(), 1);
}

#[test]
fn the_connected_one_is_known_until_it_is_deleted_or_left() {
    let mut saved = two();
    assert_eq!(saved.connected(), None);
    saved.set_connected(Some("b"));
    assert_eq!(saved.connected().unwrap().nickname, "Home");
    saved.set_connected(Some("zz"));
    assert_eq!(saved.connected(), None);
    saved.set_connected(Some("b"));
    saved.delete("b");
    assert_eq!(saved.connected(), None);
    saved.set_connected(None);
    assert_eq!(saved.get("a").unwrap().username, "ana");
}

#[test]
fn a_saved_list_reads_back_and_holds_no_password() {
    let file = two().file();
    let bytes = serde_json::to_vec(&file).unwrap();
    assert_eq!(read(&bytes), file);
    assert_eq!(Bookmarks::new(read(&bytes).bookmarks).list(), two().list());
    let text = String::from_utf8(bytes).unwrap();
    assert!(!text.contains("password"), "{text}");
}

#[test]
fn every_start_of_a_saved_list_reads_as_an_empty_one() {
    let bytes = serde_json::to_vec(&two().file()).unwrap();
    for end in 0..bytes.len() {
        assert_eq!(read(&bytes[..end]), BookmarkFile::default(), "{end}");
    }
    for bad in ["[]", "[[]]", "null", "{}", "{\"bookmarks\":5}", "\u{fffd}"] {
        assert_eq!(read(bad.as_bytes()), BookmarkFile::default(), "{bad}");
    }
}

#[test]
fn an_entry_that_cannot_be_used_is_dropped_by_itself() {
    let text =
        r#"{"bookmarks":[5,{"id":"a"},{"id":"b","nickname":"n","host":"h","username":"u"}]}"#;
    let file = read(text.as_bytes());
    assert_eq!(file.bookmarks.len(), 1);
    assert_eq!(file.bookmarks[0].id, "b");
}
