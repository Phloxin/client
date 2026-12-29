//! Files read into memory: a picture whole, or the start of a text.

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use pylon_call_core::{AccountSession, next_chunk};
use pylon_chat_api::{ChatEvent, FileId, RequestError};
use reqwest::{Method, Response};
use tokio::sync::Notify;

use crate::{
    foreign::{Foreign, is_elsewhere},
    request::{accepted, failed},
    session::{Post, Posted},
};

/// How many fetches run at a time.
const AT_ONCE: usize = 4;

/// The most that is set aside for a file on the word of its header.
const SET_ASIDE: usize = 8 * 1024 * 1024;

/// Copying more than this takes long enough to hold up the other tasks of a worker.
const COPY_HERE: usize = 1024 * 1024;

pub(crate) enum Want {
    Bytes,
    Text(FileId),
}

pub(crate) struct Job {
    pub url: String,
    pub max_bytes: usize,
    pub want: Want,
}

struct Running {
    url: String,
    cancelled: Arc<Notify>,
    wanted: bool,
}

/// Which fetches run and which wait, in the order they were asked for.
#[derive(Default)]
pub(crate) struct Fetches {
    waiting: VecDeque<Job>,
    running: HashMap<u64, Running>,
    last_id: u64,
}

impl Fetches {
    pub fn add(&mut self, job: Job) {
        self.waiting.push_back(job);
    }

    /// Drops the fetches of `url`; none of them is answered. One that runs keeps its place until it
    /// has stopped.
    pub fn cancel(&mut self, url: &str) {
        self.waiting.retain(|job| job.url != url);
        for running in self.running.values_mut().filter(|it| it.url == url) {
            running.wanted = false;
            running.cancelled.notify_one();
        }
    }

    /// The next to start, when there is a free place.
    pub fn next(&mut self) -> Option<(u64, Job, Arc<Notify>)> {
        if self.running.len() >= AT_ONCE {
            return None;
        }
        let job = self.waiting.pop_front()?;
        self.last_id += 1;
        let cancelled = Arc::new(Notify::new());
        self.running.insert(
            self.last_id,
            Running {
                url: job.url.clone(),
                cancelled: Arc::clone(&cancelled),
                wanted: true,
            },
        );
        Some((self.last_id, job, cancelled))
    }

    /// Frees the place of a fetch that ended, and says whether its answer is still wanted.
    pub fn over(&mut self, id: u64) -> bool {
        self.running.remove(&id).is_some_and(|it| it.wanted)
    }
}

pub(crate) async fn run(
    account: AccountSession,
    foreign: Foreign,
    id: u64,
    job: Job,
    cancelled: Arc<Notify>,
    post: Post,
) {
    let Job {
        url,
        max_bytes,
        want,
    } = job;
    // A picture from elsewhere is asked for by itself, without anything of the account's.
    if matches!(want, Want::Bytes) && is_elsewhere(&url) {
        let event = async {
            let result = foreign.fetch(&url, max_bytes).await;
            ChatEvent::AttachmentBytes {
                url: url.clone(),
                result,
            }
        };
        let event = tokio::select! {
            biased;
            () = cancelled.notified() => None,
            event = event => Some(event),
        };
        post.post(Posted::FetchOver { id, event });
        return;
    }
    // Not given up before the answer begins: the request may be renewing the account's tokens, and
    // a renewal cut off in the middle loses the new ones and with them the session.
    let response = get(&account, &url).await;
    let event = async {
        match want {
            Want::Bytes => {
                let result = match response {
                    Ok(response) => whole(response, max_bytes).await,
                    Err(error) => Err(error),
                };
                ChatEvent::AttachmentBytes { url, result }
            }
            Want::Text(file_id) => {
                let result = match response {
                    Ok(response) => start_of(response, max_bytes).await,
                    Err(error) => Err(error),
                };
                ChatEvent::TextPreviewLoaded {
                    file_id,
                    max_bytes,
                    result,
                }
            }
        }
    };
    let event = tokio::select! {
        biased;
        () = cancelled.notified() => None,
        event = event => Some(event),
    };
    post.post(Posted::FetchOver { id, event });
}

/// Asks for a file by its server-relative URL.
pub(crate) async fn get(account: &AccountSession, url: &str) -> Result<Response, RequestError> {
    // Put after the server's name, anything else could name another server, which would then be sent
    // our token.
    if !url.starts_with('/') {
        return Err(RequestError::Local(
            "the file's address is not one of this server's".into(),
        ));
    }
    let response = account
        .request_stream(Method::GET, url)
        .await
        .map_err(failed)?;
    accepted(response).await
}

pub(crate) async fn whole(
    mut response: Response,
    max_bytes: usize,
) -> Result<Arc<[u8]>, RequestError> {
    let too_large = || RequestError::Local(format!("the file is larger than {max_bytes} bytes"));
    let said = response.content_length().unwrap_or(0);
    if said > max_bytes as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity((said as usize).min(SET_ASIDE));
    while let Some(chunk) = next_chunk(&mut response).await.map_err(failed)? {
        if bytes.len() + chunk.len() > max_bytes {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() <= COPY_HERE {
        return Ok(bytes.into());
    }
    tokio::task::spawn_blocking(move || bytes.into())
        .await
        .map_err(|error| RequestError::Local(error.to_string()))
}

async fn start_of(
    mut response: Response,
    max_bytes: usize,
) -> Result<(String, bool), RequestError> {
    let mut bytes = Vec::new();
    let mut goes_on = false;
    while let Some(chunk) = next_chunk(&mut response).await.map_err(failed)? {
        let room = max_bytes - bytes.len();
        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if chunk.len() > room {
            goes_on = true;
            break;
        }
    }
    if goes_on {
        bytes.truncate(whole_characters(&bytes));
    }
    let text = String::from_utf8_lossy(&bytes);
    Ok((text.trim_start_matches('\u{feff}').to_owned(), goes_on))
}

/// How much of `bytes` is left without a character whose end is missing.
fn whole_characters(bytes: &[u8]) -> usize {
    let begins = |byte: u8| byte & 0b1100_0000 != 0b1000_0000;
    let Some(back) = bytes.iter().rev().take(4).position(|byte| begins(*byte)) else {
        return bytes.len();
    };
    let at = bytes.len() - 1 - back;
    let long = match bytes[at] {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    };
    if long > back + 1 { at } else { bytes.len() }
}

#[cfg(test)]
mod tests {
    use super::whole_characters;

    #[test]
    fn only_a_character_without_its_end_is_cut_off() {
        let text = "aé€😀".as_bytes();
        // 1 + 2 + 3 + 4 bytes: the ends of the characters are at 1, 3, 6 and 10.
        let kept: Vec<usize> = (0..=10).map(|n| whole_characters(&text[..n])).collect();
        assert_eq!(kept, [0, 1, 1, 3, 3, 3, 6, 6, 6, 6, 10]);
        // Bytes that are no text are left for the decoder to replace.
        assert_eq!(whole_characters(&[0x80; 6]), 6);
        assert_eq!(whole_characters(&[b'a', 0xff]), 2);
    }
}
