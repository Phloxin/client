//! Files waiting in the composer: the server's limits checked before any bytes go, their names,
//! order and visibility, and which files the program can show.
//!
//! The server enforces the limits too, but it rejects an oversized upload mid stream and drops the
//! connection, so the reason would be lost: they are checked before a send.

use pylon_chat_api::{AttachmentKind, PendingUpload, ServerLimits, UploadSource};
use pylon_markdown::clip_text;

/// How much of a text file the edit dialog shows.
pub const TEXT_PREVIEW_BYTES: u64 = 64 * 1024;
/// The description's counter shows from this share of its limit.
pub const DESCRIPTION_COUNTER_PERCENT: usize = 80;
/// The name of the file that a pasted text too long for one message becomes.
pub const LONG_TEXT_NAME: &str = "message.txt";

const NOT_CONNECTED: &str = "No server limits: not connected";

/// A size as people read it. Empty when it is not known.
pub fn format_bytes(bytes: impl Into<Option<u64>>) -> String {
    let Some(bytes) = bytes.into() else {
        return String::new();
    };
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let bytes = u128::from(bytes);
    let (divisor, unit) = if bytes < 1 << 20 {
        (1u128 << 10, "KB")
    } else if bytes < 1 << 30 {
        (1 << 20, "MB")
    } else {
        (1 << 30, "GB")
    };
    // Half goes up, in whole numbers so that no rounding of a float decides it.
    if bytes >= 100 * divisor {
        format!("{} {unit}", (bytes + divisor / 2) / divisor)
    } else {
        let tenths = (bytes * 10 + divisor / 2) / divisor;
        format!("{}.{} {unit}", tenths / 10, tenths % 10)
    }
}

/// A file offered to the composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFile {
    pub source: UploadSource,
    pub name: String,
    pub content_type: String,
    /// In bytes.
    pub size: u64,
}

/// A file waiting in the composer. It is private until its dialog says otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFile {
    /// Names it while it waits.
    pub id: u64,
    pub source: UploadSource,
    pub name: String,
    pub content_type: String,
    pub size: u64,
    pub description: String,
    pub public: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected {
    pub file: NewFile,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fit {
    pub accepted: Vec<NewFile>,
    pub rejected: Vec<Rejected>,
}

/// Splits `files` into the ones that fit beside the pending ones and the ones that would break a
/// limit of the server. An error when there are no limits, which is when we are not connected.
pub fn fit_attachments(
    limits: Option<&ServerLimits>,
    pending: &[PendingFile],
    files: Vec<NewFile>,
) -> Result<Fit, String> {
    let limits = limits.ok_or(NOT_CONNECTED)?;
    let mut count = pending.len();
    let mut total: u64 = pending.iter().map(|file| file.size).sum();
    let mut fit = Fit::default();
    for file in files {
        let reason = match (
            limits.attachment_bytes,
            limits.attachments_per_message,
            limits.message_upload_bytes,
        ) {
            (Some(max), _, _) if file.size > max => Some(format!(
                "{} is {}; files can be at most {}.",
                file.name,
                format_bytes(file.size),
                format_bytes(max)
            )),
            (_, Some(max), _) if count >= max => {
                Some(format!("A message can carry at most {max} files."))
            }
            (_, _, Some(max)) if total.saturating_add(file.size) > max => Some(format!(
                "{} would take this message past the {} upload limit.",
                file.name,
                format_bytes(max)
            )),
            _ => None,
        };
        match reason {
            Some(reason) => fit.rejected.push(Rejected { file, reason }),
            None => {
                count += 1;
                total = total.saturating_add(file.size);
                fit.accepted.push(file);
            }
        }
    }
    Ok(fit)
}

/// What to tell the user about the files that were turned away.
pub fn rejection_notice(rejected: &[Rejected]) -> Option<String> {
    match rejected {
        [] => None,
        [one] => Some(format!("Couldn't attach file: {}", one.reason)),
        [first, ..] => Some(format!(
            "{} files weren't attached. {}",
            rejected.len(),
            first.reason
        )),
    }
}

/// Why the server would refuse `name` as a file's name. A blank name is refused too: it would
/// leave the file with nothing to show. Characters are code points.
pub fn check_attachment_name(limits: Option<&ServerLimits>, name: &str) -> Result<(), String> {
    let limits = limits.ok_or(NOT_CONNECTED)?;
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("The file needs a name.".to_owned());
    }
    match limits.attachment_filename_chars {
        Some(max) if trimmed.chars().count() > max => {
            Err(format!("The name can be at most {max} characters."))
        }
        _ => Ok(()),
    }
}

pub fn check_attachment_description(
    limits: Option<&ServerLimits>,
    description: &str,
) -> Result<(), String> {
    let limits = limits.ok_or(NOT_CONNECTED)?;
    match limits.attachment_description_chars {
        Some(max) if description.chars().count() > max => {
            Err(format!("The description can be at most {max} characters."))
        }
        _ => Ok(()),
    }
}

