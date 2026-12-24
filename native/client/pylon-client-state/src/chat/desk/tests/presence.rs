use pylon_call_api::Presence;

use super::super::*;

#[test]
fn our_own_offline_reads_as_invisible() {
    assert_eq!(status_label(Presence::Online, true), "Online");
    assert_eq!(status_label(Presence::Away, false), "Away");
    assert_eq!(
        status_label(Presence::DoNotDisturb, false),
        "Do Not Disturb"
    );
    assert_eq!(status_label(Presence::Offline, true), "Invisible");
    assert_eq!(status_label(Presence::Offline, false), "Offline");
}

#[test]
fn a_status_message_is_trimmed_not_blank_and_at_most_128_code_points() {
    fn check(text: &str) -> Result<Option<String>, String> {
        check_status_message(Some(text), None)
    }
    assert_eq!(check("  at lunch  "), Ok(Some("at lunch".to_owned())));
    assert_eq!(
        check("   "),
        Err("Status message cannot be blank".to_owned())
    );
    assert_eq!(STATUS_MESSAGE_MAX, 128);
    assert!(check(&"😀".repeat(128)).is_ok());
    assert_eq!(
        check(&"😀".repeat(129)),
        Err("Status message is limited to 128 characters".to_owned())
    );
    assert_eq!(check_status_message(None, None), Ok(None));
    assert_eq!(
        check_status_message(Some("abcd"), Some(3)),
        Err("Status message is limited to 3 characters".to_owned())
    );
}
