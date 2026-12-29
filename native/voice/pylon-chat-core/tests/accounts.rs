mod common;

use std::time::Duration;

use common::{Chat, PASSWORD, WAIT, logs, serve};
use pylon_chat_api::{
    AuthReadyKind, ChatCommand, ChatCore, ChatEvent, NO_SESSION, RegistrationMode, RequestError,
    Secret, ServerProbe,
};
use serde_json::{Value, json};

const NEW_PASSWORD: &str = "pw-that-was-typed";
const CODE: &str = "code-ABCD-EFGH";
const REFRESH: &str = "rt-of-the-answer";
const ACCESS: &str = "at-of-the-answer";

fn login() -> Value {
    json!({
        "access_token": ACCESS, "access_expires_at": 2, "refresh_token": REFRESH, "refresh_expires_at": 3,
        "server_time": 1, "session": {},
        "client": { "id": "9", "name": "cy", "avatar": "", "about": null, "role_ids": [], "vanity": [] }
    })
}

fn register(req_id: u64, username: &str, invite: Option<&str>) -> ChatCommand {
    ChatCommand::Register {
        req_id,
        host: "a.test".into(),
        username: username.into(),
        password: Secret::new(NEW_PASSWORD.into()),
        invite: invite.map(str::to_owned),
    }
}

fn recover(req_id: u64, username: &str) -> ChatCommand {
    ChatCommand::RecoverPassword {
        req_id,
        host: "a.test".into(),
        username: username.into(),
        code: Secret::new(CODE.into()),
        new_password: Secret::new(NEW_PASSWORD.into()),
    }
}

async fn answer(chat: &mut Chat, command: ChatCommand) -> ChatEvent {
    // The epoch given with these does not matter.
    chat.handle.send(77, command);
    let (epoch, event) = chat.next_of_any().await;
    assert_eq!(epoch, NO_SESSION);
    event
}

#[tokio::test]
async fn a_server_is_asked_about_itself_without_a_session() {
    let base = serve(|mut request| {
        assert_eq!(
            (request.path.as_str(), request.header("authorization")),
            ("/server", None)
        );
        let info = json!({
            "name": "Guild", "version": "0.0.6", "started_at": 1, "registration": "invite",
            "limits": { "about_chars": 500 }, "protocols": {}
        });
        request.answer_json(200, info);
    });
    let mut chat = Chat::start_at(Some(base));
    let probe = |req_id| ChatCommand::ProbeServer {
        req_id,
        host: "a.test:8443".into(),
    };
    let ChatEvent::ServerProbed {
        req_id: 3,
        result: Ok(told),
    } = answer(&mut chat, probe(3)).await
    else {
        panic!("no answer");
    };
    let ServerProbe {
        host,
        name,
        registration,
        limits,
    } = told;
    assert_eq!(
        (host.as_str(), name.as_deref()),
        ("a.test:8443", Some("Guild"))
    );
    assert_eq!(
        (registration, limits.about_chars),
        (RegistrationMode::Invite, Some(500))
    );

    let mut nobody = Chat::start_at(Some("http://127.0.0.1:1".into()));
    let event = answer(&mut nobody, probe(4)).await;
    assert!(matches!(
        event,
        ChatEvent::ServerProbed {
            req_id: 4,
            result: Err(RequestError::NoAnswer(_))
        }
    ));

    let silent = serve(|mut request| {
        request.is_given_up();
    });
    let mut silent = Chat::start_at(Some(silent));
    let begun = std::time::Instant::now();
    let event = answer(&mut silent, probe(5)).await;
    assert!(matches!(
        event,
        ChatEvent::ServerProbed {
            req_id: 5,
            result: Err(RequestError::NoAnswer(_))
        }
    ));
    let took = begun.elapsed();
    assert!(
        Duration::from_millis(3900) < took && took < WAIT / 2,
        "{took:?}"
    );
}

#[tokio::test]
async fn registering_and_recovering_give_the_token_or_the_servers_code_and_log_no_secret() {
    let logs = logs();
    let base = serve(|mut request| {
        assert_eq!(request.header("authorization"), None);
        let body = request.body_json();
        let register = request.path == "/auth/register";
        assert_eq!(body["device_name"], "Pylon Test");
        if register {
            assert_eq!(body["password"], NEW_PASSWORD);
        } else {
            assert_eq!(request.path, "/auth/recovery");
            assert_eq!(
                (&body["new_password"], &body["code"]),
                (&json!(NEW_PASSWORD), &json!(CODE))
            );
        }
        let (status, code) = match body["username"].as_str().unwrap() {
            "good" => return request.answer_json(200, login()),
            "invited" => {
                assert_eq!(body["invite"], "welcome");
                return request.answer_json(200, login());
            }
            "uninvited" => (403, "invite_required"),
            "bad-invite" => (403, "invite_invalid"),
            "taken" => (409, "username_taken"),
            "bad-code" => (401, "invalid_reset_code"),
            "banned" => (403, "user_banned"),
            "hasty" => (429, "rate_limited"),
            "old" => (426, "update_required"),
            "broken" => (503, "auth_unavailable"),
            _ => return request.answer(200, b"{}"),
        };
        request.answer_json(
            status,
            json!({ "code": code, "message": format!("Said {code}") }),
        );
    });
    let mut chat = Chat::start_at(Some(base));
    let mut printed = String::new();
    let good = [
        (register(1, "good", None), AuthReadyKind::Registered, "good"),
        (
            register(1, "invited", Some("welcome")),
            AuthReadyKind::Registered,
            "invited",
        ),
        (recover(1, "good"), AuthReadyKind::Recovered, "good"),
    ];
    for (command, wanted, name) in good {
        printed += &format!("{command:?}");
        let event = answer(&mut chat, command).await;
        printed += &format!("{event:?}");
        assert!(
            matches!(event, ChatEvent::AccountAuthReady { req_id: 1, host, username, refresh_token, kind }
            if host == "a.test" && username == name && refresh_token.expose() == REFRESH && kind == wanted)
        );
    }
    let refused = [
        (register(2, "uninvited", None), 403, "invite_required"),
        (register(2, "bad-invite", None), 403, "invite_invalid"),
        (register(2, "taken", None), 409, "username_taken"),
        (register(2, "hasty", None), 429, "rate_limited"),
        (register(2, "old", None), 426, "update_required"),
        (recover(2, "bad-code"), 401, "invalid_reset_code"),
        (recover(2, "banned"), 403, "user_banned"),
    ];
    for (command, status, code) in refused {
        let event = answer(&mut chat, command).await;
        printed += &format!("{event:?}");
        let ChatEvent::AccountAuthFailed { req_id: 2, error } = event else {
            panic!("{event:?}");
        };
        let (code, message) = (code.to_owned(), format!("Said {code}"));
        assert_eq!(
            error,
            RequestError::Refused {
                status,
                code,
                message
            }
        );
    }
    for name in ["broken", "nonsense"] {
        let event = answer(&mut chat, register(3, name, None)).await;
        printed += &format!("{event:?}");
        assert!(matches!(
            event,
            ChatEvent::AccountAuthFailed {
                req_id: 3,
                error: RequestError::NoAnswer(_)
            }
        ));
    }
    let logs = logs.lock().unwrap();
    assert!(
        logs.iter()
            .any(|(_, line)| line.starts_with("pylon_chat_core")),
        "nothing was recorded"
    );
    for secret in [NEW_PASSWORD, CODE, REFRESH, ACCESS, PASSWORD] {
        assert!(!printed.contains(secret), "printed");
        assert!(
            !logs.iter().any(|(_, line)| line.contains(secret)),
            "logged"
        );
    }
}
