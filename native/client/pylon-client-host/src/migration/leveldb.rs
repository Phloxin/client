//! Read-only LevelDB reader that recovers the newest live value of every key in a folder.
//!
//! Files are only ever opened for reading. Corrupt blocks, truncated logs, and unreadable files
//! are skipped and counted in [`Store::damaged`] rather than failing the whole read or panicking.

use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::Path,
};

const MAX_FILE: u64 = 64 << 20;
const MAX_BLOCK: usize = 16 << 20;
const MAX_TABLE_DECOMPRESSED: usize = 64 << 20;
const LOG_BLOCK_SIZE: usize = 32 * 1024;

/// Live key-value pairs recovered from a LevelDB folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Store {
    pub live: HashMap<Vec<u8>, Vec<u8>>,
    /// Count of damaged or unreadable parts that were skipped.
    pub damaged: usize,
}

#[derive(Default)]
struct Found {
    newest: HashMap<Vec<u8>, (u64, Option<Vec<u8>>)>,
    damaged: usize,
}

impl Found {
    fn put(&mut self, key: &[u8], seq: u64, value: Option<&[u8]>) {
        let old = self.newest.get(key).map(|(seq, _)| *seq);
        if old.is_none_or(|old| seq >= old) {
            self.newest
                .insert(key.to_vec(), (seq, value.map(<[u8]>::to_vec)));
        }
    }
}

/// Active files named by `CURRENT` and its manifest. Files replaced by earlier compactions may
/// remain on disk with stale or deleted values and must be ignored when the manifest is intact.
struct Current {
    tables: HashSet<u64>,
    logs_from: u64,
    log_before: Option<u64>,
}

/// Reads every live key in the LevelDB folder `dir` without modifying any file on disk.
pub fn read(dir: &Path) -> io::Result<Store> {
    let mut found = Found::default();
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            found.damaged += 1;
            continue;
        };
        let path = entry.path();
        let number = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u64>().ok());
        let is_log = match path.extension().and_then(|e| e.to_str()) {
            Some("ldb" | "sst") => false,
            Some("log") => true,
            _ => continue,
        };
        if let Some(number) = number {
            files.push((number, is_log, path));
        }
    }
    files.sort();
    let current = current(dir);
    if let Some(current) = &current {
        files.retain(|(number, is_log, _)| match is_log {
            true => *number >= current.logs_from || current.log_before == Some(*number),
            false => current.tables.contains(number),
        });
        // Count distinct table numbers so duplicate `<N>.ldb` and `<N>.sst` files for the same
        // table number can neither underflow the subtraction nor mask a different missing table.
        let seen_tables: HashSet<u64> = files
            .iter()
            .filter(|(_, is_log, _)| !is_log)
            .map(|(number, _, _)| *number)
            .collect();
        found.damaged += current.tables.len().saturating_sub(seen_tables.len());
    } else if !files.is_empty() {
        // Without a valid manifest every file is read, which may resurrect deleted entries.
        found.damaged += 1;
    }
    for (_, is_log, path) in files {
        let read = file(&path).and_then(|bytes| match is_log {
            true => log(&bytes, |batch| write_batch(batch, &mut found)),
            false => table(&bytes, &mut found),
        });
        found.damaged += read.unwrap_or(1);
    }
    let live = found
        .newest
        .into_iter()
        .filter_map(|(k, (_, v))| Some((k, v?)))
        .collect();
    Ok(Store {
        live,
        damaged: found.damaged,
    })
}

fn file(path: &Path) -> Option<Vec<u8>> {
    let size = fs::metadata(path).ok()?.len();
    (size <= MAX_FILE).then(|| fs::read(path).ok())?
}

/// `CURRENT` names the manifest, a log of version edits describing the active tables and logs.
fn current(dir: &Path) -> Option<Current> {
    let name = String::from_utf8(file(&dir.join("CURRENT"))?).ok()?;
    let name = name.strip_suffix('\n')?;
    let name = name.strip_suffix('\r').unwrap_or(name);
    let suffix = name.strip_prefix("MANIFEST-")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut current = Current {
        tables: HashSet::new(),
        logs_from: 0,
        log_before: None,
    };
    let damaged = log(&file(&dir.join(name))?, |edit| {
        version_edit(edit, &mut current)
    })?;
    (damaged == 0).then_some(current)
}

