//! A file read in parts, against a server that answers ranges as the server's file route does
//! (`serve_object` of `src/api/handlers/files.rs` of the server).

mod common;

#[path = "common/asked.rs"]
mod asked;

use std::{io, sync::Arc, time::Duration};

use asked::{QUIET, Server};
use common::{Request, WAIT};
use pylon_call_core::SessionLifecycle;
use pylon_chat_api::{ChatCore, FileParts};

const PIECE: usize = 1024 * 1024;

/// Bytes that tell where they are.
fn content(length: usize) -> Vec<u8> {
    (0..length).map(|at| (at % 251) as u8).collect()
}

/// The first byte and the one after the last that a request asks for.
fn range(request: &Request) -> (usize, usize) {
    let range = request.header("range").expect("no range was asked for");
    let (first, last) = range
        .strip_prefix("bytes=")
        .unwrap()
        .split_once('-')
        .unwrap();
    (first.parse().unwrap(), last.parse::<usize>().unwrap() + 1)
}

/// Answers a request for a range out of `file`.
fn give(request: &mut Request, file: &[u8]) {
    let (first, end) = range(request);
    let total = file.len();
    if first >= total {
        let headers = format!("Content-Range: bytes */{total}\r\nContent-Length: 0\r\n");
        request.head(416, &headers).unwrap();
        return;
    }
    let end = end.min(total);
    let headers = format!(
        "Content-Range: bytes {first}-{}/{total}\r\nContent-Length: {}\r\n",
        end - 1,
        end - first
    );
    request.head(206, &headers).unwrap();
    request.send(&file[first..end]).unwrap();
}

/// Reads on a thread of its own, as whoever plays a file does.
fn read(
    file: &Arc<dyn FileParts>,
    at: usize,
    length: usize,
) -> tokio::task::JoinHandle<io::Result<Vec<u8>>> {
    let file = Arc::clone(file);
    tokio::task::spawn_blocking(move || {
        let mut into = vec![0; length];
        let read = file.read_at(at as u64, &mut into)?;
        into.truncate(read);
        Ok(into)
    })
}

async fn done(reading: tokio::task::JoinHandle<io::Result<Vec<u8>>>) -> io::Result<Vec<u8>> {
    tokio::time::timeout(WAIT, reading)
        .await
        .expect("the reading did not come back")
        .unwrap()
}

/// The next request, which has to ask for this piece of `/files/film` with our token.
async fn asked_for(server: &mut Server, piece: usize) -> Request {
    let request = server.next().await;
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("GET", "/files/film")
    );
    assert_eq!(range(&request), (piece * PIECE, (piece + 1) * PIECE));
    assert!(
        request
            .header("authorization")
            .is_some_and(|token| token.starts_with("Bearer at-"))
    );
    request
}

#[tokio::test]
async fn a_read_across_two_pieces_asks_for_each_once_and_keeps_them() {
    let film = content(2 * PIECE + 500);
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    server.nothing_for(QUIET).await;

    let across = read(&file, PIECE - 10, 30);
    for piece in 0..2 {
        give(&mut asked_for(&mut server, piece).await, &film);
    }
    assert_eq!(done(across).await.unwrap(), film[PIECE - 10..PIECE + 20]);
    assert_eq!(file.len().unwrap(), film.len() as u64);
    assert!(!file.is_empty().unwrap());
    let again = read(&file, 100, PIECE);
    assert_eq!(done(again).await.unwrap(), film[100..PIECE + 100]);
    server.nothing_for(QUIET).await;
}

#[tokio::test]
async fn the_end_of_a_file_gives_what_is_left_and_then_nothing() {
    let film = content(2 * PIECE + 500);
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    let length = {
        let file = Arc::clone(&file);
        tokio::task::spawn_blocking(move || file.len())
    };
    give(&mut asked_for(&mut server, 0).await, &film);
    assert_eq!(length.await.unwrap().unwrap(), film.len() as u64);

    let last = read(&file, film.len() - 5, 100);
    give(&mut asked_for(&mut server, 2).await, &film);
    assert_eq!(done(last).await.unwrap(), film[film.len() - 5..]);
    // At and past the end, without asking: the length is known.
    for at in [film.len(), film.len() + 100, 90 * PIECE] {
        assert_eq!(done(read(&file, at, 10)).await.unwrap(), Vec::<u8>::new());
    }
    server.nothing_for(QUIET).await;
}

#[tokio::test]
async fn an_empty_file_is_empty_and_no_error() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    let first = read(&file, 0, 10);
    give(&mut asked_for(&mut server, 0).await, &[]);
    assert_eq!(done(first).await.unwrap(), Vec::<u8>::new());
    assert_eq!(file.len().unwrap(), 0);
    assert!(file.is_empty().unwrap());
}

