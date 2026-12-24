//! The saved servers, connecting, registering, recovering, the password.

use pylon_call_api::{AccountState, ClientCommand, ClientEvent, EventLink, Secret, SignInError};
use pylon_chat_api::{
    AuthReadyKind, Bookmark, ChatCommand, ChatEvent, NO_SESSION, RegistrationMode, RequestError,
    ServerProbe,
};
use pylon_client_state::chat::desk::{BookmarkFile, BookmarkForm};
use pylon_client_state::servers::{PasswordChange, ServerForm};
use pylon_client_state::{
    Action, Changed, DeskAction, DesktopRequest, FileWrite, Outcome, ServerAction, StoredFiles,
};

use crate::support::*;

fn secret(text: &str) -> Secret {
    Secret::new(text.into())
}

fn form(nickname: &str, username: &str) -> BookmarkForm {
    BookmarkForm {
        nickname: nickname.into(),
        host: HOST.into(),
        username: username.into(),
    }
}

fn with_bookmark() -> Desk {
    Desk::with_files(StoredFiles {
        bookmarks: BookmarkFile {
            bookmarks: vec![Bookmark {
                id: "b1".into(),
                nickname: "Home".into(),
                host: HOST.into(),
                username: "chris".into(),
            }],
        },
        ..StoredFiles::default()
    })
}

fn servers(desk: &mut Desk, action: ServerAction) -> Outcome {
    desk.act(Action::Servers(action))
}

fn sign_ins(out: &Outcome) -> Vec<(String, String, String)> {
    out.commands
        .iter()
        .filter_map(|command| match command {
            ClientCommand::SignIn {
                server,
                user,
                password,
            } => Some((server.clone(), user.clone(), password.expose().to_owned())),
            _ => None,
        })
        .collect()
}

/// What the keyring is told to keep: the bookmark's id and the password.
fn kept(out: &Outcome) -> Vec<(String, String)> {
    out.desktop
        .iter()
        .filter_map(|request| match request {
            DesktopRequest::SavePassword { bookmark, password } => {
                Some((bookmark.id.clone(), password.expose().to_owned()))
            }
            _ => None,
        })
        .collect()
}

fn error(desk: &Desk) -> Option<&str> {
    desk.model.chat.server_dialog.as_ref()?.error.as_deref()
}

/// The number of the last request that needs no session.
fn last_request(out: &Outcome) -> u64 {
    let (epoch, command) = out.chat.last().expect("something was asked");
    assert_eq!(*epoch, NO_SESSION);
    match command {
        ChatCommand::ProbeServer { req_id, .. }
        | ChatCommand::Register { req_id, .. }
        | ChatCommand::RecoverPassword { req_id, .. } => *req_id,
        other => panic!("{other:?}"),
    }
}

fn probed(desk: &mut Desk, req_id: u64, registration: RegistrationMode) {
    let result = Ok(ServerProbe {
        host: HOST.into(),
        name: Some("Pylon HQ".into()),
        registration,
        limits: limits(),
    });
    desk.model.chat_event(
        NO_SESSION,
        ChatEvent::ServerProbed { req_id, result },
        desk.now,
    );
}

#[test]
fn a_click_on_a_bookmark_reads_its_password_and_signs_in() {
    let mut desk = with_bookmark();
    let out = servers(&mut desk, ServerAction::Connect("b1".into()));
    assert!(matches!(&out.desktop[..],
        [DesktopRequest::ReadPassword { bookmark }] if bookmark == "b1"));
    assert!(sign_ins(&out).is_empty());
    let read = |password| ServerAction::PasswordRead {
        bookmark: "b1".into(),
        password,
    };
    let out = servers(&mut desk, read(Some(secret("pw"))));
    assert_eq!(sign_ins(&out), [(HOST.into(), "chris".into(), "pw".into())]);
    desk.connect();
    assert_eq!(desk.model.window_title(), "Pylon HQ | Joined as chris");
    assert_eq!(desk.model.chat.bookmarks.connected().unwrap().id, "b1");
    assert!(
        servers(&mut desk, ServerAction::Connect("b1".into()))
            .desktop
            .is_empty(),
        "connected already"
    );
}