fn version_edit(mut edit: &[u8], current: &mut Current) -> Option<()> {
    let from = &mut edit;
    let number = |from: &mut &[u8]| varint(from).map(|n| n as u64);
    let skip = |from: &mut &[u8]| varint(from).and_then(|n| take(from, n)).map(|_| ());
    while !from.is_empty() {
        match varint(from)? {
            1 => skip(from)?,
            2 => current.logs_from = number(from)?,
            3 | 4 => _ = number(from)?,
            5 => {
                number(from)?;
                skip(from)?;
            }
            6 => {
                number(from)?;
                current.tables.remove(&number(from)?);
            }
            7 => {
                number(from)?;
                current.tables.insert(number(from)?);
                number(from)?;
                skip(from)?;
                skip(from)?;
            }
            9 => {
                // LevelDB writes 0 to clear `prev_log_number`; valid log numbers start at 1.
                let prev = number(from)?;
                current.log_before = (prev != 0).then_some(prev);
            }
            _ => return None,
        }
    }
    Some(())
}

fn take<'a>(from: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, rest) = from.split_at_checked(n)?;
    *from = rest;
    Some(head)
}

fn u32_le(from: &mut &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(take(from, 4)?.try_into().ok()?))
}

fn varint(from: &mut &[u8]) -> Option<usize> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = take(from, 1)?[0];
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return usize::try_from(value).ok();
        }
    }
    None
}

fn crc_ok(stored: u32, parts: [&[u8]; 2]) -> bool {
    let mut crc = !0u32;
    for byte in parts.into_iter().flatten() {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82f6_3b78 & (crc & 1).wrapping_neg());
        }
    }
    (!crc).rotate_right(15).wrapping_add(0xa282_ead8) == stored
}

/// Reads 32 KiB log blocks of fragmented records. Returns the number of damaged spans encountered.
fn log(file: &[u8], mut each: impl FnMut(&[u8]) -> Option<()>) -> Option<usize> {
    let mut record = Vec::new();
    let mut open = false;
    let mut damaged = 0;
    for whole in file.chunks(LOG_BLOCK_SIZE) {
        let mut block = whole;
        while block.len() >= 7 {
            if block.iter().take(7).all(|b| *b == 0) {
                // Only clean trailing zero padding when no multi-fragment record is open is valid;
                // a zeroed gap mid-record or followed by non-zero bytes is corruption.
                if open || block.iter().any(|b| *b != 0) {
                    damaged += 1;
                    open = false;
                }
                block = &[];
                break;
            }
            let head = take(&mut block, 7)?;
            let stored = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
            let length = usize::from(u16::from_le_bytes([head[4], head[5]]));
            let data = take(&mut block, length).filter(|data| crc_ok(stored, [&head[6..], data]));
            // A full record is 1, its first part 2, a middle part 3, and the last part 4.
            let (Some(data), kind @ 1..=4) = (data, head[6]) else {
                // The end of a log may be half written; nothing after it in this block is sure.
                damaged += 1;
                open = false;
                block = &[];
                break;
            };
            let first = matches!(kind, 1 | 2);
            if first == open {
                // One record begins before the previous ended, or continues without a beginning.
                damaged += 1;
            }
            if first {
                record.clear();
                open = true;
            }
            if !open {
                continue;
            }
            record.extend_from_slice(data);
            if matches!(kind, 1 | 4) {
                open = false;
                if each(&record).is_none() {
                    damaged += 1;
                }
            }
        }
        // Fewer than seven bytes may be left as zero trailer at the end of a full 32 KiB block.
        if block.iter().any(|b| *b != 0) || (!block.is_empty() && whole.len() < LOG_BLOCK_SIZE) {
            damaged += 1;
        }
    }
    Some(damaged + usize::from(open))
}