#[tokio::test]
async fn closing_in_the_middle_of_a_read_ends_it_and_gives_the_request_up() {
    let film = content(2 * PIECE);
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    let across = read(&file, 0, 2 * PIECE);
    give(&mut asked_for(&mut server, 0).await, &film);
    let mut second = asked_for(&mut server, 1).await;
    let headers = format!(
        "Content-Range: bytes {PIECE}-{}/{}\r\nContent-Length: {PIECE}\r\n",
        2 * PIECE - 1,
        2 * PIECE
    );
    second.head(206, &headers).unwrap();
    second.send(&film[PIECE..PIECE + 100]).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!across.is_finished());

    file.close();
    assert_eq!(
        done(across).await.unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
    assert!(
        tokio::task::spawn_blocking(move || second.is_given_up())
            .await
            .unwrap()
    );
    // Nothing more, not even what was here.
    assert!(done(read(&file, 0, 10)).await.is_err());
    assert!(file.len().is_err());
    server.nothing_for(QUIET).await;
}

#[tokio::test]
async fn the_end_of_the_session_ends_the_reading() {
    let film = content(3 * PIECE);
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    let first = read(&file, 0, 10);
    give(&mut asked_for(&mut server, 0).await, &film);
    assert_eq!(done(first).await.unwrap(), film[..10]);

    let waiting = read(&file, PIECE, 10);
    let _unanswered = asked_for(&mut server, 1).await;
    chat.tell(SessionLifecycle::SignedOut { epoch: 1 });
    assert!(done(waiting).await.is_err());
    // Not even what was here already.
    assert!(done(read(&file, 0, 10)).await.is_err());

    // A file opened in a session that is over reads nothing.
    let late = chat.handle.open_file(1, "/files/film".into());
    assert!(done(read(&late, 0, 10)).await.is_err());
    server.nothing_for(QUIET).await;
}

#[tokio::test]
async fn a_piece_that_does_not_come_is_an_error_and_is_asked_for_again() {
    let film = content(2 * PIECE);
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());

    let refused = read(&file, 0, 10);
    asked_for(&mut server, 0).await.answer_json(
        403,
        serde_json::json!({ "code": "forbidden", "message": "Missing access to this file" }),
    );
    let error = done(refused).await.unwrap_err();
    assert_eq!(error.to_string(), "Missing access to this file");

    // What did come of a read is given, and the next read hears why there is no more.
    let across = read(&file, PIECE - 10, 20);
    give(&mut asked_for(&mut server, 0).await, &film);
    asked_for(&mut server, 1).await.answer(500, b"");
    assert_eq!(done(across).await.unwrap(), film[PIECE - 10..PIECE]);
    let next = read(&file, PIECE, 10);
    give(&mut asked_for(&mut server, 1).await, &film);
    assert_eq!(done(next).await.unwrap(), film[PIECE..PIECE + 10]);
}

#[tokio::test]
async fn a_part_of_another_range_is_not_taken_for_the_one_asked_for() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    // Another place, and less than was asked for while the file goes on.
    for range in ["10-19", "0-9"] {
        let first = read(&file, 0, 10);
        let mut request = asked_for(&mut server, 0).await;
        let headers = format!("Content-Range: bytes {range}/100\r\nContent-Length: 10\r\n");
        request.head(206, &headers).unwrap();
        request.send(&[1; 10]).unwrap();
        assert!(done(first).await.is_err(), "{range}");
    }
}

#[tokio::test]
async fn a_token_that_ran_out_is_renewed_and_the_part_asked_for_again() {
    let film = content(100);
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    let first = read(&file, 0, 10);
    let mut request = asked_for(&mut server, 0).await;
    assert_eq!(request.header("authorization"), Some("Bearer at-1"));
    request.answer_json(
        401,
        serde_json::json!({ "code": "token_expired", "message": "Expired" }),
    );
    let mut request = asked_for(&mut server, 0).await;
    assert_eq!(request.header("authorization"), Some("Bearer at-2"));
    give(&mut request, &film);
    assert_eq!(done(first).await.unwrap(), film[..10]);
}

#[tokio::test]
async fn no_more_than_32_mib_of_a_file_are_kept() {
    let film = content(34 * PIECE);
    let (chat, mut server, _tap) = Server::signed_in().await;
    let file = chat.handle.open_file(1, "/files/film".into());
    for piece in 0..33 {
        let one = read(&file, piece * PIECE, 10);
        give(&mut asked_for(&mut server, piece).await, &film);
        done(one).await.unwrap();
    }
    // The second is kept, the first was let go for the thirty-third.
    done(read(&file, PIECE, 10)).await.unwrap();
    server.nothing_for(QUIET).await;
    let first = read(&file, 0, 10);
    give(&mut asked_for(&mut server, 0).await, &film);
    assert_eq!(done(first).await.unwrap(), film[..10]);
}

#[tokio::test]
async fn an_address_that_is_not_a_path_of_this_server_is_never_asked_with_our_token() {
    let (chat, mut server, _tap) = Server::signed_in().await;
    for url in ["@elsewhere.test/files/a", "https://elsewhere.test/a"] {
        let file = chat.handle.open_file(1, url.into());
        assert!(done(read(&file, 0, 10)).await.is_err(), "{url}");
    }
    server.nothing_for(QUIET).await;
}
