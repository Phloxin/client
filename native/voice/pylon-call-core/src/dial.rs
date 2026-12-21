// Diagnostic routing, for proving the client's recovery against the real node without touching
// it or the network.
//
// `--voice-via <host:port>` sends only the voice socket's TCP connection to a local address, a
// relay that can cut it (examples/relay.rs); TLS and the HTTP Host still name the node from the
// ticket's `voice_endpoint`, so the node sees the same connection a direct one would make.
//
// `--media-via <ip:port>` sends the media transports' UDP to a local address instead of the
// node's: every ICE candidate the node hands out for a transport is rewritten to that address
// before the session sees it. The relay there (`relay udp`) forwards both ways. The node is
// ICE-lite and answers whatever address its checks come from, so it neither knows nor minds;
// ICE, DTLS and SRTP still run end to end.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::Connector;

use crate::net::{self, Ws};

/// Opens the voice socket at `url` within `limit`: straight to its host, or with `via` over a
/// TCP connection to that address.
pub async fn connect_voice(
    tls: &rustls::ClientConfig,
    url: &str,
    via: Option<&str>,
    limit: Duration,
) -> Result<Ws, String> {
    let Some(via) = via else {
        return tokio::time::timeout(limit, net::connect(tls, url))
            .await
            .map_err(|_| format!("connecting to {url}: no answer within {limit:?}"))?;
    };
    let connecting = async {
        let stream = TcpStream::connect(via)
            .await
            .map_err(|error| format!("connecting to {url} via {via}: {error}"))?;
        let connector = Connector::Rustls(Arc::new(tls.clone()));
        tokio_tungstenite::client_async_tls_with_config(url, stream, None, Some(connector))
            .await
            .map(|(socket, _)| socket)
            .map_err(|error| format!("connecting to {url} via {via}: {error}"))
    };
    tokio::time::timeout(limit.min(net::CONNECT_TIMEOUT), connecting)
        .await
        .map_err(|_| format!("connecting to {url} via {via}: no answer within {limit:?}"))?
}

/// A transport's parameters as the node sent them, or with `via` with every ICE candidate's
/// address and port replaced by `via`'s.
pub fn media_via(parameters: &Value, via: Option<SocketAddr>) -> Value {
    let mut parameters = parameters.clone();
    let Some(via) = via else {
        return parameters;
    };
    if let Some(candidates) = parameters["ice_candidates"].as_array_mut() {
        for candidate in candidates {
            candidate["address"] = json!(via.ip().to_string());
            candidate["port"] = json!(via.port());
        }
    }
    parameters
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_via_a_relay_rewrites_every_candidate_and_nothing_else() {
        let parameters = json!({
            "id": "t",
            "ice_parameters": { "usernameFragment": "u", "password": "p", "iceLite": true },
            "ice_candidates": [
                { "foundation": "udpcandidate", "priority": 1, "address": "203.0.113.7", "port": 40000, "type": "host", "protocol": "udp" },
                { "foundation": "tcpcandidate", "priority": 2, "address": "203.0.113.7", "port": 40001, "type": "host", "protocol": "tcp" },
            ],
            "dtls_parameters": { "role": "auto", "fingerprints": [] },
        });
        assert_eq!(media_via(&parameters, None), parameters);
        let relayed = media_via(&parameters, Some("127.0.0.1:5555".parse().unwrap()));
        for candidate in relayed["ice_candidates"].as_array().unwrap() {
            assert_eq!(candidate["address"], "127.0.0.1");
            assert_eq!(candidate["port"], 5555);
        }
        assert_eq!(relayed["ice_candidates"][1]["protocol"], "tcp");
        assert_eq!(relayed["ice_parameters"], parameters["ice_parameters"]);
        assert_eq!(relayed["dtls_parameters"], parameters["dtls_parameters"]);
    }
}