/// Whether the description's counter shows.
pub fn show_description_counter(chars: usize, max: usize) -> bool {
    chars.saturating_mul(100) >= max.saturating_mul(DESCRIPTION_COUNTER_PERCENT)
}

/// Whether the dialog shows only the start of a text file.
pub fn preview_is_truncated(size: u64) -> bool {
    size > TEXT_PREVIEW_BYTES
}

/// How much of the per message file count and upload size is used. A maximum is `None` when the
/// server named none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub count: usize,
    pub max_count: Option<usize>,
    pub bytes: u64,
    pub max_bytes: Option<u64>,
}

pub fn attachment_usage(
    limits: Option<&ServerLimits>,
    pending: &[PendingFile],
) -> Result<Usage, String> {
    let limits = limits.ok_or(NOT_CONNECTED)?;
    Ok(Usage {
        count: pending.len(),
        max_count: limits.attachments_per_message,
        bytes: pending.iter().map(|file| file.size).sum(),
        max_bytes: limits.message_upload_bytes,
    })
}

/// `items` with the one at `from` moved to `to`, which is held inside the list. `None` when
/// nothing moves: there is no such item, or it is there already.
pub fn move_attachment<T: Clone>(items: &[T], from: Option<usize>, to: isize) -> Option<Vec<T>> {
    let from = from.filter(|&from| from < items.len())?;
    let to = usize::try_from(to).unwrap_or(0).min(items.len() - 1);
    (from != to).then(|| {
        let mut next = items.to_vec();
        let item = next.remove(from);
        next.insert(to, item);
        next
    })
}

/// A name's base and its extension with the dot, or "". A name that starts with its only dot
/// (`.env`) is all name, and a trailing dot has nothing after it to call an extension.
pub fn split_file_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot < name.len() - 1 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// What follows the last dot, in lower case.
pub fn file_extension(name: &str) -> String {
    name.rfind('.')
        .map(|dot| name[dot + 1..].to_lowercase())
        .unwrap_or_default()
}

/// The extension a file's tile writes on its glyph.
pub fn extension_label(name: &str) -> Option<String> {
    let (_, ext) = split_file_name(name);
    let label: String = ext.chars().skip(1).take(4).collect();
    (!label.is_empty()).then(|| label.to_uppercase())
}

/// The name cut in the middle, with its extension whole, to the longest that `fits`.
pub fn fit_name(name: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(name) {
        return name.to_owned();
    }
    let (base, ext) = split_file_name(name);
    // `clip_text` cuts between the characters a person sees, so that no flag, family or keycap is
    // halved. It also drops white space at the end of what it keeps, which a name here keeps: each
    // such character is stood in for by a sign of the same length that joins nothing. Two more
    // characters at the end make it cut even where all of the base is to be kept.
    let mut solid: String = base
        .chars()
        .map(|c| match c.len_utf8() {
            _ if !(c.is_whitespace() || c == '\u{feff}') => c,
            1 => '_',
            2 => '·',
            _ => '…',
        })
        .collect();
    solid.push_str("__");
    let head = |kept: usize| {
        // Its `…` counts as one of the characters.
        let clipped = clip_text(&solid, kept + 1);
        let end = clipped.strip_suffix('…').map_or(base.len(), str::len);
        &base[..end.min(base.len())]
    };
    let cut = |kept: usize| format!("{}…{ext}", head(kept));
    let (mut low, mut high) = (0, base.chars().count());
    while low < high {
        let middle = (low + high).div_ceil(2);
        if fits(&cut(middle)) {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    cut(low)
}

/// What a pending file's tile shows: a picture, a film's first frame, or a glyph.
pub fn composer_kind(content_type: &str) -> AttachmentKind {
    if content_type.starts_with("image/") {
        AttachmentKind::Image
    } else if content_type.starts_with("video/") {
        AttachmentKind::Video
    } else {
        AttachmentKind::File
    }
}

/// How the file viewer shows a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Markdown,
    Text,
}

const MARKDOWN_EXTENSIONS: [&str; 4] = ["md", "markdown", "mdown", "mkd"];

/// Plain text formats worth showing. Uploaders often send these as `application/octet-stream`
/// (their system has no type for them), so the extension is the surer sign.
const TEXT_EXTENSIONS: &str = "txt log csv tsv ini cfg conf toml yaml yml json xml html htm css \
    scss js mjs cjs jsx ts tsx py rs go java kt c h cpp hpp cc cs rb php lua sh bash zsh ps1 bat \
    sql nix diff patch srt vtt env gitignore";

const TEXT_CONTENT_TYPES: [&str; 6] = [
    "application/json",
    "application/xml",
    "application/javascript",
    "application/x-sh",
    "application/x-yaml",
    "application/toml",
];

/// Whether the file viewer can show a file, and as what.
pub fn preview_kind(name: &str, content_type: &str) -> Option<PreviewKind> {
    let ext = file_extension(name);
    let kind = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if MARKDOWN_EXTENSIONS.contains(&ext.as_str()) || kind == "text/markdown" {
        return Some(PreviewKind::Markdown);
    }
    (TEXT_EXTENSIONS.split_whitespace().any(|text| text == ext)
        || kind.starts_with("text/")
        || TEXT_CONTENT_TYPES.contains(&kind.as_str()))
    .then_some(PreviewKind::Text)
}

/// The name a pasted picture gets.
pub fn pasted_image_name(now_ms: u64, content_type: &str) -> String {
    let ext = content_type
        .split_once('/')
        .map(|(_, ext)| ext)
        .filter(|ext| !ext.is_empty())
        .unwrap_or("png");
    format!("pasted-image-{now_ms}.{ext}")
}

/// One composer's pending files, in the order they will be sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingFiles {
    files: Vec<PendingFile>,
    next_id: u64,
}

