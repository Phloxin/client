//! What stands between the run and the server: it writes down every answer and event the server
//! sends, and lets through nothing that is not of the run's own two channels and two accounts.
//!
//! What it writes down has no password or token in it, and of what the event socket tells, only
//! what is about those channels and accounts.

use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

use serde_json::{Map, Value, json};

/// The only channel and the only accounts anything may be about.
pub struct Scope {
    pub channel: &'static str,
    pub accounts: [&'static str; 2],
    /// The DM of the two, once the server has named it.
    pub dm: Mutex<Option<String>>,
}

impl Scope {
    fn channels(&self) -> Vec<String> {
        let dm = self.dm.lock().unwrap().clone();
        [Some(self.channel.to_owned()), dm]
            .into_iter()
            .flatten()
            .collect()
    }

    fn is_account(&self, id: &Value) -> bool {
        id.as_str().is_some_and(|id| self.accounts.contains(&id))
    }

    fn is_channel(&self, id: &Value) -> bool {
        id.as_str()
            .is_some_and(|id| self.channels().iter().any(|it| it == id))
    }

    fn allows(&self, method: &str, path: &str, body: &[u8]) -> bool {
        let path = path.split('?').next().unwrap_or_default();
        let [first, second] = self.accounts;
        match (method, path) {
            ("POST", "/auth/login" | "/auth/logout" | "/auth/refresh" | "/auth/password") => true,
            ("GET", "/server" | "/presences") => true,
            ("PATCH", "/clients/self") => true,
            ("POST", "/channels/dm") => {
                let asked: Value = serde_json::from_slice(body).unwrap_or_default();
                asked == json!({ "recipient_ids": [second] })
                    || asked == json!({ "recipient_ids": [first] })
            }
            ("POST", path) if path == format!("/clients/{second}/poke") => true,
            (_, path) => self.channels().iter().any(|channel| {
                path.starts_with(&format!("/channels/{channel}/"))
                    || (method == "GET"
                        && path.starts_with(&format!("/files/attachments/channels/{channel}/")))
            }),
        }
    }
}

#[derive(Default)]
pub struct Record {
    /// One for each request: its method, path, status, and what was sent and answered.
    pub exchanges: Vec<Value>,
    /// What the event socket sent, as far as it is about the run.
    pub frames: Vec<Value>,
    /// What was asked for that may not be, and so never reached the server.
    pub refused: Vec<String>,
}

pub struct Proxy {
    /// `127.0.0.1:<port>`.
    pub address: String,
    pub record: Arc<Mutex<Record>>,
}

impl Proxy {
    pub fn start(upstream: &'static str, scope: Arc<Scope>) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?.to_string();
        let record = Arc::new(Mutex::new(Record::default()));
        let written = Arc::clone(&record);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (scope, record) = (Arc::clone(&scope), Arc::clone(&written));
                thread::spawn(move || {
                    if let Err(error) = carry(stream, upstream, &scope, &record) {
                        let kind = error.kind();
                        if kind != io::ErrorKind::UnexpectedEof
                            && kind != io::ErrorKind::ConnectionReset
                            && kind != io::ErrorKind::BrokenPipe
                        {
                            eprintln!("proxy: {kind:?}");
                        }
                    }
                });
            }
        });
        Ok(Self { address, record })
    }
}

struct Head {
    first: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn read(from: &mut impl Read) -> io::Result<Self> {
        let mut head = Vec::new();
        let mut byte = [0u8];
        while !head.ends_with(b"\r\n\r\n") {
            from.read_exact(&mut byte)?;
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let mut lines = head.lines();
        let first = lines.next().unwrap_or_default().to_owned();
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.to_owned(), value.trim().to_owned()))
            .collect();
        Ok(Self { first, headers })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(it, _)| it.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The head again, without the named headers and with `more` after the rest.
    fn written(&self, without: &[&str], more: &str) -> String {
        let mut out = format!("{}\r\n", self.first);
        for (name, value) in &self.headers {
            if !without.iter().any(|it| name.eq_ignore_ascii_case(it)) {
                out += &format!("{name}: {value}\r\n");
            }
        }
        out + more + "\r\n"
    }
}

fn chunked(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut line = Vec::new();
        let mut byte = [0u8];
        while !line.ends_with(b"\r\n") {
            from.read_exact(&mut byte)?;
            line.push(byte[0]);
        }
        let size = String::from_utf8_lossy(&line);
        let size = size.trim().split(';').next().unwrap_or_default();
        let size = usize::from_str_radix(size, 16).map_err(io::Error::other)?;
        let mut chunk = vec![0; size + 2];
        from.read_exact(&mut chunk)?;
        if size == 0 {
            return Ok(body);
        }
        body.extend_from_slice(&chunk[..size]);
    }
}