fn write_batch(mut batch: &[u8], found: &mut Found) -> Option<()> {
    let seq = u64::from_le_bytes(take(&mut batch, 8)?.try_into().ok()?);
    let count = u32_le(&mut batch)?;
    for i in 0..count {
        let kind = take(&mut batch, 1)?[0];
        let n = varint(&mut batch)?;
        let key = take(&mut batch, n)?;
        let value = match kind {
            0 => None,
            1 => {
                let n = varint(&mut batch)?;
                Some(take(&mut batch, n)?)
            }
            _ => return None,
        };
        found.put(key, seq.saturating_add(u64::from(i)), value);
    }
    batch.is_empty().then_some(())
}

enum BlockError {
    Corrupt,
    BudgetExceeded,
}

/// Reads an SSTable (footer, index block, and data blocks). Returns how many data blocks failed,
/// or `None` if the table framing is corrupt or exceeds the cumulative decoded byte budget.
fn table(file: &[u8], found: &mut Found) -> Option<usize> {
    let mut footer = &file[file.len().checked_sub(48)?..];
    if footer[40..] != 0xdb47_7524_8b80_fb57u64.to_le_bytes() {
        return None;
    }
    let (_, _) = (varint(&mut footer)?, varint(&mut footer)?);
    let index = block(file, &mut footer, MAX_BLOCK).ok()?;
    let mut handles = Vec::new();
    entries(&index, |_, handle| {
        handles.push(handle.to_vec());
        Some(())
    })?;
    let mut total_decoded = index.len();
    let mut seen_handles = HashSet::with_capacity(handles.len());
    let mut damaged = 0;
    for handle in handles {
        let mut cursor = handle.as_slice();
        let Some((at, size)) = varint(&mut cursor).zip(varint(&mut cursor)) else {
            damaged += 1;
            continue;
        };
        if !seen_handles.insert((at, size)) {
            damaged += 1;
            continue;
        }
        let remaining = MAX_TABLE_DECOMPRESSED.saturating_sub(total_decoded);
        if remaining == 0 {
            return None;
        }
        let data = match block_at(file, at, size, remaining.min(MAX_BLOCK)) {
            Ok(data) => data,
            Err(BlockError::BudgetExceeded) => return None,
            Err(BlockError::Corrupt) => {
                damaged += 1;
                continue;
            }
        };
        total_decoded = total_decoded.checked_add(data.len())?;
        let parsed = entries(&data, |key, value| {
            let (key, tag) = key.split_last_chunk::<8>()?;
            let tag = u64::from_le_bytes(*tag);
            let value = match tag & 0xff {
                0 => None,
                1 => Some(value),
                _ => return None,
            };
            found.put(key, tag >> 8, value);
            Some(())
        });
        damaged += usize::from(parsed.is_none());
    }
    Some(damaged)
}

fn block(file: &[u8], handle: &mut &[u8], max_out: usize) -> Result<Vec<u8>, BlockError> {
    let (at, size) = varint(handle)
        .zip(varint(handle))
        .ok_or(BlockError::Corrupt)?;
    block_at(file, at, size, max_out)
}

fn block_at(file: &[u8], at: usize, size: usize, max_out: usize) -> Result<Vec<u8>, BlockError> {
    let mut rest = file.get(at..).ok_or(BlockError::Corrupt)?;
    let data = take(&mut rest, size).ok_or(BlockError::Corrupt)?;
    let kind = take(&mut rest, 1).ok_or(BlockError::Corrupt)?;
    let crc = u32_le(&mut rest).ok_or(BlockError::Corrupt)?;
    if !crc_ok(crc, [data, kind]) {
        return Err(BlockError::Corrupt);
    }
    match kind[0] {
        0 => {
            if data.len() > max_out {
                return Err(BlockError::BudgetExceeded);
            }
            Ok(data.to_vec())
        }
        1 => snappy(data, max_out),
        _ => Err(BlockError::Corrupt),
    }
}

/// Keys share prefixes with the preceding key; the restart array at the end is skipped.
fn entries(block: &[u8], mut each: impl FnMut(&[u8], &[u8]) -> Option<()>) -> Option<()> {
    let (body, count) = block.split_last_chunk::<4>()?;
    let restarts = usize::try_from(u32::from_le_bytes(*count))
        .ok()?
        .checked_mul(4)?;
    let mut body = &body[..body.len().checked_sub(restarts)?];
    let mut key = Vec::new();
    while !body.is_empty() {
        let (shared, own, value) = (varint(&mut body)?, varint(&mut body)?, varint(&mut body)?);
        if shared > key.len() {
            return None;
        }
        key.truncate(shared);
        key.extend_from_slice(take(&mut body, own)?);
        each(&key, take(&mut body, value)?)?;
    }
    Some(())
}

