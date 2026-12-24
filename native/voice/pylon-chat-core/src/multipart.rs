//! A `multipart/form-data` body that is read while it is sent.

use std::{
    fs::File,
    io::{self, Read},
    path::PathBuf,
    sync::Arc,
};

use bytes::Bytes;
use futures_util::stream::try_unfold;
use pylon_call_core::{BodyStream, auth::MAX_BODY_CHUNK};
use pylon_chat_api::{PendingUpload, UploadSource};

use crate::download::random_hex;

enum Piece {
    Memory(Bytes),
    File {
        path: PathBuf,
        /// The name it goes by, for what is said when it cannot be read.
        name: String,
        size: u64,
    },
}

/// A message's body: the JSON first, as the server wants it, then the files as `files[0]`,
/// `files[1]`, ... It can be read any number of times, and is the same each time.
pub(crate) struct Body {
    pieces: Vec<Piece>,
    pub content_type: String,
    pub length: u64,
    /// Makes the disk slow.
    #[cfg(test)]
    pub read_takes: std::time::Duration,
}

/// Follows the body on its way out.
pub(crate) trait Watch: Send + Sync + 'static {
    /// Called with how much is out once `sent` includes the next chunk, before that goes. An error
    /// ends the body there.
    fn next(&self, sent: u64, total: u64) -> io::Result<()>;

    /// Called when a file cannot be read, which ends the body too.
    fn failed(&self, why: &io::Error);
}

impl Body {
    pub fn new(payload: String, files: Vec<PendingUpload>) -> Self {
        let boundary = format!("pylon-{}", random_hex());
        let mut head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\n\
             Content-Type: application/json\r\n\r\n{payload}\r\n"
        );
        let mut pieces = Vec::new();
        for (index, file) in files.into_iter().enumerate() {
            head += &format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"files[{index}]\"; \
                 filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
                quoted(&file.filename),
                media_type(&file.content_type),
            );
            pieces.push(Piece::Memory(std::mem::take(&mut head).into()));
            pieces.push(match file.source {
                UploadSource::Path(path) => Piece::File {
                    path,
                    name: file.filename,
                    size: file.size,
                },
                UploadSource::Bytes(bytes) => Piece::Memory(Bytes::from_owner(bytes)),
            });
            head += "\r\n";
        }
        head += &format!("--{boundary}--\r\n");
        pieces.push(Piece::Memory(head.into()));
        let length = pieces
            .iter()
            .map(|piece| match piece {
                Piece::Memory(bytes) => bytes.len() as u64,
                Piece::File { size, .. } => *size,
            })
            .sum();
        Self {
            pieces,
            content_type: format!("multipart/form-data; boundary={boundary}"),
            length,
            #[cfg(test)]
            read_takes: std::time::Duration::ZERO,
        }
    }

    /// The body from its start. Files are read on the blocking pool, a chunk when it is asked for.
    pub fn stream(self: &Arc<Self>, watch: Arc<dyn Watch>) -> BodyStream {
        let from = Reader {
            body: Arc::clone(self),
            watch,
            piece: 0,
            at: 0,
            file: None,
            sent: 0,
        };
        Box::pin(try_unfold(from, Reader::next))
    }
}

struct Reader {
    body: Arc<Body>,
    watch: Arc<dyn Watch>,
    piece: usize,
    /// How much of the piece is out.
    at: u64,
    file: Option<File>,
    sent: u64,
}