#[test]
fn without_a_keyring_the_password_is_asked_for_and_kept_once_it_let_us_in() {
    let mut desk = with_bookmark();
    servers(&mut desk, ServerAction::Connect("b1".into()));
    servers(
        &mut desk,
        ServerAction::PasswordRead {
            bookmark: "b1".into(),
            password: None,
        },
    );
    assert_eq!(desk.model.chat.ask_password.as_deref(), Some("b1"));
    let typed = |password| ServerAction::PasswordTyped {
        bookmark: "b1".into(),
        password: secret(password),
    };
    let out = servers(&mut desk, typed("wrong"));
    assert_eq!(sign_ins(&out).len(), 1);
    desk.event(ClientEvent::Account(AccountState::SigningIn));
    let out = desk.event(ClientEvent::Account(AccountState::SignedOut(Some(
        SignInError::WrongPassword,
    ))));
    assert!(kept(&out).is_empty());
    assert!(notices(&desk)[0].starts_with("Failed to connect to Home: "));
    assert_eq!(
        desk.model.chat.ask_password.as_deref(),
        Some("b1"),
        "once more"
    );

    servers(&mut desk, typed("right"));
    let out = desk.account(EventLink::Connected);
    assert_eq!(kept(&out), [("b1".to_owned(), "right".to_owned())]);
}

#[test]
fn a_bookmark_goes_at_once_with_its_password() {
    let mut desk = with_bookmark();
    let out = servers(&mut desk, ServerAction::Delete("b1".into()));
    assert!(matches!(&out.desktop[..],
        [DesktopRequest::ForgetPassword { bookmark }] if bookmark == "b1"));
    assert!(matches!(&out.files[..], [FileWrite::Bookmarks(file)] if file.bookmarks.is_empty()));
    assert!(desk.model.ui.confirm.is_none());
    assert!(
        servers(&mut desk, ServerAction::Delete("b1".into()))
            .files
            .is_empty()
    );
}

#[test]
fn saving_a_login_writes_it_and_connects_and_saving_an_edit_only_writes() {
    let mut desk = Desk::signed_out();
    servers(&mut desk, ServerAction::OpenDialog(ServerForm::Login));
    let save = |nickname| ServerAction::SaveLogin {
        form: form(nickname, "chris"),
        password: secret("pw"),
    };
    servers(&mut desk, save(" "));
    assert!(error(&desk).unwrap().contains("required"));
    let out = servers(&mut desk, save("Home"));
    assert!(desk.model.chat.server_dialog.is_none());
    assert_eq!(
        (out.files.len(), sign_ins(&out).len(), kept(&out).len()),
        (1, 1, 1)
    );
    assert_eq!(out.files[0].name(), "bookmarks.json");
    let bookmark = desk.model.chat.bookmarks.list()[0].clone();
    servers(&mut desk, save("Other"));
    assert_ne!(
        desk.model.chat.bookmarks.list()[1].id,
        bookmark.id,
        "in the same instant"
    );

    let open = ServerAction::OpenDialog(ServerForm::Edit(bookmark.id.clone()));
    let out = servers(&mut desk, open.clone());
    assert_eq!(out.chat.len(), 1, "the address is asked about");
    let out = servers(
        &mut desk,
        ServerAction::SaveEdit {
            form: form("Renamed", "chris"),
            password: None,
        },
    );
    assert!(kept(&out).is_empty() && sign_ins(&out).is_empty());
    assert_eq!(desk.model.chat.bookmarks.list()[0].nickname, "Renamed");
    servers(&mut desk, open);
    let out = servers(
        &mut desk,
        ServerAction::SaveEdit {
            form: form("Renamed", "chris"),
            password: Some(secret("new")),
        },
    );
    assert_eq!(kept(&out), [(bookmark.id, "new".to_owned())]);
}

