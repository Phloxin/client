//! The client for pictures of other servers, against servers of the test's own. They listen on this
//! machine, which the client refuses, so the tests let one address of it through.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
};

use super::*;

/// The one address the tests' client may ask: every other of this machine is private to it.
fn only_the_first(address: IpAddr) -> bool {
    address == IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// Serves at `127.0.0.1` what `answer` makes of each request's path, and gives the head of each
/// request as it came.
fn serve(answer: impl Fn(&str) -> String + Send + 'static) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (asked, was_asked): (Sender<String>, _) = channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream: TcpStream = stream.unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() > 0 {
                head.push(byte[0]);
            }
            let head = String::from_utf8(head).unwrap();
            let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
            let _ = asked.send(head.to_lowercase());
            let _ = stream.write_all(answer(&path).as_bytes());
        }
    });
    (base, was_asked)
}

fn answered(status: &str, headers: &str, body: &str) -> String {
    let length = body.len();
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n{headers}\r\n{body}"
    )
}

fn picture() -> String {
    answered(
        "200 OK",
        "Content-Type: image/png\r\nSet-Cookie: seen=1\r\n",
        "PNG!",
    )
}

fn redirect(to: &str) -> String {
    answered("302 Found", &format!("Location: {to}\r\n"), "")
}

#[tokio::test]
async fn a_picture_is_asked_for_without_a_token_a_cookie_or_where_it_was_found() {
    let (base, asked) = serve(|path| match path {
        "/moved" => redirect("/a.png"),
        _ => picture(),
    });
    let client = Foreign::allowing(only_the_first);
    for path in ["/a.png", "/moved", "/a.png"] {
        let bytes = client.fetch(&format!("{base}{path}"), 100).await.unwrap();
        assert_eq!(&*bytes, b"PNG!");
    }
    let heads: Vec<String> = asked.try_iter().collect();
    assert_eq!(heads.len(), 4);
    for head in heads {
        for header in ["authorization", "cookie", "referer", "pylon-api-version"] {
            assert!(!head.contains(&format!("\r\n{header}:")), "{head}");
        }
    }
}

#[tokio::test]
async fn a_redirect_to_a_private_address_is_refused_and_nothing_goes_there() {
    let elsewhere = TcpListener::bind("127.0.0.2:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let port = elsewhere.local_addr().unwrap().port();
    let targets = [
        format!("http://127.0.0.2:{port}/a.png"),
        format!("http://[::1]:{port}/a.png"),
        "http://10.0.0.1/a.png".into(),
    ];
    for target in targets {
        let to = target.clone();
        let (base, _asked) = serve(move |_| redirect(&to));
        let error = Foreign::allowing(only_the_first)
            .fetch(&format!("{base}/a.png"), 100)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "the address is not one of the public internet",
            "{target}"
        );
    }
    assert!(elsewhere.accept().is_err(), "somebody knocked");

    // Nor to anything that is not the web.
    let (base, _asked) = serve(|_| redirect("ftp://example.test/a.png"));
    let client = Foreign::allowing(only_the_first);
    assert!(client.fetch(&format!("{base}/a.png"), 100).await.is_err());
}

#[tokio::test]
async fn five_redirects_are_followed_and_a_sixth_is_not() {
    let (base, asked) = serve(|path| match path.trim_start_matches('/').parse::<u32>() {
        Ok(0) | Err(_) => picture(),
        Ok(left) => redirect(&format!("/{}", left - 1)),
    });
    let client = Foreign::allowing(only_the_first);
    assert!(client.fetch(&format!("{base}/5"), 100).await.is_ok());
    assert_eq!(asked.try_iter().count(), 6);
    assert!(client.fetch(&format!("{base}/6"), 100).await.is_err());
    assert_eq!(asked.try_iter().count(), 6);
}

#[tokio::test]
async fn only_a_picture_that_is_small_enough_is_taken() {
    let (base, _asked) = serve(|path| match path {
        "/page" => answered("200 OK", "Content-Type: text/html\r\n", "<p>"),
        "/nameless" => answered("200 OK", "", "PNG!"),
        "/gone" => answered("404 Not Found", "Content-Type: image/png\r\n", ""),
        "/upper" => answered("200 OK", "Content-Type: IMAGE/PNG\r\n", "PNG!"),
        _ => picture(),
    });
    let client = Foreign::allowing(only_the_first);
    let fetch = async |path: &str, max| client.fetch(&format!("{base}{path}"), max).await;
    for path in ["/page", "/nameless"] {
        assert!(matches!(
            fetch(path, 100).await,
            Err(RequestError::Local(_))
        ));
    }
    assert!(matches!(
        fetch("/gone", 100).await,
        Err(RequestError::Refused { status: 404, .. })
    ));
    assert!(fetch("/upper", 4).await.is_ok());
    assert!(matches!(
        fetch("/a.png", 3).await,
        Err(RequestError::Local(_))
    ));
}

#[test]
fn the_addresses_of_this_machine_and_of_the_networks_around_it_are_not_public() {
    let public = [
        "1.1.1.1",
        "93.184.216.34",
        "100.63.255.255",
        "100.128.0.1",
        "172.32.0.1",
        "2606:4700::1111",
        "::ffff:1.1.1.1",
        "64:ff9b::101:101",
        "2002:101:101::1",
    ];
    let private = [
        "0.0.0.0",
        "0.1.2.3",
        "10.1.2.3",
        "100.64.0.1",
        "127.0.0.1",
        "127.9.9.9",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.0.2.1",
        "192.168.0.1",
        "198.18.0.1",
        "203.0.113.5",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::ffff:10.0.0.1",
        "::ffff:127.0.0.1",
        "64:ff9b::a00:1",
        "64:ff9b:1::1",
        "2001:db8::1",
        "2001::1",
        "2002:a00:1::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
    ];
    for address in public {
        assert!(is_public(address.parse().unwrap()), "{address}");
    }
    for address in private {
        assert!(!is_public(address.parse().unwrap()), "{address}");
    }
}

#[test]
fn an_address_is_elsewhere_only_when_it_says_so_itself() {
    for url in ["http://a/b", "https://a/b", "HTTPS://a"] {
        assert!(is_elsewhere(url), "{url}");
    }
    for url in [
        "/files/a",
        "//a/b",
        "ftp://a",
        "@a/b",
        "http:/",
        "",
        "htt€://",
    ] {
        assert!(!is_elsewhere(url), "{url}");
    }
}