fn snappy(mut from: &[u8], max_out: usize) -> Result<Vec<u8>, BlockError> {
    let size = varint(&mut from).ok_or(BlockError::Corrupt)?;
    if size > MAX_BLOCK {
        return Err(BlockError::Corrupt);
    }
    if size > max_out {
        return Err(BlockError::BudgetExceeded);
    }
    let mut out = Vec::with_capacity(size);
    while !from.is_empty() {
        let tag = usize::from(take(&mut from, 1).ok_or(BlockError::Corrupt)?[0]);
        let little = |bytes: &[u8]| {
            bytes
                .iter()
                .rev()
                .fold(0usize, |n, b| n << 8 | usize::from(*b))
        };
        let (length, offset) = match tag & 3 {
            0 => {
                let mut length = tag >> 2;
                if length >= 60 {
                    length = little(take(&mut from, length - 59).ok_or(BlockError::Corrupt)?);
                }
                let literal_len = length.checked_add(1).ok_or(BlockError::Corrupt)?;
                out.extend_from_slice(take(&mut from, literal_len).ok_or(BlockError::Corrupt)?);
                if out.len() > size {
                    return Err(BlockError::Corrupt);
                }
                continue;
            }
            1 => (
                (tag >> 2 & 7) + 4,
                (tag >> 5) << 8 | little(take(&mut from, 1).ok_or(BlockError::Corrupt)?),
            ),
            2 => (
                (tag >> 2) + 1,
                little(take(&mut from, 2).ok_or(BlockError::Corrupt)?),
            ),
            _ => (
                (tag >> 2) + 1,
                little(take(&mut from, 4).ok_or(BlockError::Corrupt)?),
            ),
        };
        if offset == 0 || offset > out.len() || out.len() + length > size {
            return Err(BlockError::Corrupt);
        }
        for _ in 0..length {
            out.push(out[out.len() - offset]);
        }
    }
    if out.len() == size {
        Ok(out)
    } else {
        Err(BlockError::Corrupt)
    }
}

/// Decodes Chromium `localStorage` entries for `origin` (keys shaped `_<origin>\0<string>`, where
/// each string starts with a kind byte followed by UTF-16LE or Latin-1). Returns the decoded
/// key-value map and the count of entries for `origin` whose text encoding could not be decoded.
pub fn local_storage(store: &Store, origin: &str) -> (HashMap<String, String>, usize) {
    let prefix = [b"_", origin.as_bytes(), b"\0"].concat();
    let mut damaged = 0;
    let mut values = HashMap::new();
    for (key, value) in &store.live {
        let Some(key) = key.strip_prefix(prefix.as_slice()) else {
            continue;
        };
        match (text(key), text(value)) {
            (Some(key), Some(value)) => _ = values.insert(key, value),
            _ => damaged += 1,
        }
    }
    (values, damaged)
}