#[test]
fn an_address_is_asked_about_once_and_again_when_it_did_not_respond() {
    let mut desk = Desk::signed_out();
    let out = servers(&mut desk, ServerAction::OpenDialog(ServerForm::Register));
    assert!(out.chat.is_empty(), "there is no address yet");
    let probe = |desk: &mut Desk| servers(desk, ServerAction::Probe(format!(" {HOST} ")));
    let first = last_request(&probe(&mut desk));
    assert!(probe(&mut desk).chat.is_empty(), "asking already");
    desk.model.chat_event(
        NO_SESSION,
        ChatEvent::ServerProbed {
            req_id: first,
            result: Err(RequestError::NoAnswer("no".into())),
        },
        desk.now,
    );
    let answer = |desk: &Desk| {
        let dialog = desk.model.chat.server_dialog.as_ref().unwrap();
        dialog.probe_of(HOST).unwrap().answer.clone()
    };
    assert_eq!(answer(&desk), Some(None));
    let second = last_request(&probe(&mut desk));
    probed(&mut desk, first, RegistrationMode::Open);
    assert_eq!(answer(&desk), None, "a late answer to the first");
    probed(&mut desk, second, RegistrationMode::Invite);
    let dialog = desk.model.chat.server_dialog.as_ref().unwrap();
    assert!(dialog.needs_invite(HOST) && !dialog.needs_invite("other"));
}

fn register(desk: &mut Desk, password: &str, confirm: &str, invite: &str) -> Outcome {
    servers(
        desk,
        ServerAction::Register {
            form: form("Home", "chris"),
            password: secret(password),
            confirm: secret(confirm),
            invite: invite.into(),
        },
    )
}

#[test]
fn registering_checks_the_form_saves_the_account_and_connects_with_its_token() {
    let mut desk = Desk::signed_out();
    let out = desk.act(Action::Desk(DeskAction::StartedAgain {
        invite: Some((Some(HOST.into()), "ABCD2345".into())),
    }));
    assert!(matches!(out.desktop[..], [DesktopRequest::ActivateWindow]));
    let dialog = desk.model.chat.server_dialog.clone().unwrap();
    assert_eq!(dialog.form, ServerForm::Register);
    assert_eq!(
        (dialog.host.as_str(), dialog.invite.as_str()),
        (HOST, "ABCD2345")
    );
    probed(&mut desk, last_request(&out), RegistrationMode::Invite);

    for (password, confirm, invite, wrong) in [
        ("", "", "x", "All fields are required."),
        (
            "short",
            "short",
            "x",
            "Password must be at least 8 characters.",
        ),
        ("long enough", "other", "x", "Passwords do not match."),
        (
            "long enough",
            "long enough",
            " ",
            "This server is invite-only. Enter an invite code or link.",
        ),
    ] {
        assert!(
            register(&mut desk, password, confirm, invite)
                .chat
                .is_empty()
        );
        assert_eq!(error(&desk), Some(wrong));
    }
    let link = format!("pylon://join?host={HOST}&code=abcd-2345");
    let out = register(&mut desk, "long enough", "long enough", &link);
    let req_id = last_request(&out);
    assert!(matches!(&out.chat[0].1,
        ChatCommand::Register { invite: Some(code), .. } if code == "ABCD2345"));
    assert!(
        register(&mut desk, "long enough", "long enough", "x")
            .chat
            .is_empty(),
        "held"
    );

    desk.model.chat_event(
        NO_SESSION,
        ChatEvent::AccountAuthFailed {
            req_id,
            error: refused(409, "username_taken"),
        },
        desk.now,
    );
    assert_eq!(
        error(&desk),
        Some("Username \"chris\" is already taken on this server.")
    );
    let req_id = last_request(&register(&mut desk, "long enough", "long enough", "x"));
    let out = ready(&mut desk, req_id, AuthReadyKind::Registered);
    assert!(matches!(&out.commands[..],
        [ClientCommand::ResumeSession { server, refresh_token, call: None }]
            if server == HOST && refresh_token.expose() == "token"));
    assert_eq!(kept(&out).len(), 1);
    assert_eq!(notices(&desk), ["Registered \"chris\" on Home"]);
    assert!(desk.model.chat.server_dialog.is_none());
    desk.connect();
    assert_eq!(
        desk.model.chat.bookmarks.connected().unwrap().nickname,
        "Home"
    );
}