fn body_of(head: &Head, from: &mut impl Read) -> io::Result<Vec<u8>> {
    if head
        .header("transfer-encoding")
        .is_some_and(|it| it.contains("chunked"))
    {
        return chunked(from);
    }
    let length = head
        .header("content-length")
        .and_then(|it| it.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    Ok(body)
}

fn carry(
    mut client: TcpStream,
    upstream: &str,
    scope: &Arc<Scope>,
    record: &Arc<Mutex<Record>>,
) -> io::Result<()> {
    let head = Head::read(&mut client)?;
    let mut words = head.first.split(' ');
    let method = words.next().unwrap_or_default().to_owned();
    let path = words.next().unwrap_or_default().to_owned();
    if path.split('?').next() == Some("/ws") {
        return socket(client, upstream, &head, scope, record);
    }
    let body = body_of(&head, &mut client)?;
    if !scope.allows(&method, &path, &body) {
        record
            .lock()
            .unwrap()
            .refused
            .push(format!("{method} {path}"));
        let said = br#"{"code":"refused_by_the_run","message":"not of this run"}"#;
        write!(
            client,
            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            said.len()
        )?;
        return client.write_all(said);
    }

    let mut server = TcpStream::connect(upstream)?;
    let more = format!("Connection: close\r\nContent-Length: {}\r\n", body.len());
    let asked = head.written(
        &["connection", "content-length", "transfer-encoding"],
        &more,
    );
    server.write_all(asked.as_bytes())?;
    server.write_all(&body)?;
    let answer = Head::read(&mut server)?;
    let status: u16 = answer
        .first
        .split(' ')
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(0);
    let bodiless = status == 204 || status == 304;
    let said = if bodiless {
        Vec::new()
    } else if answer.header("transfer-encoding").is_some()
        || answer.header("content-length").is_some()
    {
        body_of(&answer, &mut server)?
    } else {
        let mut said = Vec::new();
        server.read_to_end(&mut said)?;
        said
    };
    note(scope, record, &method, &path, status, &head, &body, &said);
    let mut more = "Connection: close\r\n".to_owned();
    if !bodiless {
        more += &format!("Content-Length: {}\r\n", said.len());
    }
    let answer = answer.written(
        &["connection", "content-length", "transfer-encoding"],
        &more,
    );
    client.write_all(answer.as_bytes())?;
    client.write_all(&said)
}

#[allow(clippy::too_many_arguments)]
fn note(
    scope: &Scope,
    record: &Mutex<Record>,
    method: &str,
    path: &str,
    status: u16,
    head: &Head,
    body: &[u8],
    said: &[u8],
) {
    // What is sent and answered on these is passwords and tokens through and through.
    let secret = path.starts_with("/auth/");
    let json_of = |bytes: &[u8]| {
        if bytes.is_empty() {
            return Value::Null;
        }
        match serde_json::from_slice::<Value>(bytes) {
            Ok(value) => scrubbed(value),
            Err(_) => json!({ "bytes": bytes.len() }),
        }
    };
    let mut exchange = json!({ "method": method, "path": path, "status": status });
    let content_type = head.header("content-type").unwrap_or_default();
    if secret {
        if status >= 400 {
            exchange["answer"] = json_of(said);
        }
    } else {
        exchange["sent"] = if content_type.starts_with("multipart/") {
            payload_of(body)
        } else {
            json_of(body)
        };
        exchange["answer"] = if path.starts_with("/files/") {
            json!({ "bytes": said.len() })
        } else {
            json_of(said)
        };
    }
    if path == "/channels/dm"
        && let Some(id) = exchange["answer"]["id"].as_str()
    {
        *scope.dm.lock().unwrap() = Some(id.to_owned());
    }
    record.lock().unwrap().exchanges.push(exchange);
}

/// The JSON part of a message's form; its files are left out.
fn payload_of(body: &[u8]) -> Value {
    let text = String::from_utf8_lossy(body);
    let json = text.find("\r\n\r\n").and_then(|from| {
        let rest = &text[from + 4..];
        rest.find("\r\n").map(|to| &rest[..to])
    });
    json.and_then(|it| serde_json::from_str(it).ok())
        .unwrap_or_else(|| json!({ "bytes": body.len() }))
}

/// Without tokens, tickets, passwords, and the words that open a shared file to anybody.
pub fn scrubbed(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let secret = [
                        "access_token",
                        "refresh_token",
                        "password",
                        "current_password",
                        "new_password",
                        "ticket",
                        "token",
                        "session_id",
                    ]
                    .contains(&key.as_str());
                    let value = if secret && !value.is_null() {
                        Value::from("removed")
                    } else {
                        scrubbed(value)
                    };
                    (key, value)
                })
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.into_iter().map(scrubbed).collect()),
        Value::String(text) => match text.find("/shared/") {
            Some(at) => Value::from(format!("{}/shared/removed", &text[..at])),
            None => Value::from(text),
        },
        other => other,
    }
}