impl PendingFiles {
    pub fn files(&self) -> &[PendingFile] {
        &self.files
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn get(&self, id: u64) -> Option<&PendingFile> {
        self.files.iter().find(|file| file.id == id)
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.files.iter().position(|file| file.id == id)
    }

    /// Takes the files that fit. Returns what to tell the user about the others.
    pub fn add(
        &mut self,
        limits: Option<&ServerLimits>,
        files: Vec<NewFile>,
    ) -> Result<Option<String>, String> {
        let fit = fit_attachments(limits, &self.files, files)?;
        for file in fit.accepted {
            self.next_id += 1;
            self.files.push(PendingFile {
                id: self.next_id,
                source: file.source,
                name: file.name,
                content_type: file.content_type,
                size: file.size,
                description: String::new(),
                public: false,
            });
        }
        Ok(rejection_notice(&fit.rejected))
    }

    /// Returns the file that takes the focus: the one after, else the one before. `None`: the
    /// message box takes it.
    pub fn remove(&mut self, id: u64) -> Option<u64> {
        let at = self.position(id)?;
        self.files.remove(at);
        self.files
            .get(at)
            .or_else(|| self.files.last())
            .map(|file| file.id)
    }

    /// Saves the edit dialog. The name is trimmed; nothing changes when either text is refused.
    pub fn edit(
        &mut self,
        limits: Option<&ServerLimits>,
        id: u64,
        name: &str,
        description: &str,
        public: bool,
    ) -> Result<(), String> {
        check_attachment_name(limits, name)?;
        check_attachment_description(limits, description)?;
        if let Some(file) = self.files.iter_mut().find(|file| file.id == id) {
            file.name = name.trim().to_owned();
            file.description = description.to_owned();
            file.public = public;
        }
        Ok(())
    }

    /// Moves a file to a place in the order. False when nothing moved.
    pub fn move_to(&mut self, id: u64, to: isize) -> bool {
        match move_attachment(&self.files, self.position(id), to) {
            Some(files) => {
                self.files = files;
                true
            }
            None => false,
        }
    }

    /// Puts files back that were taken for a send which did not happen, each as it was, before those
    /// that wait by now. The ones that wait stay; of the others those come back that fit beside them.
    /// Returns what came back, and what to tell the user about the rest.
    pub fn put_back(
        &mut self,
        limits: Option<&ServerLimits>,
        files: Vec<PendingFile>,
    ) -> (Vec<PendingFile>, Option<String>) {
        let mut held = self.files.clone();
        let mut back = Vec::new();
        let mut rejected = Vec::new();
        for mut file in files {
            let offered = NewFile {
                source: file.source.clone(),
                name: file.name.clone(),
                content_type: file.content_type.clone(),
                size: file.size,
            };
            // They fitted once. Where no limit is known, none is broken.
            let mut fit = fit_attachments(limits, &held, vec![offered]).unwrap_or_default();
            if !fit.rejected.is_empty() {
                rejected.append(&mut fit.rejected);
                continue;
            }
            // Their numbers stay theirs, but in a list that was made anew since.
            if self.get(file.id).is_some() {
                self.next_id += 1;
                file.id = self.next_id;
            }
            self.next_id = self.next_id.max(file.id);
            held.push(file.clone());
            back.push(file);
        }
        self.files.splice(0..0, back.iter().cloned());
        (back, rejection_notice(&rejected))
    }

    /// Takes away those of `files` that wait here unchanged. False when there is none.
    pub fn take_unchanged(&mut self, files: &[PendingFile]) -> bool {
        let before = self.files.len();
        self.files.retain(|held| !files.contains(held));
        self.files.len() != before
    }

    /// Empties the list into what a send takes.
    pub fn take_uploads(&mut self) -> Vec<PendingUpload> {
        self.files
            .drain(..)
            .map(|file| PendingUpload {
                source: file.source,
                filename: file.name,
                content_type: file.content_type,
                size: file.size,
                description: file.description,
                public: file.public,
            })
            .collect()
    }
}