fn ready(desk: &mut Desk, req_id: u64, kind: AuthReadyKind) -> Outcome {
    desk.model.chat_event(
        NO_SESSION,
        ChatEvent::AccountAuthReady {
            req_id,
            host: HOST.into(),
            username: "chris".into(),
            refresh_token: pylon_chat_api::Secret::new("token".into()),
            kind,
        },
        desk.now,
    )
}

#[test]
fn a_reset_code_sets_the_password_of_the_bookmark_there_is() {
    let mut desk = with_bookmark();
    servers(&mut desk, ServerAction::OpenDialog(ServerForm::Recover));
    let out = servers(
        &mut desk,
        ServerAction::Recover {
            host: HOST.into(),
            username: "chris".into(),
            code: secret(" CODE "),
            password: secret("long enough"),
            confirm: secret("long enough"),
        },
    );
    assert!(matches!(&out.chat[0].1,
        ChatCommand::RecoverPassword { code, .. } if code.expose() == "CODE"));
    let req_id = last_request(&out);
    let out = ready(&mut desk, req_id, AuthReadyKind::Recovered);
    assert_eq!(kept(&out), [("b1".to_owned(), "long enough".to_owned())]);
    assert_eq!(desk.model.chat.bookmarks.list().len(), 1);
    assert_eq!(out.commands.len(), 1);
}

#[test]
fn no_password_of_a_form_is_ever_printed() {
    let mut desk = Desk::signed_out();
    servers(&mut desk, ServerAction::OpenDialog(ServerForm::Register));
    let out = register(&mut desk, "very secret", "very secret", "");
    assert!(!format!("{out:?}").contains("very secret"));
    assert!(!format!("{:?}", desk.model).contains("very secret"));
}

#[test]
fn a_changed_password_is_kept_for_the_bookmark_we_are_connected_with() {
    let mut desk = with_bookmark();
    servers(&mut desk, ServerAction::Connect("b1".into()));
    desk.connect();
    let change = |current: &str, password: &str| ServerAction::ChangePassword {
        current: secret(current),
        password: secret(password),
        confirm: secret(password),
    };
    servers(&mut desk, change("old", "short"));
    assert!(matches!(
        desk.model.chat.password_change,
        PasswordChange::Failed(_)
    ));
    let ask = |desk: &mut Desk| {
        let out = servers(desk, change("old", "long enough"));
        match &asked(desk, &out)[..] {
            [ChatCommand::ChangePassword { req_id, .. }] => *req_id,
            other => panic!("{other:?}"),
        }
    };
    let req_id = ask(&mut desk);
    desk.chat(ChatEvent::PasswordChanged {
        req_id,
        result: Err(refused(400, "invalid_password")),
    });
    assert_eq!(
        desk.model.chat.password_change,
        PasswordChange::Failed("Your current password is incorrect.".into())
    );
    let req_id = ask(&mut desk);
    let out = desk.chat(ChatEvent::PasswordChanged {
        req_id,
        result: Ok(()),
    });
    assert_eq!(kept(&out), [("b1".to_owned(), "long enough".to_owned())]);
    assert!(out.changed.contains(Changed::SETTINGS));
    assert_eq!(desk.model.chat.password_change, PasswordChange::Done);
}