/// The event socket: passed on byte for byte, and what the server says on it is read on the way.
fn socket(
    mut client: TcpStream,
    upstream: &str,
    head: &Head,
    scope: &Arc<Scope>,
    record: &Arc<Mutex<Record>>,
) -> io::Result<()> {
    let mut server = TcpStream::connect(upstream)?;
    // Without extensions, so that what comes back is not compressed.
    let asked = head.written(&["sec-websocket-extensions"], "");
    server.write_all(asked.as_bytes())?;
    let (mut up_from, mut up_to) = (client.try_clone()?, server.try_clone()?);
    thread::spawn(move || {
        let _ = io::copy(&mut up_from, &mut up_to);
        let _ = up_to.shutdown(Shutdown::Write);
    });
    let answer = Head::read(&mut server)?;
    client.write_all(answer.written(&[], "").as_bytes())?;
    let done = (|| {
        let mut message = Vec::new();
        let mut text = false;
        loop {
            let mut start = [0u8; 2];
            server.read_exact(&mut start)?;
            client.write_all(&start)?;
            let mut length = u64::from(start[1] & 0x7f);
            if length >= 126 {
                let mut more = vec![0; if length == 126 { 2 } else { 8 }];
                server.read_exact(&mut more)?;
                client.write_all(&more)?;
                length = more.iter().fold(0, |n, byte| n << 8 | u64::from(*byte));
            }
            let mut payload = vec![0; usize::try_from(length).map_err(io::Error::other)?];
            server.read_exact(&mut payload)?;
            client.write_all(&payload)?;
            let (last, opcode) = (start[0] & 0x80 != 0, start[0] & 0x0f);
            if opcode == 1 || (opcode == 0 && text) {
                text = !last;
                message.extend_from_slice(&payload);
                if last {
                    if let Ok(frame) = serde_json::from_slice::<Value>(&message)
                        && let Some(frame) = of_the_run(scope, frame)
                    {
                        record.lock().unwrap().frames.push(frame);
                    }
                    message.clear();
                }
            }
        }
    })();
    let _ = client.shutdown(Shutdown::Both);
    done
}

/// What of a frame is about the run's channels and accounts, if any of it is.
fn of_the_run(scope: &Scope, frame: Value) -> Option<Value> {
    let event = frame["event"].as_str().unwrap_or_default().to_owned();
    match frame["op"].as_u64() {
        // A refusal.
        Some(0) => return Some(scrubbed(frame)),
        Some(3) => {}
        _ => return None,
    }
    let data = &frame["data"];
    if event == "Ready" {
        let listed = |key: &str, keep: &dyn Fn(&Value) -> bool| {
            let all = data[key].as_array().cloned().unwrap_or_default();
            Value::Array(all.into_iter().filter(|it| keep(it)).collect())
        };
        let mut kept = Map::new();
        kept.insert(
            "channels".into(),
            listed("channels", &|it| scope.is_channel(&it["id"])),
        );
        kept.insert(
            "clients".into(),
            listed("clients", &|it| scope.is_account(&it["id"])),
        );
        kept.insert(
            "presences".into(),
            listed("presences", &|it| scope.is_account(&it["client_id"])),
        );
        kept.insert(
            "read_states".into(),
            listed("read_states", &|it| scope.is_channel(&it["channel_id"])),
        );
        for key in ["voice_states", "streams", "rings"] {
            kept.insert(key.into(), json!([]));
        }
        let ready = json!({ "op": 3, "event": "Ready", "data": Value::Object(kept) });
        return Some(scrubbed(ready));
    }
    let ours = match event.as_str() {
        "MessageCreated" | "MessageUpdated" => {
            scope.is_channel(&data["channel_id"]) && scope.is_account(&data["author"])
        }
        "MessageDeleted" | "ReadStateUpdated" => scope.is_channel(&data["channel_id"]),
        "ReactionAdded" | "ReactionRemoved" => {
            scope.is_channel(&data["channel_id"]) && scope.is_account(&data["user_id"])
        }
        "TypingStarted" => {
            scope.is_channel(&data["channel_id"]) && scope.is_account(&data["client_id"])
        }
        "PresenceUpdate" => scope.is_account(&data["client_id"]),
        "ClientModified" => scope.is_account(&data["id"]),
        "ChannelCreated" | "ChannelUpdated" => scope.is_channel(&data["id"]),
        _ => false,
    };
    ours.then(|| scrubbed(frame))
}