fn text(raw: &[u8]) -> Option<String> {
    let (kind, body) = raw.split_first()?;
    match kind {
        0 => {
            let (chunks, remainder) = body.as_chunks::<2>();
            if !remainder.is_empty() {
                return None;
            }
            let units: Vec<u16> = chunks.iter().copied().map(u16::from_le_bytes).collect();
            String::from_utf16(&units).ok()
        }
        1 => Some(body.iter().map(|b| char::from(*b)).collect()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_varint(out: &mut Vec<u8>, mut value: u64) {
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                break;
            }
        }
    }

    fn masked_crc(parts: [&[u8]; 2]) -> u32 {
        let mut crc = !0u32;
        for byte in parts.into_iter().flatten() {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0x82f6_3b78 & (crc & 1).wrapping_neg());
            }
        }
        (!crc).rotate_right(15).wrapping_add(0xa282_ead8)
    }

    fn append_block(file: &mut Vec<u8>, payload: &[u8], kind: u8) -> Vec<u8> {
        let offset = file.len() as u64;
        file.extend_from_slice(payload);
        file.push(kind);
        let crc = masked_crc([payload, &[kind]]);
        file.extend_from_slice(&crc.to_le_bytes());
        let mut handle = Vec::new();
        push_varint(&mut handle, offset);
        push_varint(&mut handle, payload.len() as u64);
        handle
    }

    fn encode_block_entries(items: &[(&[u8], &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (key, value) in items {
            push_varint(&mut out, 0);
            push_varint(&mut out, key.len() as u64);
            push_varint(&mut out, value.len() as u64);
            out.extend_from_slice(key);
            out.extend_from_slice(value);
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out
    }

    fn finish_table(file: &mut Vec<u8>, index_handle: &[u8]) {
        let mut footer = Vec::with_capacity(48);
        // Empty metaindex handle (offset=0, size=0).
        push_varint(&mut footer, 0);
        push_varint(&mut footer, 0);
        footer.extend_from_slice(index_handle);
        footer.resize(40, 0);
        footer.extend_from_slice(&0xdb47_7524_8b80_fb57u64.to_le_bytes());
        file.extend_from_slice(&footer);
    }

    /// Builds a compact Snappy stream that decompresses to `uncompressed_len` zero bytes.
    fn snappy_zeros(uncompressed_len: usize) -> Vec<u8> {
        let mut out = Vec::new();
        push_varint(&mut out, uncompressed_len as u64);
        if uncompressed_len == 0 {
            return out;
        }
        // Single literal zero byte: tag = ((len - 1) << 2) | 0 = 0.
        out.push(0);
        out.push(0);
        let mut remaining = uncompressed_len - 1;
        // Emit 2-byte offset copy commands of length 64 (offset = 1) until done.
        while remaining > 0 {
            let chunk = remaining.min(64);
            out.push((((chunk - 1) as u8) << 2) | 2);
            out.extend_from_slice(&1u16.to_le_bytes());
            remaining -= chunk;
        }
        out
    }

    #[test]
    fn table_counts_duplicate_index_handles_as_damaged_without_redecoding() {
        let mut internal_key = b"k".to_vec();
        internal_key.extend_from_slice(&((1u64 << 8) | 1).to_le_bytes());
        let data_block = encode_block_entries(&[(&internal_key, b"val")]);

        let mut file = Vec::new();
        let handle = append_block(&mut file, &data_block, 0);

        let index_entries: Vec<(&[u8], &[u8])> = vec![
            (b"a", handle.as_slice()),
            (b"b", handle.as_slice()),
            (b"c", handle.as_slice()),
        ];
        let index_block = encode_block_entries(&index_entries);
        let index_handle = append_block(&mut file, &index_block, 0);
        finish_table(&mut file, &index_handle);

        let mut found = Found::default();
        let damaged = table(&file, &mut found).unwrap();
        assert_eq!(damaged, 2);
        assert_eq!(
            found.newest.get(b"k".as_slice()),
            Some(&(1, Some(b"val".to_vec())))
        );
    }

    #[test]
    fn table_aborts_when_cumulative_decompressed_bytes_exceed_limit() {
        // Five distinct 16 MiB Snappy-compressed blocks total 80 MiB (> 64 MiB limit).
        let block_len = MAX_BLOCK;
        let compressed = snappy_zeros(block_len);
        assert!(compressed.len() < 1024 * 1024);

        let mut file = Vec::new();
        let mut handles = Vec::new();
        for _ in 0..5 {
            handles.push(append_block(&mut file, &compressed, 1));
        }
        let keys: [&[u8]; 5] = [b"b0", b"b1", b"b2", b"b3", b"b4"];
        let index_items: Vec<(&[u8], &[u8])> = keys
            .iter()
            .zip(handles.iter())
            .map(|(k, h)| (*k, h.as_slice()))
            .collect();
        let index_block = encode_block_entries(&index_items);
        let index_handle = append_block(&mut file, &index_block, 0);
        finish_table(&mut file, &index_handle);

        let mut found = Found::default();
        assert_eq!(table(&file, &mut found), None);
    }
}