#[test]
fn an_invite_that_comes_while_connected_opens_the_dialog_and_leaves_the_session_alone() {
    let mut desk = Desk::connected();
    desk.act(Action::Desk(DeskAction::StartedAgain {
        invite: Some((Some(HOST.into()), "ABCD2345".into())),
    }));
    let out = register(&mut desk, "long enough", "long enough", "ABCD2345");
    let req_id = last_request(&out);
    let out = ready(&mut desk, req_id, AuthReadyKind::Registered);
    assert!(out.commands.is_empty());
    assert_eq!(desk.model.chat.bookmarks.list().len(), 1);
    desk.act(Action::Escape);
}

#[test]
fn an_invite_whose_code_no_server_gives_is_said_to_be_none_and_opens_nothing() {
    for (code, taken) in [("abcd-2345", Some("ABCD2345")), ("ABC0", None), ("", None)] {
        for connected in [false, true] {
            let mut desk = if connected {
                Desk::connected()
            } else {
                Desk::signed_out()
            };
            desk.act(Action::Desk(DeskAction::StartedAgain {
                invite: Some((Some(HOST.into()), code.into())),
            }));
            let dialog = desk.model.chat.server_dialog.as_ref();
            assert_eq!(dialog.map(|dialog| dialog.invite.as_str()), taken, "{code}");
            let said: Vec<&str> = (desk.model.ui.notices.iter())
                .map(|notice| notice.text.as_str())
                .collect();
            let none = ["That invite is not valid or has expired."];
            assert_eq!(said, if taken.is_some() { &[][..] } else { &none });
        }
    }
}

/// What was last saved of whom we are signed in as.
fn saved_account(out: &Outcome) -> Option<(String, String)> {
    out.commands.iter().rev().find_map(|command| match command {
        ClientCommand::SetInterface(iface) => Some((iface.server.clone(), iface.user.clone())),
        _ => None,
    })
}

#[test]
fn whom_we_are_signed_in_as_is_saved_and_cleared_at_the_sign_out() {
    let mut desk = with_bookmark();
    desk.settings(|s| s.interface.sidebar_width = 300.0);
    servers(&mut desk, ServerAction::Connect("b1".into()));
    let password = Some(Secret::new("pw".into()));
    let bookmark = "b1".to_owned();
    let out = servers(&mut desk, ServerAction::PasswordRead { bookmark, password });
    assert_eq!(saved_account(&out), None, "not before it let us in");
    let out = desk.account(EventLink::Connected);
    assert_eq!(saved_account(&out), Some((HOST.into(), "chris".into())));
    assert_eq!(desk.model.core.settings.interface.sidebar_width, 300.0);
    assert_eq!(saved_account(&desk.account(EventLink::Offline)), None);

    let out = desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    assert_eq!(saved_account(&out), Some((String::new(), String::new())));
    assert_eq!(desk.model.core.settings.interface.sidebar_width, 300.0);
}

/// After a crash there is only the token and what the settings kept.
#[test]
fn a_resumed_session_knows_its_bookmark_its_title_and_where_a_new_password_belongs() {
    let mut desk = with_bookmark();
    desk.settings(|s| {
        s.interface.server = HOST.into();
        s.interface.user = "chris".into();
    });
    desk.event(ClientEvent::Account(AccountState::SigningIn));
    let out = desk.connect();
    assert_eq!(saved_account(&out), None, "it is saved already");
    assert_eq!(desk.model.window_title(), "Pylon HQ | Joined as chris");
    assert_eq!(desk.model.chat.bookmarks.connected().unwrap().id, "b1");

    let out = servers(
        &mut desk,
        ServerAction::ChangePassword {
            current: secret("old password"),
            password: secret("new password"),
            confirm: secret("new password"),
        },
    );
    let req_id = asked(&desk, &out)
        .iter()
        .find_map(|command| match command {
            ChatCommand::ChangePassword { req_id, .. } => Some(*req_id),
            _ => None,
        })
        .unwrap();
    let out = desk.chat(ChatEvent::PasswordChanged {
        req_id,
        result: Ok(()),
    });
    assert!(out.desktop.iter().any(|request| matches!(
        request,
        DesktopRequest::SavePassword { bookmark, password }
            if bookmark.id == "b1" && password.expose() == "new password"
    )));
}
