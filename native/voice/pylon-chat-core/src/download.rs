//! Files saved to disk.

use std::{
    fs::{self, File},
    hash::{BuildHasher, RandomState},
    io::{self, Write},
    path::{Path, PathBuf},
};

use pylon_call_core::{AccountSession, next_chunk};
use pylon_chat_api::{ChatEvent, RequestError};

use crate::{fetch::get, pace::Pace, request::failed, session::Post};

/// How much is gathered before it is written.
const WRITE_AT: usize = 256 * 1024;

pub(crate) async fn run(
    account: AccountSession,
    req_id: u64,
    url: String,
    filename: String,
    dest: PathBuf,
    post: Post,
) {
    let result = save(&account, req_id, &url, dest, &post).await;
    post.event(ChatEvent::DownloadFinished {
        req_id,
        filename,
        result,
    });
}

async fn save(
    account: &AccountSession,
    req_id: u64,
    url: &str,
    dest: PathBuf,
    post: &Post,
) -> Result<PathBuf, RequestError> {
    let mut response = get(account, url).await?;
    let total = response.content_length();
    let mut partial = {
        let dest = dest.clone();
        blocking(move || Partial::beside(&dest)).await?
    };
    let mut pace = Pace::default();
    let mut received = 0u64;
    let mut gathered = Vec::new();
    loop {
        let chunk = match next_chunk(&mut response).await {
            Ok(chunk) => chunk,
            Err(error) => {
                // Gone before it is told that the download failed.
                let _ = blocking(move || {
                    partial.discard();
                    Ok(())
                })
                .await;
                return Err(failed(error));
            }
        };
        if let Some(chunk) = &chunk {
            received += chunk.len() as u64;
            gathered.extend_from_slice(chunk);
        }
        if gathered.len() >= WRITE_AT || (chunk.is_none() && !gathered.is_empty()) {
            let bytes = std::mem::take(&mut gathered);
            partial = blocking(move || partial.write(&bytes)).await?;
        }
        if pace.tell(received, chunk.is_none() || total == Some(received)) {
            post.event(ChatEvent::DownloadProgress {
                req_id,
                received,
                total,
            });
        }
        if chunk.is_none() {
            break;
        }
    }
    blocking(move || partial.become_file(&dest).map(|()| dest)).await
}

/// Runs what touches the disk where it may take its time.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, RequestError> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(io::Error::other(error)))
        .map_err(|error| RequestError::Local(format!("the file could not be saved: {error}")))
}

/// A file that is not whole yet, beside the place it is for. Unless it becomes the file, it is
/// deleted, however the download ended.
struct Partial(Option<Unfinished>);

struct Unfinished {
    file: Option<File>,
    path: PathBuf,
    kept: bool,
}

impl Partial {
    fn beside(dest: &Path) -> io::Result<Self> {
        let path = dest.with_file_name(format!(".pylon-{}.part", random_hex()));
        let file = Some(File::create_new(&path)?);
        Ok(Self(Some(Unfinished {
            file,
            path,
            kept: false,
        })))
    }

    /// On an error it is deleted before this returns.
    fn write(mut self, bytes: &[u8]) -> io::Result<Self> {
        if let Some(mut it) = self.0.take() {
            if let Some(file) = &mut it.file {
                file.write_all(bytes)?;
            }
            self.0 = Some(it);
        }
        Ok(self)
    }

    /// On an error it is deleted before this returns.
    fn become_file(mut self, dest: &Path) -> io::Result<()> {
        if let Some(mut it) = self.0.take() {
            // Windows does not rename a file that is open.
            it.file = None;
            fs::rename(&it.path, dest)?;
            it.kept = true;
        }
        Ok(())
    }

    fn discard(mut self) {
        drop(self.0.take());
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        // Deleting a large file takes a while, and a request given up is dropped on a worker. A
        // runtime that is shutting down drops the closure instead of running it, which deletes the
        // file just as well.
        if let Some(unfinished) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn_blocking(move || drop(unfinished));
        }
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        self.file = None;
        if !self.kept {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// 32 hexadecimal digits that no two calls share.
pub(crate) fn random_hex() -> String {
    let part = || RandomState::new().hash_one(0u8);
    format!("{:016x}{:016x}", part(), part())
}
