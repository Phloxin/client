//! A file of the server read in parts, for something that plays it.
//!
//! Whoever reads blocks its own thread while the core's tasks ask for a piece with `Range`, and the
//! last pieces asked for are kept.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    time::Duration,
};

use pylon_call_core::{AccountSession, next_chunk};
use pylon_chat_api::{Epoch, FileParts, RequestError};
use pylon_voice_signal::events::{API_VERSION, API_VERSION_HEADER};
use reqwest::{
    Response, StatusCode,
    header::{AUTHORIZATION, CONTENT_RANGE, RANGE},
};
use tokio::sync::{mpsc::WeakUnboundedSender, watch};

use crate::{
    Input,
    fetch::whole,
    request::{accepted, failed, no_answer},
};

/// What one request asks for.
const PIECE: u64 = 1024 * 1024;

/// How many pieces of a file are kept: 32 MiB.
const HELD: usize = 32;

/// How long the answer to a request may take to begin.
const BEGIN: Duration = Duration::from_secs(15);

#[derive(Default)]
struct State {
    pieces: HashMap<u64, Arc<[u8]>>,
    /// The pieces that are kept, the one read longest ago first.
    used: VecDeque<u64>,
    /// On their way.
    asked: HashSet<u64>,
    /// Why one did not come, until whoever waits for it has heard.
    failed: HashMap<u64, String>,
    /// How long the file is, from the first answer on.
    total: Option<u64>,
    /// Why nothing more is read.
    over: Option<&'static str>,
}

/// What the reader and the tasks that ask for it have in common.
pub(crate) struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    over: watch::Sender<bool>,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::default(),
            changed: Condvar::new(),
            over: watch::Sender::new(false),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Ends the reading for good, and lets go of what was kept.
    pub fn end(&self, why: &'static str) {
        let mut state = self.state();
        state.over.get_or_insert(why);
        state.pieces = HashMap::new();
        state.used = VecDeque::new();
        drop(state);
        self.over.send_replace(true);
        self.changed.notify_all();
    }

    fn arrived(&self, index: u64, result: Result<(Arc<[u8]>, u64), String>) {
        let mut state = self.state();
        state.asked.remove(&index);
        if state.over.is_none() {
            match result {
                Ok((piece, total)) => {
                    state.total = Some(total);
                    if state.pieces.insert(index, piece).is_none() {
                        state.used.push_back(index);
                    }
                    while state.used.len() > HELD {
                        if let Some(oldest) = state.used.pop_front() {
                            state.pieces.remove(&oldest);
                        }
                    }
                }
                Err(why) => {
                    state.failed.insert(index, why);
                }
            }
        }
        drop(state);
        self.changed.notify_all();
    }
}

/// A piece that is to be asked for. Dropped without an answer, it counts as one that did not come.
pub(crate) struct PieceAsk {
    url: Arc<str>,
    index: u64,
    shared: Arc<Shared>,
    answered: bool,
}

impl PieceAsk {
    fn answer(mut self, result: Result<(Arc<[u8]>, u64), RequestError>) {
        self.answered = true;
        self.shared
            .arrived(self.index, result.map_err(|error| error.to_string()));
    }
}

impl Drop for PieceAsk {
    fn drop(&mut self) {
        if !self.answered {
            self.shared
                .arrived(self.index, Err("the file could not be read".into()));
        }
    }
}

/// The files a session has open. Dropping it ends them.
#[derive(Default)]
pub(crate) struct OpenFiles(Vec<Weak<Shared>>);

impl OpenFiles {
    pub fn add(&mut self, file: Weak<Shared>) {
        self.0.retain(|file| file.strong_count() > 0);
        self.0.push(file);
    }
}

impl Drop for OpenFiles {
    fn drop(&mut self) {
        for file in self.0.iter().filter_map(Weak::upgrade) {
            file.end("the session is over");
        }
    }
}

pub(crate) struct Parts {
    epoch: Epoch,
    url: Arc<str>,
    asks: WeakUnboundedSender<Input>,
    shared: Arc<Shared>,
}

impl Parts {
    /// Tells the core of the file, which ends it with the session.
    pub fn open(epoch: Epoch, url: String, asks: WeakUnboundedSender<Input>) -> Self {
        let shared = Arc::new(Shared::new());
        let told = asks
            .upgrade()
            .is_some_and(|it| it.send(Input::Open(epoch, Arc::downgrade(&shared))).is_ok());
        if !told {
            shared.end("the session is over");
        }
        Self {
            epoch,
            url: url.into(),
            asks,
            shared,
        }
    }

    fn ask(&self, index: u64) {
        let ask = PieceAsk {
            url: Arc::clone(&self.url),
            index,
            shared: Arc::clone(&self.shared),
            answered: false,
        };
        match self.asks.upgrade() {
            // Not taken, it is dropped, and counts as one that did not come.
            Some(asks) => drop(asks.send(Input::Piece(self.epoch, ask))),
            None => self.shared.end("the session is over"),
        }
    }

    /// Waits until `found` finds what is wanted, having asked for the piece `index` when nobody had.
    fn wait<T>(&self, index: u64, mut found: impl FnMut(&mut State) -> Option<T>) -> io::Result<T> {
        let mut state = self.shared.state();
        loop {
            if let Some(why) = state.over {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, why));
            }
            if let Some(found) = found(&mut state) {
                return Ok(found);
            }
            if let Some(why) = state.failed.remove(&index) {
                return Err(io::Error::other(why));
            }
            if state.asked.insert(index) {
                drop(state);
                self.ask(index);
                state = self.shared.state();
                continue;
            }
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    /// What one piece holds from `at` on: 0 at the end of the file.
    fn read_piece(&self, at: u64, into: &mut [u8]) -> io::Result<usize> {
        let index = at / PIECE;
        self.wait(index, |state| {
            if state.total.is_some_and(|total| at >= total) {
                return Some(0);
            }
            let piece = Arc::clone(state.pieces.get(&index)?);
            if let Some(place) = state.used.iter().position(|used| *used == index) {
                state.used.remove(place);
                state.used.push_back(index);
            }
            let from = ((at - index * PIECE) as usize).min(piece.len());
            let count = into.len().min(piece.len() - from);
            into[..count].copy_from_slice(&piece[from..from + count]);
            Some(count)
        })
    }
}

