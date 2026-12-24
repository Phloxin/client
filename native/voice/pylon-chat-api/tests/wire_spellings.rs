use std::fmt::Debug;

use pylon_chat_api::{FileFilter, MessageKind, PresenceKind, RegistrationMode, ServerLimits};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{from_value, json, to_value};

fn assert_round_trips<T>(spellings: &[(T, &str)])
where
    T: Copy + Debug + PartialEq + Serialize + DeserializeOwned,
{
    for (value, spelling) in spellings {
        assert_eq!(to_value(value).unwrap(), json!(spelling));
        assert_eq!(from_value::<T>(json!(spelling)).unwrap(), *value);
    }
}

/// The spellings of the server's own `MessageKind`.
#[test]
fn message_kinds_round_trip_the_servers_spellings() {
    assert_round_trips(&[
        (MessageKind::Default, "default"),
        (MessageKind::Poke, "poke"),
        (MessageKind::CallStarted, "call_started"),
        (MessageKind::CallEnded, "call_ended"),
        (MessageKind::Activity, "activity"),
        (MessageKind::Interactable, "interactable"),
    ]);
}

#[test]
fn a_message_kind_this_client_does_not_know_is_unknown_and_not_an_error() {
    for spelling in ["call_missed", "", "Default", "sticker"] {
        assert_eq!(
            from_value::<MessageKind>(json!(spelling)).unwrap(),
            MessageKind::Unknown,
            "{spelling}"
        );
    }
}

/// The spellings the server's op 6 takes.
#[test]
fn presence_kinds_round_trip_the_servers_spellings() {
    assert_round_trips(&[
        (PresenceKind::Online, "online"),
        (PresenceKind::Away, "away"),
        (PresenceKind::DoNotDisturb, "do_not_disturb"),
        (PresenceKind::Offline, "offline"),
    ]);
}

#[test]
fn registration_modes_round_trip_the_servers_spellings_and_an_unknown_one_reads_as_open() {
    assert_round_trips(&[
        (RegistrationMode::Open, "open"),
        (RegistrationMode::Invite, "invite"),
    ]);
    assert_eq!(
        from_value::<RegistrationMode>(json!("by_mail")).unwrap(),
        RegistrationMode::Open
    );
}

/// The values the server takes as the `type` of a channel's file list; every other is refused.
#[test]
fn file_filters_round_trip_the_servers_spellings_and_all_files_has_none() {
    assert_round_trips(&[
        (FileFilter::Images, "image"),
        (FileFilter::Videos, "video"),
        (FileFilter::Audio, "audio"),
        (FileFilter::Text, "text"),
        (FileFilter::Other, "other"),
    ]);
    assert!(to_value(FileFilter::All).is_err());
}

/// The whole `limits` object of the server's `GET /server`.
#[test]
fn server_limits_read_the_servers_object_and_leave_out_what_is_missing() {
    let limits: ServerLimits = from_value(json!({
        "message_content_chars": 16_384,
        "attachments_per_message": 10,
        "attachment_bytes": 524_288_000,
        "message_upload_bytes": 524_288_000,
        "attachment_filename_chars": 256,
        "attachment_description_chars": 512,
        "embeds_per_message": 10,
        "image_bytes": 5_242_880,
        "channel_name_chars": 100,
        "channel_description_chars": 1024,
        "status_message_chars": 128,
        "about_chars": 500,
        "poll_question_chars": 300,
        "poll_answer_chars": 100,
        "poll_min_answers": 2,
        "poll_max_answers": 20,
        "poll_min_duration_ms": 60_000,
        "poll_max_duration_ms": 2_592_000_000u64
    }))
    .unwrap();
    assert_eq!(
        limits,
        ServerLimits {
            message_content_chars: Some(16_384),
            attachment_bytes: Some(524_288_000),
            attachments_per_message: Some(10),
            message_upload_bytes: Some(524_288_000),
            attachment_filename_chars: Some(256),
            attachment_description_chars: Some(512),
            image_bytes: Some(5_242_880),
            status_message_chars: Some(128),
            about_chars: Some(500),
            poll_question_chars: Some(300),
            poll_answer_chars: Some(100),
            poll_min_answers: Some(2),
            poll_max_answers: Some(20),
            poll_min_duration_ms: Some(60_000),
            poll_max_duration_ms: Some(2_592_000_000),
            channel_name_chars: Some(100),
            channel_description_chars: Some(1024),
        }
    );
    assert_eq!(
        from_value::<ServerLimits>(json!({})).unwrap(),
        ServerLimits::default()
    );
}