impl Reader {
    async fn next(mut self) -> io::Result<Option<(Bytes, Self)>> {
        let body = Arc::clone(&self.body);
        while let Some(piece) = body.pieces.get(self.piece) {
            let (chunk, size) = match piece {
                Piece::Memory(bytes) => {
                    let from = self.at as usize;
                    let to = bytes.len().min(from + MAX_BODY_CHUNK);
                    (bytes.slice(from..to), bytes.len() as u64)
                }
                Piece::File { path, name, size } => {
                    let read = ReadChunk {
                        path: path.clone(),
                        size: *size,
                        at: self.at,
                        file: self.file.take(),
                    };
                    #[cfg(test)]
                    let takes = body.read_takes;
                    let read = tokio::task::spawn_blocking(move || {
                        #[cfg(test)]
                        std::thread::sleep(takes);
                        read.read()
                    });
                    let read = read
                        .await
                        .unwrap_or_else(|error| Err(io::Error::other(error)));
                    let (chunk, file) = read.map_err(|error| {
                        let error = io::Error::other(format!("\"{name}\": {error}"));
                        self.watch.failed(&error);
                        error
                    })?;
                    self.file = Some(file);
                    (chunk, *size)
                }
            };
            self.at += chunk.len() as u64;
            if self.at == size {
                self.piece += 1;
                self.at = 0;
                self.file = None;
            }
            if chunk.is_empty() {
                continue;
            }
            self.sent += chunk.len() as u64;
            self.watch.next(self.sent, body.length)?;
            return Ok(Some((chunk, self)));
        }
        Ok(None)
    }
}

/// One read of a file, which is opened with the first.
struct ReadChunk {
    path: PathBuf,
    size: u64,
    at: u64,
    file: Option<File>,
}

impl ReadChunk {
    /// Fails when the file is not of the size it was announced with, before its first byte is sent
    /// and again before its last.
    fn read(self) -> io::Result<(Bytes, File)> {
        let changed = || io::Error::other("the file changed after it was attached");
        let mut file = match self.file {
            Some(file) => file,
            None => File::open(&self.path)?,
        };
        let left = self.size - self.at;
        let mut chunk = vec![0; left.min(MAX_BODY_CHUNK as u64) as usize];
        if self.at == 0 && file.metadata()?.len() != self.size {
            return Err(changed());
        }
        file.read_exact(&mut chunk).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                changed()
            } else {
                error
            }
        })?;
        if chunk.len() as u64 == left && file.metadata()?.len() != self.size {
            return Err(changed());
        }
        Ok((chunk.into(), file))
    }
}

/// A file name between quotation marks, escaped as browsers do it.
fn quoted(name: &str) -> String {
    name.replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// The type, or the one for anything when it could not stand in a header.
fn media_type(text: &str) -> &str {
    let fits = text.contains('/') && text.bytes().all(|byte| (b' '..=b'~').contains(&byte));
    if fits {
        text
    } else {
        "application/octet-stream"
    }
}

#[cfg(test)]
#[path = "../tests/common/beat.rs"]
mod beat;

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use futures_util::StreamExt;

    use super::*;

    #[derive(Default)]
    struct Steps(Mutex<Vec<(u64, u64)>>);

    impl Watch for Steps {
        fn next(&self, sent: u64, total: u64) -> io::Result<()> {
            self.0.lock().unwrap().push((sent, total));
            Ok(())
        }

        fn failed(&self, why: &io::Error) {
            panic!("{why}");
        }
    }

    /// Each read of the file takes long enough to be seen for certain if it were made on the
    /// runtime's one thread.
    #[tokio::test]
    async fn a_slow_disk_does_not_hold_up_the_runtime() {
        let path = std::env::temp_dir().join(format!("pylon-chat-core-slow-{}", random_hex()));
        std::fs::write(&path, vec![1; 10 * MAX_BODY_CHUNK]).unwrap();
        let mut body = Body::new(
            "{}".into(),
            vec![PendingUpload {
                source: UploadSource::Path(path.clone()),
                filename: "slow".into(),
                content_type: "text/plain".into(),
                size: 10 * MAX_BODY_CHUNK as u64,
                description: String::new(),
                public: false,
            }],
        );
        body.read_takes = beat::CERTAINLY_SEEN;
        let body = Arc::new(body);
        beat::assert_nothing_held_up(async || {
            let steps = Arc::new(Steps::default());
            let mut stream = body.stream(Arc::clone(&steps) as Arc<dyn Watch>);
            let mut read = 0;
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.unwrap();
                assert!(chunk.len() <= MAX_BODY_CHUNK);
                read += chunk.len() as u64;
            }
            assert_eq!(read, body.length);
            assert_eq!(steps.0.lock().unwrap().last(), Some(&(read, read)));
        })
        .await;
        std::fs::remove_file(path).unwrap();
    }
}