impl FileParts for Parts {
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0;
        while filled < buf.len() {
            match self.read_piece(at + filled as u64, &mut buf[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                // What is here is given; the next read hears why there is no more.
                Err(error) if filled == 0 || error.kind() == io::ErrorKind::BrokenPipe => {
                    return Err(error);
                }
                Err(_) => break,
            }
        }
        Ok(filled)
    }

    fn len(&self) -> io::Result<u64> {
        self.wait(0, |state| state.total)
    }

    fn close(&self) {
        self.shared.end("the file was closed");
    }
}

impl Drop for Parts {
    fn drop(&mut self) {
        self.close();
    }
}

/// Asks the server for one piece.
pub(crate) async fn fetch(account: AccountSession, client: Option<reqwest::Client>, ask: PieceAsk) {
    let mut over = ask.shared.over.subscribe();
    let from = ask.index * PIECE;
    // Not given up before the answer begins: the request may be renewing the account's tokens.
    let response = match &client {
        Some(client) => get(&account, client, &ask.url, from).await,
        None => Err(RequestError::Local("no request can be made".into())),
    };
    let piece = async {
        match response {
            Ok(response) => piece(response, from).await,
            Err(error) => Err(error),
        }
    };
    let piece = tokio::select! {
        biased;
        _ = over.wait_for(|over| *over) => return,
        piece = piece => piece,
    };
    ask.answer(piece);
}

/// A token that had run out is renewed and the request made again, as every request of the account
/// does.
async fn get(
    account: &AccountSession,
    client: &reqwest::Client,
    url: &str,
    from: u64,
) -> Result<Response, RequestError> {
    // Put after the server's name, anything else could name another server, which would then be sent
    // our token.
    if !url.starts_with('/') {
        return Err(RequestError::Local(
            "the file's address is not one of this server's".into(),
        ));
    }
    let ended = || RequestError::Refused {
        status: 401,
        code: String::new(),
        message: "the session has ended".into(),
    };
    let mut renewed = false;
    loop {
        let token = account.current_access_token().ok_or_else(ended)?;
        let sending = client
            .get(format!("{}{url}", account.api_base()))
            .header(API_VERSION_HEADER, API_VERSION.to_string())
            .header(AUTHORIZATION, format!("Bearer {token}"))
            .header(RANGE, format!("bytes={from}-{}", from + PIECE - 1))
            .send();
        let response = tokio::time::timeout(BEGIN, sending)
            .await
            .map_err(|_| no_answer())?
            .map_err(|_| no_answer())?;
        if response.status() != StatusCode::UNAUTHORIZED || renewed {
            return Ok(response);
        }
        // Of a refusal only the code is read, which says whether a renewal helps.
        match accepted(response).await {
            Err(RequestError::Refused { code, .. }) if code == "token_expired" => {
                account.refresh().await.map_err(failed)?;
                renewed = true;
            }
            Err(error) => return Err(error),
            Ok(response) => return Ok(response),
        }
    }
}

/// The bytes of one piece and the length of the file, out of an answer to a request for a range.
async fn piece(mut response: Response, from: u64) -> Result<(Arc<[u8]>, u64), RequestError> {
    let range = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|range| range.to_str().ok())
        .and_then(|range| range.strip_prefix("bytes "))
        .and_then(|range| range.split_once('/'))
        .and_then(|(range, total)| Some((range.to_owned(), total.parse::<u64>().ok()?)));
    let wrong = || RequestError::NoAnswer("the server did not give the part asked for".into());
    match (response.status(), range) {
        (StatusCode::PARTIAL_CONTENT, Some((range, total))) => {
            let (first, last) = range.split_once('-').ok_or_else(wrong)?;
            let (first, last): (u64, u64) = (
                first.parse().map_err(|_| wrong())?,
                last.parse().map_err(|_| wrong())?,
            );
            // A part that is shorter than asked for would read as the end of the file.
            let end = (from + PIECE).min(total);
            if first != from || last < first || last + 1 != end {
                return Err(wrong());
            }
            let bytes = whole(response, (last - first + 1) as usize).await?;
            if bytes.len() as u64 != last - first + 1 {
                return Err(wrong());
            }
            Ok((bytes, total))
        }
        // Asked from at or past the end; an empty file has no other answer.
        (StatusCode::RANGE_NOT_SATISFIABLE, Some((_, total))) if from >= total => {
            Ok((Arc::from([]), total))
        }
        // A server that gives the whole file whatever was asked will do for one that is a piece.
        (StatusCode::OK, _) if from == 0 => {
            let said = response.content_length();
            if said.is_some_and(|said| said > PIECE) {
                return Err(wrong());
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = next_chunk(&mut response).await.map_err(failed)? {
                if (bytes.len() + chunk.len()) as u64 > PIECE {
                    return Err(wrong());
                }
                bytes.extend_from_slice(&chunk);
            }
            let total = bytes.len() as u64;
            Ok((bytes.into(), total))
        }
        _ => {
            accepted(response).await?;
            Err(wrong())
        }
    }
}
