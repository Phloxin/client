//! A server that hands each request to the test, which looks at it and answers it.
#![allow(dead_code, reason = "each test file uses its own part")]

use std::time::Duration;

use pylon_call_core::BusEvent;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::common::{Chat, Request, WAIT, serve};

/// How long nothing has to happen for it to count as nothing.
pub const QUIET: Duration = Duration::from_millis(300);

pub struct Server {
    asked: UnboundedReceiver<Request>,
    pub base: String,
}

impl Server {
    /// A signed-in chat core, the server it asks, and the way to say things on its event socket.
    /// Each request's body is read before the test sees it, on the server's thread.
    pub async fn signed_in() -> (Chat, Server, UnboundedSender<BusEvent>) {
        let (tx, asked) = unbounded_channel();
        let base = serve(move |mut request| {
            request.read_ahead();
            let _ = tx.send(request);
        });
        let mut chat = Chat::start();
        let tap = chat.signed_in(&base).await;
        (chat, Server { asked, base }, tap)
    }

    pub async fn next(&mut self) -> Request {
        tokio::time::timeout(WAIT, self.asked.recv())
            .await
            .expect("timed out waiting for a request")
            .expect("the server ended")
    }

    /// The next request, which has to be this one, and what it sent: `Null` for no body.
    pub async fn expect(&mut self, method: &str, path: &str) -> (Request, Value) {
        let mut request = self.next().await;
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            (method, path)
        );
        let body = request.body().unwrap();
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        (request, body)
    }

    pub async fn nothing_for(&mut self, time: Duration) {
        if let Ok(Some(request)) = tokio::time::timeout(time, self.asked.recv()).await {
            panic!("asked {} {}", request.method, request.path);
        }
    }
}
