use std::sync::Arc;

use pylon_chat_api::{
    AuthReadyKind, ChatCommand, ChatEvent, PendingUpload, Secret, Snowflake, UploadSource,
};

const HIDDEN: &str = "hunter2-hunter2";
const ALSO_HIDDEN: &str = "ABCD-EFGH-JKLM";

fn secret(text: &str) -> Secret {
    Secret::new(text.to_owned())
}

fn assert_hides(debug: String, redacted: usize) {
    assert!(!debug.contains(HIDDEN), "{debug}");
    assert!(!debug.contains(ALSO_HIDDEN), "{debug}");
    assert_eq!(debug.matches("<redacted>").count(), redacted, "{debug}");
}

#[test]
fn a_secret_gives_its_text_only_when_asked() {
    let password = secret(HIDDEN);
    assert_eq!(password.expose(), HIDDEN);
    assert_eq!(format!("{password:?}"), "<redacted>");
    assert_eq!(format!("{password:#?}"), "<redacted>");
}

#[test]
fn no_command_that_holds_a_secret_prints_it() {
    let register = ChatCommand::Register {
        req_id: 1,
        host: "pylon.example".into(),
        username: "mia".into(),
        password: secret(HIDDEN),
        invite: None,
    };
    let recover = ChatCommand::RecoverPassword {
        req_id: 2,
        host: "pylon.example".into(),
        username: "mia".into(),
        code: secret(ALSO_HIDDEN),
        new_password: secret(HIDDEN),
    };
    let change = ChatCommand::ChangePassword {
        req_id: 3,
        current_password: secret(ALSO_HIDDEN),
        new_password: secret(HIDDEN),
    };
    for (command, secrets) in [(register, 1), (recover, 2), (change, 2)] {
        assert_hides(format!("{command:?}"), secrets);
        assert_hides(format!("{command:#?}"), secrets);
    }
}

#[test]
fn the_event_that_holds_a_token_does_not_print_it() {
    let ready = ChatEvent::AccountAuthReady {
        req_id: 1,
        host: "pylon.example".into(),
        username: "mia".into(),
        refresh_token: secret(HIDDEN),
        kind: AuthReadyKind::Registered,
    };
    assert_hides(format!("{ready:?}"), 1);
    assert_hides(format!("{ready:#?}"), 1);
}

#[test]
fn a_send_prints_the_size_of_a_pasted_file_and_not_its_bytes() {
    let send = ChatCommand::SendMessage {
        req_id: 1,
        channel: Snowflake::from(2),
        content: String::new(),
        reply_to: None,
        attachments: vec![PendingUpload {
            source: UploadSource::Bytes(Arc::from([171u8; 300])),
            filename: "pasted-image-1.png".into(),
            content_type: "image/png".into(),
            size: 300,
            description: String::new(),
            public: false,
        }],
    };
    let debug = format!("{send:?}");
    assert!(debug.contains("Bytes(300 bytes)"), "{debug}");
    assert!(!debug.contains("171"), "{debug}");
}
