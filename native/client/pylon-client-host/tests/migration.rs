use std::{
    collections::HashSet,
    ffi::OsString,
    fs, panic,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit as AeadKeyInit},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use cbc::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use pylon_client_host::{
    keychain::{BOOKMARKS_FILE, PASSWORD_MAX_BYTES},
    migration::{
        ELECTRON_LOCAL_STORAGE_ORIGIN, LOCAL_STATE_FILE, LoadOutcome, MIGRATION_FILE,
        MigrationDecision, MigrationPhase, MigrationState, NATIVE_SETTINGS_FILE, SERVERS_FILE,
        discover_in_candidates, leveldb, linux_electron_candidates, plan_migration,
        servers::{
            MigratedPassword, ServersError, decrypt_linux_aes128_cbc, decrypt_windows_v10_with_key,
            deterministic_fallback_id, extract_windows_local_state_dpapi_blob, parse_servers_array,
            read_servers_linux_with_v11_lookup, read_servers_windows_with_dpapi,
        },
        windows_electron_candidates,
    },
};
use zeroize::Zeroizing;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "pylon-migration-test-{}-{label}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_leveldb_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("leveldb")
        .join("electron_profile")
}

fn copy_dir_files(src: &Path, dst: &Path) {
    let _ = fs::remove_dir_all(dst);
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), dst.join(entry.file_name())).unwrap();
    }
}

fn snapshot_dir(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| {
            let e = e.unwrap();
            (
                e.file_name().to_string_lossy().into_owned(),
                fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    entries.sort();
    entries
}

fn masked_crc32c(parts: &[&[u8]]) -> u32 {
    let mut crc = !0u32;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0x82f6_3b78 & (crc & 1).wrapping_neg());
            }
        }
    }
    (!crc).rotate_right(15).wrapping_add(0xa282_ead8)
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            out.push(byte | 0x80);
        } else {
            out.push(byte);
            break;
        }
    }
}

fn frame_log_record(kind: u8, data: &[u8]) -> Vec<u8> {
    let crc = masked_crc32c(&[&[kind], data]);
    let mut out = Vec::with_capacity(7 + data.len());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u16).to_le_bytes());
    out.push(kind);
    out.extend_from_slice(data);
    out
}

fn encode_write_batch(seq: u64, key: &[u8], value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.push(1); // put
    push_varint(&mut out, key.len() as u64);
    out.extend_from_slice(key);
    push_varint(&mut out, value.len() as u64);
    out.extend_from_slice(value);
    out
}

fn encode_sstable_with_raw_block(raw_payload: &[u8], compression_kind: u8) -> Vec<u8> {
    let mut file = Vec::new();
    let data_offset = file.len() as u64;
    let data_size = raw_payload.len() as u64;
    let data_crc = masked_crc32c(&[raw_payload, &[compression_kind]]);
    file.extend_from_slice(raw_payload);
    file.push(compression_kind);
    file.extend_from_slice(&data_crc.to_le_bytes());

    let mut data_handle = Vec::new();
    push_varint(&mut data_handle, data_offset);
    push_varint(&mut data_handle, data_size);

    // Empty metaindex block: 0 restarts (4 bytes count = 0).
    let meta_raw = 0u32.to_le_bytes();
    let meta_offset = file.len() as u64;
    let meta_crc = masked_crc32c(&[&meta_raw, &[0]]);
    file.extend_from_slice(&meta_raw);
    file.push(0);
    file.extend_from_slice(&meta_crc.to_le_bytes());
    let mut meta_handle = Vec::new();
    push_varint(&mut meta_handle, meta_offset);
    push_varint(&mut meta_handle, meta_raw.len() as u64);

    // Single-entry index block pointing to the data block.
    let mut index_raw = Vec::new();
    push_varint(&mut index_raw, 0); // shared
    push_varint(&mut index_raw, 1); // own
    push_varint(&mut index_raw, data_handle.len() as u64);
    index_raw.push(b'z');
    index_raw.extend_from_slice(&data_handle);
    index_raw.extend_from_slice(&0u32.to_le_bytes()); // restart[0]
    index_raw.extend_from_slice(&1u32.to_le_bytes()); // num_restarts = 1

    let index_offset = file.len() as u64;
    let index_crc = masked_crc32c(&[&index_raw, &[0]]);
    file.extend_from_slice(&index_raw);
    file.push(0);
    file.extend_from_slice(&index_crc.to_le_bytes());
    let mut index_handle = Vec::new();
    push_varint(&mut index_handle, index_offset);
    push_varint(&mut index_handle, index_raw.len() as u64);

    let mut footer = Vec::with_capacity(48);
    footer.extend_from_slice(&meta_handle);
    footer.extend_from_slice(&index_handle);
    footer.resize(40, 0);
    footer.extend_from_slice(&0xdb47_7524_8b80_fb57u64.to_le_bytes());
    file.extend_from_slice(&footer);
    file
}

fn encode_single_entry_block(key: &[u8], seq: u64, value: &[u8]) -> Vec<u8> {
    let mut ikey = Vec::with_capacity(key.len() + 8);
    ikey.extend_from_slice(key);
    ikey.extend_from_slice(&((seq << 8) | 1).to_le_bytes());

    let mut raw = Vec::new();
    push_varint(&mut raw, 0);
    push_varint(&mut raw, ikey.len() as u64);
    push_varint(&mut raw, value.len() as u64);
    raw.extend_from_slice(&ikey);
    raw.extend_from_slice(value);
    raw.extend_from_slice(&0u32.to_le_bytes()); // restart[0]
    raw.extend_from_slice(&1u32.to_le_bytes()); // num_restarts
    raw
}

fn manifest_add_table(level: u64, number: u64) -> Vec<u8> {
    let mut edit = Vec::new();
    push_varint(&mut edit, 7);
    push_varint(&mut edit, level);
    push_varint(&mut edit, number);
    push_varint(&mut edit, 100);
    push_varint(&mut edit, 1);
    edit.push(b'a');
    push_varint(&mut edit, 1);
    edit.push(b'z');
    edit
}

fn encrypt_linux_aes128_cbc(plaintext: &[u8], passphrase: &[u8]) -> Vec<u8> {
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(passphrase, b"saltysalt", 1, &mut key);
    let iv = [b' '; 16];
    let mut buf = vec![0u8; plaintext.len() + 16];
    let encrypted = cbc::Encryptor::<aes::Aes128>::new_from_slices(&key, &iv)
        .unwrap()
        .encrypt_padded_b2b::<Pkcs7>(plaintext, &mut buf)
        .unwrap();
    encrypted.to_vec()
}

struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

// ---------------------------------------------------------------------------
// LevelDB reader tests
// ---------------------------------------------------------------------------

#[test]
fn leveldb_reads_committed_fixture_read_only_with_snappy_and_multi_fragment_log() {
    let dir = fixture_leveldb_dir();
    let before = snapshot_dir(&dir);

    let store = leveldb::read(&dir).unwrap();
    assert_eq!(store.damaged, 0);
    // Reading must never mutate any file on disk.
    assert_eq!(before, snapshot_dir(&dir));

    let (ls, bad) = leveldb::local_storage(&store, ELECTRON_LOCAL_STORAGE_ORIGIN);
    assert_eq!(bad, 0);

    // Keys from Snappy-compressed 000005.ldb, uncompressed 000008.sst, prev_log 000006.log,
    // and active multi-fragment 000007.log.
    assert_eq!(ls.get("app-theme").map(String::as_str), Some("dark"));
    assert_eq!(
        ls.get("unicodeKey").map(String::as_str),
        Some("Pylon café 🎧")
    );
    assert_eq!(
        ls.get("overriddenInLog").map(String::as_str),
        Some("fresh-log-val")
    );
    assert_eq!(
        ls.get("fromPrevLog").map(String::as_str),
        Some("prev-log-value")
    );
    assert_eq!(ls.get("fromSst").map(String::as_str), Some("sst-value"));
    assert_eq!(ls.get("largeMultiFragment").map(String::len), Some(36_000));
    assert!(
        ls.get("appearanceSettings")
            .is_some_and(|v| v.contains("repeated-pattern-repeated-pattern-"))
    );

    // Tombstoned keys and entries from replaced files must not be present.
    assert!(!ls.contains_key("deletedInLog"));
    assert!(!ls.contains_key("deletedInSst"));
    assert!(!ls.contains_key("obsoleteKey"));
    assert!(!ls.contains_key("oldLogKey"));
    assert_eq!(ls.len(), 7);

    // Other origins exist in the store but are excluded from `file://`.
    let (yt, yt_bad) = leveldb::local_storage(&store, "https://www.youtube.com");
    assert_eq!(yt_bad, 0);
    assert_eq!(
        yt.get("yt-player-volume").map(String::as_str),
        Some(r#"{"data":"50"}"#)
    );
    let (dev, dev_bad) = leveldb::local_storage(&store, "http://localhost:5173");
    assert_eq!(dev_bad, 0);
    assert_eq!(dev.get("app-theme").map(String::as_str), Some("dev-light"));
}

#[test]
fn leveldb_snappy_decodes_extended_literals_and_all_copy_tag_widths() {
    // Build a valid data block and compress it manually with:
    // - literal with 1-byte extended length (> 60 bytes)
    // - copy-1 with overlapping RLE repetition (offset < length)
    // - copy-2 (2-byte offset)
    // - copy-4 (4-byte offset)
    let mut expected_value = Vec::new();
    expected_value.extend_from_slice(&b"0123456789abcdef".repeat(5)); // 80 bytes
    expected_value.extend_from_slice(&b"abcd".repeat(3)); // 12 bytes (RLE copy-1)
    expected_value.extend_from_slice(b"01234567"); // copy-2 back to start
    expected_value.extend_from_slice(b"89abcdef"); // copy-4 back to offset 8
    let raw_block = encode_single_entry_block(b"snappy-key", 1, &expected_value);

    // Find offsets of our segments inside `raw_block`:
    let val_start = raw_block
        .windows(16)
        .position(|w| w == b"0123456789abcdef")
        .unwrap();
    let prefix_len = val_start + 80 + 4; // up through first "abcd"

    let mut snappy = Vec::new();
    push_varint(&mut snappy, raw_block.len() as u64);

    // 1. Extended literal (length > 60) covering header + 80 bytes + "abcd".
    let lit1 = &raw_block[..prefix_len];
    assert!(lit1.len() > 60 && lit1.len() <= 256);
    snappy.push(60 << 2); // 1-byte length follows
    snappy.push((lit1.len() - 1) as u8);
    snappy.extend_from_slice(lit1);

    // 2. Copy-1 overlapping RLE: offset = 4, length = 8 ("abcdabcd").
    let tag_copy1 = 1 | ((8 - 4) << 2);
    snappy.push(tag_copy1);
    snappy.push(4);

    // 3. Copy-2: copy "01234567" (length 8) from `val_start`.
    let out_pos_before_copy2 = prefix_len + 8;
    let off2 = (out_pos_before_copy2 - val_start) as u16;
    snappy.push(2 | ((8 - 1) << 2));
    snappy.extend_from_slice(&off2.to_le_bytes());

    // 4. Copy-4: copy "89abcdef" (length 8) from `val_start + 8`.
    let out_pos_before_copy4 = out_pos_before_copy2 + 8;
    let off4 = (out_pos_before_copy4 - (val_start + 8)) as u32;
    snappy.push(3 | ((8 - 1) << 2));
    snappy.extend_from_slice(&off4.to_le_bytes());

    // 5. Trailing short literal for restart array (8 bytes).
    let tail = &raw_block[out_pos_before_copy4 + 8..];
    assert_eq!(tail.len(), 8);
    snappy.push(((tail.len() - 1) as u8) << 2);
    snappy.extend_from_slice(tail);

    let dir = TempDir::new("snappy-tags");
    let sst = encode_sstable_with_raw_block(&snappy, 1);
    fs::write(dir.path().join("000005.ldb"), sst).unwrap();
    fs::write(dir.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &manifest_add_table(0, 5)),
    )
    .unwrap();

    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 0);
    assert_eq!(
        store.live.get(b"snappy-key".as_slice()),
        Some(&expected_value)
    );
}

#[test]
fn leveldb_reads_three_fragment_log_record_spanning_middle_block() {
    let dir = TempDir::new("three-fragments");
    let value = vec![b'm'; 70_000];
    let batch = encode_write_batch(1, b"big", &value);

    // Split `batch` into FIRST (fills block 0), MIDDLE (fills block 1), and LAST (block 2).
    let chunk_cap = 32 * 1024 - 7;
    let (p1, rest) = batch.split_at(chunk_cap);
    let (p2, p3) = rest.split_at(chunk_cap);
    assert!(!p3.is_empty());

    let mut log = Vec::new();
    log.extend_from_slice(&frame_log_record(2, p1));
    log.extend_from_slice(&frame_log_record(3, p2));
    log.extend_from_slice(&frame_log_record(4, p3));

    fs::write(dir.path().join("000003.log"), log).unwrap();
    fs::write(dir.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 3]),
    )
    .unwrap();

    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 0);
    assert_eq!(store.live.get(b"big".as_slice()), Some(&value));
}

#[test]
fn leveldb_single_faults_preserve_intact_keys_and_count_damage() {
    let work = TempDir::new("single-faults");
    let real = leveldb::read(&fixture_leveldb_dir()).unwrap();

    // Unreadable SSTable (replaced with a directory) leaves remaining files readable.
    copy_dir_files(&fixture_leveldb_dir(), work.path());
    let ldb = work.path().join("000005.ldb");
    fs::remove_file(&ldb).unwrap();
    fs::create_dir(&ldb).unwrap();
    let store = leveldb::read(work.path()).unwrap();
    assert!(store.damaged > 0);
    assert!(!store.live.is_empty());

    // Missing CURRENT falls back to reading all files and counts damage.
    copy_dir_files(&fixture_leveldb_dir(), work.path());
    fs::remove_file(work.path().join("CURRENT")).unwrap();
    let store = leveldb::read(work.path()).unwrap();
    assert!(store.damaged > 0);
    assert!(store.live.len() >= real.live.len());

    // Individual log fragment faults.
    let good = frame_log_record(1, &encode_write_batch(1, b"a", b"1"));
    let second = encode_write_batch(2, b"b", b"2");
    let (b1, b2) = second.split_at(9);

    let cases: [(&str, Vec<u8>); 5] = [
        (
            "cut after first part",
            [good.as_slice(), &frame_log_record(2, b1)].concat(),
        ),
        (
            "last part without first",
            [good.as_slice(), &frame_log_record(4, b2)].concat(),
        ),
        (
            "unknown kind",
            [good.as_slice(), &frame_log_record(7, b1)].concat(),
        ),
        (
            "new record inside open record",
            [frame_log_record(2, b1).as_slice(), &good].concat(),
        ),
        ("half header", [good.as_slice(), &good[..4]].concat()),
    ];

    for (name, log_bytes) in cases {
        let case_dir = TempDir::new("single-fault-log");
        fs::write(case_dir.path().join("000003.log"), log_bytes).unwrap();
        fs::write(case_dir.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
        fs::write(
            case_dir.path().join("MANIFEST-000001"),
            frame_log_record(1, &[2, 3]),
        )
        .unwrap();
        let store = leveldb::read(case_dir.path()).unwrap();
        assert_eq!(store.damaged, 1, "expected 1 damaged span for {name}");
        assert_eq!(store.live.len(), 1, "expected intact record for {name}");
        assert_eq!(
            store.live.get(b"a".as_slice()),
            Some(&b"1".to_vec()),
            "{name}"
        );
    }
}

#[test]
fn leveldb_duplicate_ldb_and_sst_same_number_does_not_underflow_or_hide_missing_table() {
    // Both 000005.ldb and 000005.sst exist for table 5, and only table 5 is listed.
    let dir = TempDir::new("dup-ldb-sst");
    let sst_a = encode_sstable_with_raw_block(&encode_single_entry_block(b"k1", 1, b"v1"), 0);
    let sst_b = encode_sstable_with_raw_block(&encode_single_entry_block(b"k2", 2, b"v2"), 0);
    fs::write(dir.path().join("000005.ldb"), &sst_a).unwrap();
    fs::write(dir.path().join("000005.sst"), &sst_b).unwrap();
    fs::write(dir.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &manifest_add_table(0, 5)),
    )
    .unwrap();

    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 0);
    assert_eq!(store.live.get(b"k1".as_slice()), Some(&b"v1".to_vec()));
    assert_eq!(store.live.get(b"k2".as_slice()), Some(&b"v2".to_vec()));

    // Now manifest expects tables {5, 6}, 000005.{ldb,sst} both exist, and table 6 is missing.
    // Must still count table 6 as missing (`damaged == 1`) rather than letting the duplicate mask it.
    let mut edit = manifest_add_table(0, 5);
    edit.extend_from_slice(&manifest_add_table(0, 6));
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &edit),
    )
    .unwrap();

    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 1);
    assert_eq!(store.live.get(b"k1".as_slice()), Some(&b"v1".to_vec()));
}

#[test]
fn leveldb_zero_padding_counts_damage_when_record_open_or_nonzero_bytes_follow() {
    let good = frame_log_record(1, &encode_write_batch(1, b"ok", b"yes"));

    // 1. Clean trailing zero padding when no record is open -> 0 damage.
    let dir_clean = TempDir::new("zero-pad-clean");
    let mut clean_log = good.clone();
    clean_log.resize(32 * 1024, 0);
    fs::write(dir_clean.path().join("000003.log"), clean_log).unwrap();
    fs::write(dir_clean.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
    fs::write(
        dir_clean.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 3]),
    )
    .unwrap();
    let store = leveldb::read(dir_clean.path()).unwrap();
    assert_eq!(store.damaged, 0);
    assert_eq!(store.live.get(b"ok".as_slice()), Some(&b"yes".to_vec()));

    // 2. Seven+ leading zero bytes followed by non-zero bytes in the same block -> counts damage.
    let dir_nonzero = TempDir::new("zero-pad-nonzero");
    let mut nonzero_log = good.clone();
    nonzero_log.extend_from_slice(&[0u8; 16]);
    nonzero_log.extend_from_slice(&frame_log_record(1, &encode_write_batch(2, b"after", b"2")));
    fs::write(dir_nonzero.path().join("000003.log"), nonzero_log).unwrap();
    fs::write(dir_nonzero.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
    fs::write(
        dir_nonzero.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 3]),
    )
    .unwrap();
    let store = leveldb::read(dir_nonzero.path()).unwrap();
    assert_eq!(store.damaged, 1);
    assert_eq!(store.live.get(b"ok".as_slice()), Some(&b"yes".to_vec()));

    // 3. Zero-padded remainder of block while a FIRST fragment is open, followed in the next
    // 32 KiB block by a LAST fragment -> counts damage and must not splice the fragments.
    let dir_open = TempDir::new("zero-pad-open");
    let split_batch = encode_write_batch(2, b"spliced", b"should-not-complete");
    let (p1, p2) = split_batch.split_at(10);
    let mut open_log = good.clone();
    open_log.extend_from_slice(&frame_log_record(2, p1));
    open_log.resize(32 * 1024, 0);
    open_log.extend_from_slice(&frame_log_record(4, p2));
    fs::write(dir_open.path().join("000003.log"), open_log).unwrap();
    fs::write(dir_open.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
    fs::write(
        dir_open.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 3]),
    )
    .unwrap();
    let store = leveldb::read(dir_open.path()).unwrap();
    assert!(store.damaged >= 2);
    assert_eq!(store.live.get(b"ok".as_slice()), Some(&b"yes".to_vec()));
    assert!(!store.live.contains_key(b"spliced".as_slice()));
}

#[test]
fn leveldb_write_batch_with_trailing_bytes_counts_damage() {
    let dir = TempDir::new("batch-trailing");
    let mut batch = encode_write_batch(1, b"k", b"v");
    batch.extend_from_slice(b"trailing-garbage");
    fs::write(dir.path().join("000003.log"), frame_log_record(1, &batch)).unwrap();
    fs::write(dir.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 3]),
    )
    .unwrap();

    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 1);
    assert_eq!(store.live.get(b"k".as_slice()), Some(&b"v".to_vec()));
}

#[test]
fn leveldb_zero_numbered_log_ignored_when_prev_log_absent_or_cleared() {
    let dir = TempDir::new("zero-log");
    fs::write(
        dir.path().join("000000.log"),
        frame_log_record(1, &encode_write_batch(1, b"ghost", b"stale")),
    )
    .unwrap();
    fs::write(
        dir.path().join("000003.log"),
        frame_log_record(1, &encode_write_batch(2, b"prev", b"from-3")),
    )
    .unwrap();
    fs::write(
        dir.path().join("000005.log"),
        frame_log_record(1, &encode_write_batch(3, b"cur", b"from-5")),
    )
    .unwrap();
    fs::write(dir.path().join("CURRENT"), "MANIFEST-000001\n").unwrap();

    // Case 1: logs_from = 5, no prev_log_number edit -> 000000.log and 000003.log ignored.
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 5]),
    )
    .unwrap();
    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 0);
    assert_eq!(store.live.get(b"cur".as_slice()), Some(&b"from-5".to_vec()));
    assert!(!store.live.contains_key(b"ghost".as_slice()));
    assert!(!store.live.contains_key(b"prev".as_slice()));

    // Case 2: logs_from = 5, prev_log_number = 0 (cleared) -> 000000.log still ignored.
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 5, 9, 0]),
    )
    .unwrap();
    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 0);
    assert!(!store.live.contains_key(b"ghost".as_slice()));

    // Case 3: logs_from = 5, prev_log_number = 3 -> 000003.log read, 000000.log still ignored.
    fs::write(
        dir.path().join("MANIFEST-000001"),
        frame_log_record(1, &[2, 5, 9, 3]),
    )
    .unwrap();
    let store = leveldb::read(dir.path()).unwrap();
    assert_eq!(store.damaged, 0);
    assert_eq!(
        store.live.get(b"prev".as_slice()),
        Some(&b"from-3".to_vec())
    );
    assert!(!store.live.contains_key(b"ghost".as_slice()));
}

#[test]
fn leveldb_corruption_fuzz_never_panics() {
    let work = TempDir::new("fuzz");
    let mut rng = XorShift64(0x9e37_79b9_7f4a_7c15);

    for i in 0..400 {
        copy_dir_files(&fixture_leveldb_dir(), work.path());
        let mut files: Vec<_> = fs::read_dir(work.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        let target = &files[rng.below(files.len())];
        let mut bytes = fs::read(target).unwrap();
        if !bytes.is_empty() {
            match i % 3 {
                0 => {
                    let n = rng.below(bytes.len());
                    bytes.truncate(n);
                }
                1 => {
                    let flips = 1 + rng.below(16);
                    for _ in 0..flips {
                        let at = rng.below(bytes.len());
                        bytes[at] = rng.next() as u8;
                    }
                }
                _ => {
                    let start = rng.below(bytes.len());
                    let end = (start + 4096).min(bytes.len());
                    bytes[start..end].fill(0);
                }
            }
            fs::write(target, bytes).unwrap();
        }

        let result = panic::catch_unwind(|| leveldb::read(work.path()));
        assert!(
            result.is_ok(),
            "leveldb::read panicked on corruption iteration {i}"
        );
        assert!(result.unwrap().is_ok());
    }
}

// ---------------------------------------------------------------------------
// servers.json parser & decryptor tests
// ---------------------------------------------------------------------------

#[test]
fn servers_plain_envelope_parses_trims_fallbacks_and_classifies_passwords() {
    let dir = TempDir::new("servers-plain");
    let exact_max_pw = "a".repeat(PASSWORD_MAX_BYTES);
    let over_max_pw = "é".repeat(PASSWORD_MAX_BYTES / 2 + 1); // 2562 UTF-8 bytes
    let inner = serde_json::json!([
        {
            "id": "  srv-1  ",
            "nickname": "  Main Server  ",
            "host": "  chat.example.com:8443  ",
            "username": "  alice  ",
            "password": "  keep spaces  ",
            "icon": "data:image/png;base64,AAAA"
        },
        {
            "id": "srv-2",
            "nickname": "   ",
            "host": "voice.example.com",
            "username": "bob",
            "password": ""
        },
        {
            "id": "srv-max",
            "nickname": "MaxPw",
            "host": "max.example.com",
            "username": "carol",
            "password": exact_max_pw
        },
        {
            "id": "srv-too-long",
            "nickname": "TooLong",
            "host": "long.example.com",
            "username": "dave",
            "password": over_max_pw
        },
        {
            "id": "skip-host",
            "nickname": "NoHost",
            "host": "   ",
            "username": "eve",
            "password": "pw"
        },
        {
            "id": "skip-user",
            "nickname": "NoUser",
            "host": "ok.example.com",
            "username": "",
            "password": "pw"
        }
    ]);
    let envelope = serde_json::json!({ "plain": inner.to_string() });
    fs::write(dir.path().join(SERVERS_FILE), envelope.to_string()).unwrap();

    let loaded = read_servers_linux_with_v11_lookup(dir.path(), || Ok(Vec::new())).unwrap();
    assert_eq!(loaded.skipped_invalid, 2);
    assert_eq!(loaded.oversized_passwords, 1);
    assert_eq!(loaded.servers.len(), 4);

    assert_eq!(loaded.servers[0].bookmark.id, "srv-1");
    assert_eq!(loaded.servers[0].bookmark.nickname, "Main Server");
    assert_eq!(loaded.servers[0].bookmark.host, "chat.example.com:8443");
    assert_eq!(loaded.servers[0].bookmark.username, "alice");
    assert_eq!(loaded.servers[0].password.expose(), Some("  keep spaces  "));
    assert!(loaded.servers[0].password.is_storable());

    assert_eq!(loaded.servers[1].bookmark.nickname, "voice.example.com");
    assert!(loaded.servers[1].password.is_empty());

    assert!(loaded.servers[2].password.is_storable());
    assert!(loaded.servers[3].password.is_too_long());

    // Only storable passwords (non-empty and <= PASSWORD_MAX_BYTES) enter pending_keyring_ids.
    assert_eq!(loaded.pending_keyring_ids(), vec!["srv-1", "srv-max"]);
}

#[test]
fn servers_deterministic_fallback_ids_for_blank_and_duplicate_ids() {
    let raw = serde_json::json!([
        { "id": "", "nickname": "A", "host": "h1.example", "username": "u1", "password": "p1" },
        { "id": "   ", "nickname": "B", "host": "h1.example", "username": "u1", "password": "p2" },
        { "id": "dup-id", "nickname": "C", "host": "h2.example", "username": "u2", "password": "p3" },
        { "id": "dup-id", "nickname": "D", "host": "h2.example", "username": "u2", "password": "p4" }
    ])
    .to_string();

    let first = parse_servers_array(&raw).unwrap();
    let second = parse_servers_array(&raw).unwrap();

    let ids1: Vec<&str> = first
        .servers
        .iter()
        .map(|s| s.bookmark.id.as_str())
        .collect();
    let ids2: Vec<&str> = second
        .servers
        .iter()
        .map(|s| s.bookmark.id.as_str())
        .collect();

    // Stable across retries.
    assert_eq!(ids1, ids2);
    // First occurrence of "dup-id" keeps it; second occurrence gets a distinct deterministic ID.
    assert_eq!(ids1[2], "dup-id");
    assert_ne!(ids1[3], "dup-id");

    // All IDs are unique, non-empty, and fallback IDs use UUID v5 formatting.
    let unique: HashSet<&str> = ids1.iter().copied().collect();
    assert_eq!(unique.len(), 4);
    for &fallback in &[ids1[0], ids1[1], ids1[3]] {
        assert_eq!(fallback.len(), 36);
        assert_eq!(&fallback[14..15], "5");
    }

    // Explicit collision avoidance if a computed ID is already in `used_ids`.
    let mut used = HashSet::new();
    let base = deterministic_fallback_id(0, "h1.example", "u1", &used);
    used.insert(base.clone());
    let next = deterministic_fallback_id(0, "h1.example", "u1", &used);
    assert_ne!(base, next);
}

#[test]
fn servers_linux_v10_decrypts_peanuts_aes_128_cbc_payload() {
    let dir = TempDir::new("servers-linux-v10");
    let inner = r#"[{"id":"id-v10","nickname":"Linux","host":"pylon.example:8443","username":"ada","password":"v10-secret"}]"#;
    let mut payload = b"v10".to_vec();
    payload.extend_from_slice(&encrypt_linux_aes128_cbc(inner.as_bytes(), b"peanuts"));
    let envelope = serde_json::json!({ "data": BASE64_STANDARD.encode(&payload) });
    fs::write(dir.path().join(SERVERS_FILE), envelope.to_string()).unwrap();

    // Also verify low-level decrypt helper directly.
    let raw_plain = decrypt_linux_aes128_cbc(&payload[3..], b"peanuts").unwrap();
    assert_eq!(raw_plain.as_slice(), inner.as_bytes());

    let loaded = read_servers_linux_with_v11_lookup(dir.path(), || {
        panic!("v10 payload must not query Secret Service")
    })
    .unwrap();
    assert_eq!(loaded.servers.len(), 1);
    assert_eq!(loaded.servers[0].bookmark.id, "id-v10");
    assert_eq!(loaded.servers[0].password.expose(), Some("v10-secret"));
}

#[test]
fn servers_linux_v11_tries_secret_service_candidates_and_handles_unavailable_service() {
    let dir = TempDir::new("servers-linux-v11");
    let inner = r#"[{"id":"id-v11","nickname":"SecretSvc","host":"pylon.example","username":"grace","password":"v11-secret"}]"#;
    let secret_svc_key = b"keyring-master-passphrase";
    let mut payload = b"v11".to_vec();
    payload.extend_from_slice(&encrypt_linux_aes128_cbc(inner.as_bytes(), secret_svc_key));
    let envelope = serde_json::json!({ "data": BASE64_STANDARD.encode(&payload) });
    fs::write(dir.path().join(SERVERS_FILE), envelope.to_string()).unwrap();

    // First candidate is wrong; second matches and decrypts cleanly.
    let loaded = read_servers_linux_with_v11_lookup(dir.path(), || {
        Ok(vec![
            Zeroizing::new(b"wrong-chrome-key".to_vec()),
            Zeroizing::new(secret_svc_key.to_vec()),
        ])
    })
    .unwrap();
    assert_eq!(loaded.servers.len(), 1);
    assert_eq!(loaded.servers[0].password.expose(), Some("v11-secret"));

    // Unavailable Secret Service returns a non-panicking DecryptFailed error.
    let err = read_servers_linux_with_v11_lookup(dir.path(), || {
        Err(ServersError::DecryptFailed("no secret service".into()))
    })
    .unwrap_err();
    assert!(matches!(err, ServersError::DecryptFailed(_)));

    // If `plain` is also present in the envelope, decryption failure falls back to `plain`.
    let with_plain = serde_json::json!({
        "data": BASE64_STANDARD.encode(&payload),
        "plain": inner
    });
    fs::write(dir.path().join(SERVERS_FILE), with_plain.to_string()).unwrap();
    let fallback = read_servers_linux_with_v11_lookup(dir.path(), || {
        Err(ServersError::DecryptFailed("no secret service".into()))
    })
    .unwrap();
    assert_eq!(fallback.servers.len(), 1);
    assert_eq!(fallback.servers[0].bookmark.id, "id-v11");
}

#[test]
fn servers_windows_raw_dpapi_v10_aes_gcm_and_v20_graceful_error() {
    let dir = TempDir::new("servers-windows");
    let inner = r#"[{"id":"win-1","nickname":"Win","host":"win.example:8443","username":"linus","password":"win-secret"}]"#;

    // 1. Raw DPAPI blob (no v10/v11/v20 prefix).
    let raw_dpapi_blob = b"\x01\x00\x00\x00\xd0\x8c\x9d\xdf-fake-dpapi-blob";
    fs::write(
        dir.path().join(SERVERS_FILE),
        serde_json::json!({ "data": BASE64_STANDARD.encode(raw_dpapi_blob) }).to_string(),
    )
    .unwrap();
    let loaded = read_servers_windows_with_dpapi(dir.path(), |blob| {
        assert_eq!(blob, raw_dpapi_blob);
        Ok(Zeroizing::new(inner.as_bytes().to_vec()))
    })
    .unwrap();
    assert_eq!(loaded.servers.len(), 1);
    assert_eq!(loaded.servers[0].bookmark.id, "win-1");
    assert_eq!(loaded.servers[0].password.expose(), Some("win-secret"));

    // 2. Windows v10 AES-256-GCM + Local State `os_crypt.encrypted_key`.
    let aes_key = [0x42u8; 32];
    let nonce_bytes = [0x11u8; 12];
    let cipher = Aes256Gcm::new_from_slice(&aes_key).unwrap();
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), inner.as_bytes())
        .unwrap();
    let mut v10_blob = b"v10".to_vec();
    v10_blob.extend_from_slice(&nonce_bytes);
    v10_blob.extend_from_slice(&ct);

    let fake_dpapi_wrapped_key = b"dpapi-wrapped-aes-key-bytes";
    let mut prefixed_key = b"DPAPI".to_vec();
    prefixed_key.extend_from_slice(fake_dpapi_wrapped_key);
    let local_state = serde_json::json!({
        "os_crypt": {
            "encrypted_key": BASE64_STANDARD.encode(&prefixed_key)
        }
    });
    fs::write(dir.path().join(LOCAL_STATE_FILE), local_state.to_string()).unwrap();
    fs::write(
        dir.path().join(SERVERS_FILE),
        serde_json::json!({ "data": BASE64_STANDARD.encode(&v10_blob) }).to_string(),
    )
    .unwrap();

    // Direct helper verification.
    let extracted =
        extract_windows_local_state_dpapi_blob(local_state.to_string().as_bytes()).unwrap();
    assert_eq!(extracted.as_slice(), fake_dpapi_wrapped_key);
    let direct = decrypt_windows_v10_with_key(&v10_blob[3..], &aes_key).unwrap();
    assert_eq!(direct.as_slice(), inner.as_bytes());

    let loaded_v10 = read_servers_windows_with_dpapi(dir.path(), |blob| {
        assert_eq!(blob, fake_dpapi_wrapped_key);
        Ok(Zeroizing::new(aes_key.to_vec()))
    })
    .unwrap();
    assert_eq!(loaded_v10.servers.len(), 1);
    assert_eq!(loaded_v10.servers[0].password.expose(), Some("win-secret"));

    // 3. Unsupported v20 returns graceful non-fatal UnsupportedEncryption("v20").
    let mut v20_blob = b"v20".to_vec();
    v20_blob.extend_from_slice(&[0u8; 40]);
    fs::write(
        dir.path().join(SERVERS_FILE),
        serde_json::json!({ "data": BASE64_STANDARD.encode(&v20_blob) }).to_string(),
    )
    .unwrap();
    let err = read_servers_windows_with_dpapi(dir.path(), |_| {
        panic!("v20 should be rejected before calling DPAPI")
    })
    .unwrap_err();
    assert!(matches!(err, ServersError::UnsupportedEncryption("v20")));
}

#[test]
fn servers_debug_and_errors_never_leak_passwords_or_ciphertexts() {
    let secret = "super-secret-password-98765";
    let json = serde_json::json!([
        { "id": "s1", "nickname": "N", "host": "h.example", "username": "u", "password": secret },
        { "id": "s2", "nickname": "N2", "host": "h2.example", "username": "u2", "password": format!("{secret}{}", "x".repeat(PASSWORD_MAX_BYTES)) }
    ])
    .to_string();
    let loaded = parse_servers_array(&json).unwrap();
    let debug = format!("{loaded:?}");
    assert!(!debug.contains(secret));
    assert!(debug.contains("<redacted>"));
    assert!(matches!(
        loaded.servers[0].password,
        MigratedPassword::Storable(_)
    ));
    assert!(matches!(
        loaded.servers[1].password,
        MigratedPassword::TooLong(_)
    ));

    // Malformed base64 error must not echo raw payload.
    let dir = TempDir::new("servers-redact-err");
    let raw_cipher = "NOT_VALID_BASE64_SECRET_PAYLOAD_MARKER!!!";
    fs::write(
        dir.path().join(SERVERS_FILE),
        serde_json::json!({ "data": raw_cipher }).to_string(),
    )
    .unwrap();
    let err = read_servers_linux_with_v11_lookup(dir.path(), || Ok(Vec::new())).unwrap_err();
    assert!(!err.to_string().contains(raw_cipher));
    assert!(!format!("{err:?}").contains(raw_cipher));
}

// ---------------------------------------------------------------------------
// migration.json state machine & Electron discovery tests
// ---------------------------------------------------------------------------

#[test]
fn migration_state_atomic_round_trip_transitions_and_notices() {
    let data_dir = TempDir::new("state-data");
    let electron_dir = TempDir::new("state-electron");

    assert_eq!(
        MigrationState::load(data_dir.path()).unwrap(),
        LoadOutcome::Missing
    );

    // Started -> FilesDone -> Done.
    let started = MigrationState::started(electron_dir.path().to_path_buf());
    started.save(data_dir.path()).unwrap();
    let LoadOutcome::Loaded(loaded) = MigrationState::load(data_dir.path()).unwrap() else {
        panic!("expected Loaded");
    };
    assert!(loaded.needs_file_import());
    assert!(!loaded.can_offer_cleanup());

    // FilesDone deduplicates and filters empty IDs.
    let mut files_done = MigrationState::files_done(
        electron_dir.path().to_path_buf(),
        vec!["a".into(), "".into(), "b".into(), "a".into()],
        true,
        true,
    );
    assert_eq!(files_done.pending_ids(), &["a", "b"]);
    assert!(files_done.has_pending_passwords());
    assert!(!files_done.can_offer_cleanup());
    files_done.save(data_dir.path()).unwrap();

    // Dismiss notices.
    assert!(files_done.dismiss_device_reset_notice());
    assert!(!files_done.dismiss_device_reset_notice());
    assert!(files_done.dismiss_servers_decrypt_failed_notice());
    assert!(!files_done.dismiss_servers_decrypt_failed_notice());

    // Remove pending IDs until empty -> transitions to Done.
    assert!(!files_done.remove_pending_id("nonexistent"));
    assert!(files_done.remove_pending_id("a"));
    assert_eq!(
        files_done.phase,
        MigrationPhase::FilesDone {
            pending_ids: vec!["b".into()]
        }
    );
    assert!(files_done.remove_pending_id("b"));
    assert_eq!(files_done.phase, MigrationPhase::Done);
    assert!(files_done.is_done());
    assert!(files_done.can_offer_cleanup());
    files_done.save(data_dir.path()).unwrap();

    let LoadOutcome::Loaded(reloaded) = MigrationState::load(data_dir.path()).unwrap() else {
        panic!("expected Loaded");
    };
    assert_eq!(reloaded.phase, MigrationPhase::Done);
    assert!(!reloaded.device_reset_notice);
    assert!(!reloaded.servers_decrypt_failed_notice);
    assert!(reloaded.can_offer_cleanup());

    // Once the old Electron directory is removed, cleanup is no longer offered.
    fs::remove_dir_all(electron_dir.path()).unwrap();
    assert!(!reloaded.can_offer_cleanup());

    // Empty pending list transitions immediately to Done.
    let immediate_done =
        MigrationState::files_done(data_dir.path().to_path_buf(), vec!["".into()], false, false);
    assert_eq!(immediate_done.phase, MigrationPhase::Done);
}

#[test]
fn migration_state_corrupt_json_and_unknown_version_are_put_aside() {
    for (idx, payload) in [
        "",
        "{truncated",
        "[]",
        r#"{"version":99,"status":"done"}"#,
        "\0\0\0",
    ]
    .iter()
    .enumerate()
    {
        let dir = TempDir::new(&format!("state-corrupt-{idx}"));
        fs::write(dir.path().join(MIGRATION_FILE), payload).unwrap();
        let outcome = MigrationState::load(dir.path()).unwrap();
        assert_eq!(outcome, LoadOutcome::Corrupt, "case {idx}");
        assert!(!dir.path().join(MIGRATION_FILE).exists());
        assert_eq!(
            fs::read_to_string(dir.path().join("migration.json.corrupt")).unwrap(),
            *payload
        );
    }
}

#[cfg(unix)]
#[test]
fn migration_state_permissions_are_owner_only_and_no_temp_file_remains() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("state-mode");
    MigrationState::skipped().save(dir.path()).unwrap();

    let path = dir.path().join(MIGRATION_FILE);
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec![MIGRATION_FILE]);
}

#[test]
fn migration_state_failed_save_preserves_previous_file() {
    let dir = TempDir::new("state-atomic");
    MigrationState::skipped().save(dir.path()).unwrap();
    // Block the sibling temp path with a directory.
    fs::create_dir(dir.path().join("migration.json.new")).unwrap();
    assert!(MigrationState::done(None).save(dir.path()).is_err());

    let LoadOutcome::Loaded(still) = MigrationState::load(dir.path()).unwrap() else {
        panic!("expected original state intact");
    };
    assert!(still.is_skipped());
}

#[test]
fn electron_candidate_discovery_and_plan_migration_cover_all_states() {
    // Linux XDG_CONFIG_HOME vs HOME fallback.
    assert_eq!(
        linux_electron_candidates(
            Some(OsString::from("/xdg/cfg")),
            Some(OsString::from("/home/ada")),
        ),
        vec![PathBuf::from("/xdg/cfg/pylon")]
    );
    assert_eq!(
        linux_electron_candidates(Some(OsString::from("")), Some(OsString::from("/home/ada")),),
        vec![PathBuf::from("/home/ada/.config/pylon")]
    );
    assert!(linux_electron_candidates(None, None).is_empty());

    // Windows APPDATA probes `pylon` then falls back to `Pylon`.
    let win_base = TempDir::new("win-appdata");
    let candidates = windows_electron_candidates(Some(win_base.path().as_os_str().to_owned()));
    assert_eq!(
        candidates,
        vec![win_base.path().join("pylon"), win_base.path().join("Pylon")]
    );
    assert_eq!(discover_in_candidates(&candidates), None);
    fs::create_dir_all(win_base.path().join("Pylon")).unwrap();
    fs::write(
        win_base.path().join("Pylon").join(SERVERS_FILE),
        r#"{"plain":"[]"}"#,
    )
    .unwrap();
    let discovered = discover_in_candidates(&candidates).expect("should discover Pylon dir");
    assert_eq!(
        fs::canonicalize(&discovered).unwrap(),
        fs::canonicalize(win_base.path().join("Pylon")).unwrap()
    );

    // plan_migration cases.
    let electron = TempDir::new("plan-electron");
    fs::write(electron.path().join(SERVERS_FILE), r#"{"plain":"[]"}"#).unwrap();

    // 1. Fresh native dir + Electron data -> RunFileImport.
    let native = TempDir::new("plan-native");
    assert_eq!(
        plan_migration(native.path(), Some(electron.path())).unwrap(),
        MigrationDecision::RunFileImport {
            source_dir: electron.path().to_path_buf(),
        }
    );

    // 2. Existing native bookmarks.json without migration.json -> Skip(record_skipped: true).
    let existing = TempDir::new("plan-existing-bookmarks");
    fs::write(existing.path().join(BOOKMARKS_FILE), r#"{"bookmarks":[]}"#).unwrap();
    assert_eq!(
        plan_migration(existing.path(), Some(electron.path())).unwrap(),
        MigrationDecision::Skip {
            record_skipped: true,
        }
    );

    // 3. Existing native settings.json without migration.json -> Skip(record_skipped: true).
    let existing_settings = TempDir::new("plan-existing-settings");
    fs::write(existing_settings.path().join(NATIVE_SETTINGS_FILE), "{}").unwrap();
    assert_eq!(
        plan_migration(existing_settings.path(), Some(electron.path())).unwrap(),
        MigrationDecision::Skip {
            record_skipped: true,
        }
    );

    // 4. Crash after Started (even if bookmarks.json was partially written) -> RunFileImport.
    let crashed_started = TempDir::new("plan-crashed-started");
    MigrationState::started(electron.path().to_path_buf())
        .save(crashed_started.path())
        .unwrap();
    fs::write(
        crashed_started.path().join(BOOKMARKS_FILE),
        r#"{"bookmarks":[]}"#,
    )
    .unwrap();
    assert_eq!(
        plan_migration(crashed_started.path(), None).unwrap(),
        MigrationDecision::RunFileImport {
            source_dir: electron.path().to_path_buf(),
        }
    );

    // 5. FilesDone with pending IDs -> ResumePasswords.
    let files_done = TempDir::new("plan-files-done");
    MigrationState::files_done(
        electron.path().to_path_buf(),
        vec!["id-1".into(), "id-2".into()],
        false,
        false,
    )
    .save(files_done.path())
    .unwrap();
    assert_eq!(
        plan_migration(files_done.path(), None).unwrap(),
        MigrationDecision::ResumePasswords {
            source_dir: electron.path().to_path_buf(),
            pending_ids: vec!["id-1".into(), "id-2".into()],
        }
    );

    // 6. Done -> AlreadyDone; Skipped -> Skip(record_skipped: false).
    let done = TempDir::new("plan-done");
    MigrationState::done(Some(electron.path().to_path_buf()))
        .save(done.path())
        .unwrap();
    assert_eq!(
        plan_migration(done.path(), Some(electron.path())).unwrap(),
        MigrationDecision::AlreadyDone
    );

    let skipped = TempDir::new("plan-skipped");
    MigrationState::skipped().save(skipped.path()).unwrap();
    assert_eq!(
        plan_migration(skipped.path(), Some(electron.path())).unwrap(),
        MigrationDecision::Skip {
            record_skipped: false,
        }
    );

    // Missing Electron data on fresh profile -> Skip(record_skipped: true).
    let empty_electron = TempDir::new("plan-empty-electron");
    assert_eq!(
        plan_migration(native.path(), Some(empty_electron.path())).unwrap(),
        MigrationDecision::Skip {
            record_skipped: true,
        }
    );
}

// ---------------------------------------------------------------------------
// Preference translation & keybind mapping tests
// ---------------------------------------------------------------------------

#[test]
fn prefs_translates_all_electron_keys_across_versions_and_preserves_defaults() {
    use std::collections::HashMap;

    use pylon_call_api::{
        AudioLevel, Cue, KeyCombo, MessageDisplay, NotificationRow, PreferredCodec, SidebarSide,
        SoundPack, SoundState, StoredNoiseSuppression, StoredProfile, ThemeId, UiFont,
        WindowBounds,
    };
    use pylon_client_host::migration::{ActivityPlayerPrefs, PrefsPlatform, translate_prefs};

    let app_settings = serde_json::json!({
        "hardwareAcceleration": false,
        "retainWindowBounds": false,
        "windowBounds": { "x": -120.4, "y": 48.6, "width": 640, "height": 420, "maximized": true },
        "preventSleep": true,
        "checkUpdatesOnLaunch": false,
        "nativeShareMaxBitrateMbps": 15,
        "transparentWindow": true,
        "nativeScreenShare": true,
        "nativeVoice": true,
        "nativeMedia": true
    });

    let mut ls = HashMap::new();
    ls.insert("app-theme".into(), "rose-pine".into());
    ls.insert(
        "appearanceSettings".into(),
        serde_json::json!({
            "transparencyEnabled": false,
            "transparencyBlur": 25,
            "transparencyOpacity": 72.4,
            "gradientsEnabled": false,
            "shadowsEnabled": false,
            "fontFamily": "system",
            "clientPanelPosition": "right",
            "messageDisplay": "compact",
            "showGroupTags": false,
            "showGroupIcons": false
        })
        .to_string(),
    );
    ls.insert(
        "animationSettings".into(),
        serde_json::json!({
            "enabled": true,
            "channelSwitch": "slide",
            "userJoin": "slide",
            "channelList": "off",
            "overlays": "on",
            "messages": "off",
            "streamFocus": "off",
            "tabs": "on",
            "callBar": "off"
        })
        .to_string(),
    );
    ls.insert(
        "micSettings".into(),
        serde_json::json!({
            "settingsVersion": 3,
            "deviceId": "usb-mic-123",
            "outputDeviceId": "default",
            "echoCancellation": true,
            "noiseSuppression": true,
            "useRnnoise": false,
            "autoGainControl": true,
            "useVolumeGate": true,
            "volumeGateThreshold": 37.5,
            "hifiVoice": true,
            "outputVolume": 80,
            "streamAttenuationEnabled": true,
            "streamAttenuation": 65,
            "streamAttenuationOthers": false,
            "streamAttenuationSelf": true,
            "sampleRate": 48000,
            "channelCount": 1,
            "bitrate": 128000
        })
        .to_string(),
    );
    ls.insert(
        "clientAudioOverrides".into(),
        serde_json::json!({
            "chat.example": {
                "10": { "volume": 2.5, "muted": false },
                "11": { "volume": 1.0, "muted": false },
                "12": { "volume": -0.5, "muted": true },
                "": { "volume": 0.4, "muted": false }
            },
            "noop.example": {
                "1": { "volume": 1.0, "muted": false }
            }
        })
        .to_string(),
    );
    ls.insert(
        "streamAudioOverrides".into(),
        serde_json::json!({
            "chat.example": {
                "20": { "volume": 0.4, "muted": false },
                "21": { "volume": 1.0, "muted": false }
            }
        })
        .to_string(),
    );
    ls.insert(
        "autoIdleSettings".into(),
        serde_json::json!({ "enabled": false, "minutes": 45 }).to_string(),
    );
    ls.insert("osNotifyEnabled".into(), "false".into());
    ls.insert("unreadBadge".into(), "false".into());
    ls.insert("taskbarFlash".into(), "false".into());
    ls.insert("soundpack".into(), "tts".into());
    ls.insert("soundVolume".into(), "0".into());
    ls.insert(
        "soundState".into(),
        serde_json::json!({
            "you_were_poked": "pin",
            "mic_activated": "off",
            "dm_received": "on",
            "mentioned": "pin",
            "you_were_moved": "off",
            "servergroup_assigned": "pin"
        })
        .to_string(),
    );
    ls.insert(
        "toastState".into(),
        serde_json::json!({
            "stop_talking": false,
            "error": false,
            "mic_muted": false,
            "servergroup_revoked": false
        })
        .to_string(),
    );
    ls.insert(
        "osNotifyState".into(),
        serde_json::json!({
            "neutral_switched_tocurrentchannel": true,
            "call_ringing": false,
            "dm_received": false,
            "mentioned": false,
            "mic_muted": true,
            "servergroup_assigned": true
        })
        .to_string(),
    );
    ls.insert(
        "keybindSettings".into(),
        serde_json::json!({
            "toggleMicMute": "Control+Shift+KeyM",
            "toggleSoundMute": "Alt+NumpadAdd"
        })
        .to_string(),
    );
    ls.insert(
        "appShortcutSettings".into(),
        serde_json::json!({
            "nextTab": "Alt+ArrowRight",
            "prevTab": null,
            "closeTab": "CmdOrCtrl+KeyW",
            "tab1": "Alt+Digit1",
            "tab2": null,
            "lastTab": "Ctrl+Numpad9"
        })
        .to_string(),
    );
    ls.insert("sidebar-width".into(), "180".into());
    ls.insert(
        "streamPrefs".into(),
        serde_json::json!({
            "fps": 60,
            "resolution": "1440p",
            "optimizeFor": "detail",
            "codecPref": "av1",
            "audioOff": true
        })
        .to_string(),
    );
    ls.insert("dmCallBarExpanded".into(), "1".into());
    ls.insert("streamDebugInfo".into(), "1".into());
    ls.insert(
        "activities.player.volume".into(),
        serde_json::json!({ "volume": 42.6, "muted": true }).to_string(),
    );
    ls.insert(
        "activities.player.captions".into(),
        serde_json::json!({ "on": true }).to_string(),
    );
    ls.insert(
        "attachments.audio.volume".into(),
        serde_json::json!({ "volume": 63, "muted": true }).to_string(),
    );
    // Excluded keys must be ignored cleanly.
    ls.insert("tabLayout".into(), r#"{"chat.example":{}}"#.into());
    ls.insert("chatDrafts".into(), r#"{"1":"unsent"}"#.into());
    ls.insert("screenPreferH264".into(), "1".into());
    ls.insert("screenPreferH264Version".into(), "2".into());
    ls.insert("screenSoftwareH264High".into(), "1".into());
    ls.insert("cameraPreferH264".into(), "1".into());

    let loaded = translate_prefs(Some(&app_settings), &ls, PrefsPlatform::Linux);
    assert_eq!(loaded.warnings, 0);
    assert!(loaded.device_reset_notice);

    let s = &loaded.settings;
    assert_eq!(s.audio.input_device, "default");
    assert_eq!(s.audio.output_device, "default");
    assert!((s.audio.master_volume - 0.8).abs() < 1e-6);
    assert_eq!(s.audio.profile, StoredProfile::Hifi);
    assert!(s.audio.echo_cancellation);
    assert_eq!(s.audio.noise_suppression, StoredNoiseSuppression::Standard);
    assert!(s.audio.gain_control);
    assert!(s.audio.gate);
    assert_eq!(s.audio.gate_threshold, 37.5);
    assert!(s.audio.attenuation.enabled);
    assert_eq!(s.audio.attenuation.amount, 65.0);
    assert!(!s.audio.attenuation.others);
    assert!(s.audio.attenuation.self_speaking);

    assert!(s.video.software_only);
    assert_eq!(s.video.share_fps, 60);
    assert_eq!(s.video.share_height, 1440);
    assert_eq!(s.video.share_max_bitrate_kbps, 15_000);
    assert!(!s.video.share_prefer_motion);
    assert_eq!(s.video.share_codec, PreferredCodec::Av1);
    assert!(!s.video.share_sound);
    assert!(s.video.debug_info);

    assert_eq!(s.per_server.len(), 1);
    let server = &s.per_server["chat.example"];
    assert_eq!(
        server.peers.get("10"),
        Some(&AudioLevel {
            gain: 2.0,
            muted: false
        })
    );
    assert!(!server.peers.contains_key("11"));
    assert_eq!(
        server.peers.get("12"),
        Some(&AudioLevel {
            gain: 0.0,
            muted: true
        })
    );
    assert_eq!(server.peers.len(), 2);
    assert_eq!(
        server.streams.get("20"),
        Some(&AudioLevel {
            gain: 0.4,
            muted: false
        })
    );
    assert_eq!(server.streams.len(), 1);

    assert_eq!(s.keys.mute, KeyCombo::parse("Ctrl+Shift+M"));
    assert_eq!(s.keys.deafen, KeyCombo::parse("Alt+numadd"));
    assert_eq!(s.keys.talk, None);

    // soundVolume "0" must be preserved as 0.0, not fallback 0.5.
    assert_eq!(s.sounds.volume, 0.0);

    // sidebar-width 180 clamps up to native minimum 204.0.
    assert_eq!(s.interface.sidebar_width, 204.0);
    assert!(s.interface.call_bar_expanded);

    assert_eq!(s.chat.message_display, MessageDisplay::Compact);
    assert_eq!(s.chat.sidebar_side, SidebarSide::Right);

    assert!(s.motion.enabled);
    assert!(s.motion.switch_views);
    assert!(s.motion.user_join);
    assert!(!s.motion.channel_list);
    assert!(s.motion.overlays);
    assert!(!s.motion.new_messages);
    assert!(!s.motion.stream_focus);
    assert!(s.motion.tabs);
    assert!(!s.motion.call_bar);

    assert_eq!(s.appearance.theme, ThemeId::RosePine);
    assert_eq!(
        serde_json::to_value(s.appearance.theme).unwrap(),
        serde_json::json!("rose_pine")
    );
    assert!(s.appearance.transparent);
    assert_eq!(s.appearance.opacity, 72);
    assert!(!s.appearance.gradients);
    assert!(!s.appearance.shadows);
    assert!(!s.appearance.group_tags);
    assert!(!s.appearance.group_icons);
    assert_eq!(s.appearance.font, UiFont::System);

    assert_eq!(s.player.volume, 63);
    assert!(s.player.muted);

    assert!(!s.general.auto_idle_enabled);
    assert_eq!(s.general.auto_idle_minutes, 45);
    assert!(!s.general.retain_window_bounds);
    assert!(s.general.keep_system_awake);
    assert!(!s.general.check_updates_on_launch);

    assert_eq!(s.notifications.soundpack, SoundPack::TeamSpeakTts);
    assert!(!s.notifications.os_enabled);
    assert!(!s.notifications.unread_badge);
    assert!(!s.notifications.taskbar_flash);
    assert_eq!(
        s.notifications
            .sounds
            .get(&NotificationRow::Sound(Cue::Poked)),
        Some(&SoundState::Pinned)
    );
    assert_eq!(
        s.notifications
            .sounds
            .get(&NotificationRow::Sound(Cue::MicUnmuted)),
        Some(&SoundState::Off)
    );
    assert_eq!(
        s.notifications.sounds.get(&NotificationRow::DirectMessage),
        Some(&SoundState::On)
    );
    assert_eq!(
        s.notifications.sounds.get(&NotificationRow::Mention),
        Some(&SoundState::Pinned)
    );
    assert_eq!(
        s.notifications
            .sounds
            .get(&NotificationRow::Sound(Cue::YouWereMoved)),
        Some(&SoundState::Off)
    );
    assert_eq!(s.notifications.sounds.len(), 5);

    assert_eq!(
        s.notifications
            .banners
            .get(&NotificationRow::Sound(Cue::TalkingWhileMuted)),
        Some(&false)
    );
    assert_eq!(
        s.notifications
            .banners
            .get(&NotificationRow::Sound(Cue::Error)),
        Some(&false)
    );
    assert_eq!(s.notifications.banners.len(), 2);

    assert_eq!(
        s.notifications
            .os_rows
            .get(&NotificationRow::Sound(Cue::SomeoneJoined)),
        Some(&true)
    );
    assert_eq!(
        s.notifications
            .os_rows
            .get(&NotificationRow::Sound(Cue::IncomingCall)),
        Some(&false)
    );
    assert_eq!(
        s.notifications.os_rows.get(&NotificationRow::DirectMessage),
        Some(&false)
    );
    assert_eq!(
        s.notifications.os_rows.get(&NotificationRow::Mention),
        Some(&false)
    );
    assert_eq!(s.notifications.os_rows.len(), 4);

    assert_eq!(s.shortcuts.next_tab, KeyCombo::parse("Alt+Right"));
    assert_eq!(s.shortcuts.previous_tab, None);
    assert_eq!(s.shortcuts.close_tab, KeyCombo::parse("Ctrl+W"));
    assert_eq!(s.shortcuts.reopen_tab, KeyCombo::parse("Ctrl+Shift+T"));
    assert_eq!(s.shortcuts.tabs[0], KeyCombo::parse("Alt+1"));
    assert_eq!(s.shortcuts.tabs[1], None);
    assert_eq!(s.shortcuts.tabs[2], KeyCombo::parse("Ctrl+3"));
    assert_eq!(s.shortcuts.last_tab, KeyCombo::parse("Ctrl+num9"));

    assert_eq!(
        s.window_bounds,
        Some(WindowBounds {
            x: -120,
            y: 49,
            width: 800,
            height: 500,
            maximized: true,
        })
    );

    assert_eq!(
        loaded.activity_player,
        Some(ActivityPlayerPrefs {
            volume: 43,
            muted: true,
            subtitles: true,
        })
    );

    // Windows uses `appearanceSettings.transparencyEnabled` rather than `transparentWindow`.
    let win = translate_prefs(Some(&app_settings), &ls, PrefsPlatform::Windows);
    assert!(!win.settings.appearance.transparent);
}

#[test]
fn prefs_maps_all_legacy_themes_all_notification_rows_and_settings_version_gate() {
    use std::collections::HashMap;

    use pylon_call_api::{Cue, NotificationRow, ThemeId};
    use pylon_client_host::migration::{
        PrefsPlatform, map_electron_notification_row, translate_prefs,
    };

    for (raw, expected) in [
        ("studio", ThemeId::Studio),
        ("classic-dark", ThemeId::Studio),
        ("one-dark-pro", ThemeId::Studio),
        ("daylight", ThemeId::Daylight),
        ("classic-light", ThemeId::Daylight),
        ("midnight", ThemeId::Midnight),
        ("tokyo-night", ThemeId::Midnight),
        ("aurora", ThemeId::Aurora),
        ("nord", ThemeId::Aurora),
        ("mocha", ThemeId::Mocha),
        ("catppuccin-mocha", ThemeId::Mocha),
        ("terra", ThemeId::Terra),
        ("frappe", ThemeId::Frappe),
        ("catppuccin-frappe", ThemeId::Frappe),
        ("dracula", ThemeId::Dracula),
        ("rose-pine", ThemeId::RosePine),
        ("gruvbox", ThemeId::Gruvbox),
    ] {
        let mut ls = HashMap::new();
        ls.insert("app-theme".into(), raw.into());
        let loaded = translate_prefs(None, &ls, PrefsPlatform::Linux);
        assert_eq!(loaded.settings.appearance.theme, expected, "{raw}");
        assert_eq!(loaded.warnings, 0, "{raw}");
    }

    // All 20 renamed notification row IDs map accurately, and all 6 dropped rows return None.
    let renamed = [
        ("you_kicked_channel", NotificationRow::Sound(Cue::TakenOut)),
        (
            "neutral_switched_tocurrentchannel",
            NotificationRow::Sound(Cue::SomeoneJoined),
        ),
        (
            "neutral_switched_awayfromcurrentchannel",
            NotificationRow::Sound(Cue::SomeoneLeft),
        ),
        ("mic_activated", NotificationRow::Sound(Cue::MicUnmuted)),
        ("sound_resumed", NotificationRow::Sound(Cue::SoundUnmuted)),
        ("call_ringing", NotificationRow::Sound(Cue::IncomingCall)),
        (
            "chat_message_inbound",
            NotificationRow::Sound(Cue::MessageReceived),
        ),
        (
            "chat_message_outbound",
            NotificationRow::Sound(Cue::MessageSent),
        ),
        ("you_were_poked", NotificationRow::Sound(Cue::Poked)),
        (
            "stop_talking",
            NotificationRow::Sound(Cue::TalkingWhileMuted),
        ),
        ("you_were_gagged", NotificationRow::Sound(Cue::Gagged)),
        ("you_were_ungagged", NotificationRow::Sound(Cue::Ungagged)),
        ("away_activated", NotificationRow::Sound(Cue::AwayOn)),
        ("away_deactivated", NotificationRow::Sound(Cue::AwayOff)),
        (
            "your_channel_was_edited",
            NotificationRow::Sound(Cue::YourChannelEdited),
        ),
        (
            "neutral_kicked_channel_awayfromcurrentchannel",
            NotificationRow::Sound(Cue::SomeoneKickedChannel),
        ),
        (
            "neutral_kicked_server_currentchannel",
            NotificationRow::Sound(Cue::SomeoneKickedServer),
        ),
        (
            "neutral_banned_server_currentchannel",
            NotificationRow::Sound(Cue::SomeoneBanned),
        ),
        ("you_were_moved", NotificationRow::Sound(Cue::YouWereMoved)),
        (
            "neutral_moved_tocurrentchannel",
            NotificationRow::Sound(Cue::SomeoneMovedIn),
        ),
        (
            "neutral_moved_awayfromcurrentchannel",
            NotificationRow::Sound(Cue::SomeoneMovedOut),
        ),
        (
            "neutral_connection_connectionlost_currentchannel",
            NotificationRow::Sound(Cue::SomeoneConnectionLost),
        ),
        ("dm_received", NotificationRow::DirectMessage),
        ("mentioned", NotificationRow::Mention),
    ];
    for (electron_id, native_row) in renamed {
        assert_eq!(
            map_electron_notification_row(electron_id),
            Some(native_row),
            "{electron_id}"
        );
    }
    for dropped in ["servergroup_assigned", "servergroup_revoked"] {
        assert_eq!(map_electron_notification_row(dropped), None, "{dropped}");
    }

    // micSettings.settingsVersion < 3 (or missing) resets gate_threshold to 15.0.
    for payload in [
        serde_json::json!({ "settingsVersion": 2, "volumeGateThreshold": 77.0, "deviceId": "default" }),
        serde_json::json!({ "volumeGateThreshold": 77.0, "outputDeviceId": "communications" }),
    ] {
        let mut ls = HashMap::new();
        ls.insert("micSettings".into(), payload.to_string());
        let loaded = translate_prefs(None, &ls, PrefsPlatform::Linux);
        assert_eq!(loaded.settings.audio.gate_threshold, 15.0);
    }

    // Non-default outputDeviceId ("communications") sets device_reset_notice; default does not.
    let mut ls_comm = HashMap::new();
    ls_comm.insert(
        "micSettings".into(),
        serde_json::json!({ "settingsVersion": 3, "deviceId": "default", "outputDeviceId": "communications" }).to_string(),
    );
    assert!(translate_prefs(None, &ls_comm, PrefsPlatform::Windows).device_reset_notice);

    let mut ls_def = HashMap::new();
    ls_def.insert(
        "micSettings".into(),
        serde_json::json!({ "settingsVersion": 3, "deviceId": "default", "outputDeviceId": "" })
            .to_string(),
    );
    assert!(!translate_prefs(None, &ls_def, PrefsPlatform::Windows).device_reset_notice);
}

#[test]
fn prefs_keybind_translation_table_handles_all_electron_dom_and_uiohook_names() {
    use pylon_call_api::KeyCombo;
    use pylon_client_host::migration::translate_electron_keybind;

    let valid = [
        ("KeyA", "A"),
        ("Digit0", "0"),
        ("Ctrl+Shift+F24", "Ctrl+Shift+F24"),
        ("ControlLeft+Numpad0", "Ctrl+num0"),
        ("NumpadInsert", "num0"),
        ("NumpadEnd", "num1"),
        ("NumpadArrowDown", "num2"),
        ("NumpadPageDown", "num3"),
        ("NumpadArrowLeft", "num4"),
        ("NumpadArrowRight", "num6"),
        ("NumpadHome", "num7"),
        ("NumpadArrowUp", "num8"),
        ("NumpadPageUp", "num9"),
        ("NumpadAdd", "numadd"),
        ("NumpadSubtract", "numsub"),
        ("NumpadMultiply", "nummult"),
        ("NumpadDivide", "numdiv"),
        ("NumpadDecimal", "numdec"),
        ("NumpadDelete", "numdec"),
        ("NumpadEnter", "Enter"),
        ("AltGr+ArrowUp", "AltGr+Up"),
        ("CommandOrControl+ArrowDown", "Ctrl+Down"),
        ("CmdOrCtrl+ArrowLeft", "Ctrl+Left"),
        ("Super+ArrowRight", "Meta+Right"),
        ("Command+Backquote", "Meta+`"),
        ("Ctrl+Backslash", "Ctrl+\\"),
        ("Alt+BracketLeft", "Alt+["),
        ("Alt+BracketRight", "Alt+]"),
        ("Shift+Comma", "Shift+,"),
        ("Ctrl+Equal", "Ctrl+="),
        ("Ctrl+Minus", "Ctrl+-"),
        ("Ctrl+Period", "Ctrl+."),
        ("Ctrl+Quote", "Ctrl+\""),
        ("Ctrl+Semicolon", "Ctrl+;"),
        ("Ctrl+Slash", "Ctrl+/"),
        ("AudioVolumeUp", "VolumeUp"),
        ("AudioVolumeDown", "VolumeDown"),
        ("AudioVolumeMute", "VolumeMute"),
        ("MediaPlayPause", "MediaPlayPause"),
        ("MediaStop", "MediaStop"),
        ("MediaTrackNext", "MediaNextTrack"),
        ("MediaTrackPrevious", "MediaPreviousTrack"),
        ("ShiftRight+PrintScreen", "Shift+PrintScreen"),
        ("XButton1", "XButton1"),
        ("XButton2", "XButton2"),
    ];
    for (input, expected) in valid {
        let got = translate_electron_keybind(input);
        assert_eq!(got, KeyCombo::parse(expected), "input={input}");
    }

    // Standalone modifiers, duplicate modifiers, empty strings, and unknown keys are rejected.
    for invalid in [
        "",
        "   ",
        "Ctrl",
        "Alt",
        "Shift",
        "Meta",
        "ControlLeft",
        "AltRight",
        "Ctrl+Ctrl+A",
        "CommandOrControl+Ctrl+A",
        "Hyper+Q",
        "Ctrl+F25",
        "Ctrl+",
    ] {
        assert_eq!(translate_electron_keybind(invalid), None, "input={invalid}");
    }
}

#[test]
fn prefs_isolates_corrupt_groups_without_aborting_other_groups_and_reads_leveldb_readonly() {
    use std::collections::HashMap;

    use pylon_call_api::{NativeSettings, ThemeId};
    use pylon_client_host::migration::{PrefsPlatform, read_prefs_for_platform, translate_prefs};

    let mut ls = HashMap::new();
    ls.insert("app-theme".into(), "dracula".into());
    ls.insert("micSettings".into(), "{not-valid-json".into());
    ls.insert("animationSettings".into(), "42".into());
    ls.insert("soundVolume".into(), "not-a-number".into());
    ls.insert("sidebar-width".into(), "nan".into());
    ls.insert(
        "autoIdleSettings".into(),
        serde_json::json!({ "enabled": true, "minutes": 0 }).to_string(),
    );
    ls.insert(
        "attachments.audio.volume".into(),
        serde_json::json!({ "volume": 25, "muted": false }).to_string(),
    );

    let loaded = translate_prefs(None, &ls, PrefsPlatform::Linux);
    assert!(loaded.warnings >= 5);
    assert_eq!(loaded.settings.appearance.theme, ThemeId::Dracula);
    assert_eq!(loaded.settings.audio, NativeSettings::default().audio);
    assert_eq!(loaded.settings.motion, NativeSettings::default().motion);
    assert_eq!(loaded.settings.sounds.volume, 0.5);
    assert_eq!(loaded.settings.interface.sidebar_width, 240.0);
    assert_eq!(loaded.settings.general.auto_idle_minutes, 15);
    assert_eq!(loaded.settings.player.volume, 25);
    assert_eq!(loaded.activity_player, None);

    // On-disk read against copied LevelDB fixture + app-settings.json does not mutate source dir.
    let electron = TempDir::new("prefs-disk");
    let leveldb_dst = electron.path().join("Local Storage").join("leveldb");
    copy_dir_files(&fixture_leveldb_dir(), &leveldb_dst);
    fs::write(
        electron.path().join("app-settings.json"),
        r#"{"hardwareAcceleration":false,"checkUpdatesOnLaunch":false}"#,
    )
    .unwrap();
    let before_ldb = snapshot_dir(&leveldb_dst);

    let on_disk = read_prefs_for_platform(electron.path(), PrefsPlatform::Linux);
    assert_eq!(before_ldb, snapshot_dir(&leveldb_dst));
    assert!(on_disk.settings.video.software_only);
    assert!(!on_disk.settings.general.check_updates_on_launch);
}

// ---------------------------------------------------------------------------
// End-to-end supervisor file import, crash recovery & cleanup tests
// ---------------------------------------------------------------------------

#[test]
fn file_import_writes_settings_activity_player_bookmarks_and_excludes_non_storable_passwords() {
    use pylon_call_api::{NativeSettings, ThemeId};
    use pylon_client_host::migration::{
        ACTIVITY_PLAYER_FILE, ActivityPlayerPrefs, FileImportOutcome, LoadedPrefs,
        delete_old_electron_data, run_file_import_with,
    };

    let electron = TempDir::new("e2e-electron");
    let native = TempDir::new("e2e-native");

    let over_max = "z".repeat(PASSWORD_MAX_BYTES + 10);
    let servers_json = serde_json::json!([
        { "id": "srv-a", "nickname": "Alpha", "host": "a.example", "username": "ada", "password": "pw-a" },
        { "id": "srv-empty", "nickname": "Empty", "host": "b.example", "username": "bob", "password": "" },
        { "id": "srv-long", "nickname": "Long", "host": "c.example", "username": "carol", "password": over_max }
    ]);
    fs::write(
        electron.path().join(SERVERS_FILE),
        serde_json::json!({ "plain": servers_json.to_string() }).to_string(),
    )
    .unwrap();

    let mut expected_settings = NativeSettings::default();
    expected_settings.appearance.theme = ThemeId::Gruvbox;
    expected_settings.general.check_updates_on_launch = false;
    let expected_player = ActivityPlayerPrefs {
        volume: 60,
        muted: false,
        subtitles: true,
    };

    let outcome = run_file_import_with(
        native.path(),
        Some(electron.path()),
        |dir| read_servers_linux_with_v11_lookup(dir, || Ok(Vec::new())),
        |_| LoadedPrefs {
            settings: expected_settings.clone(),
            activity_player: Some(expected_player),
            device_reset_notice: true,
            warnings: 0,
        },
    )
    .unwrap();

    let FileImportOutcome::Imported { state } = outcome else {
        panic!("expected Imported, got {outcome:?}");
    };
    assert_eq!(
        state.phase,
        MigrationPhase::FilesDone {
            pending_ids: vec!["srv-a".into()]
        }
    );
    assert!(state.device_reset_notice);
    assert!(!state.servers_decrypt_failed_notice);
    assert!(!state.can_offer_cleanup());
    assert!(delete_old_electron_data(native.path()).is_err());

    let written_settings: NativeSettings =
        serde_json::from_slice(&fs::read(native.path().join(NATIVE_SETTINGS_FILE)).unwrap())
            .unwrap();
    assert_eq!(written_settings, expected_settings);

    let written_player: ActivityPlayerPrefs =
        serde_json::from_slice(&fs::read(native.path().join(ACTIVITY_PLAYER_FILE)).unwrap())
            .unwrap();
    assert_eq!(written_player, expected_player);

    let bookmarks_val: serde_json::Value =
        serde_json::from_slice(&fs::read(native.path().join(BOOKMARKS_FILE)).unwrap()).unwrap();
    let list = bookmarks_val["bookmarks"].as_array().unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[0]["id"], "srv-a");
    assert_eq!(list[1]["id"], "srv-empty");
    assert_eq!(list[2]["id"], "srv-long");
}

#[test]
fn file_import_sets_decrypt_failed_notice_and_still_imports_prefs_to_done() {
    use pylon_call_api::{NativeSettings, ThemeId};
    use pylon_client_host::migration::{FileImportOutcome, LoadedPrefs, run_file_import_with};

    let electron = TempDir::new("decrypt-fail-electron");
    let native = TempDir::new("decrypt-fail-native");
    fs::write(electron.path().join(SERVERS_FILE), r#"{"data":"v20xxx"}"#).unwrap();

    let mut prefs_settings = NativeSettings::default();
    prefs_settings.appearance.theme = ThemeId::Midnight;

    let outcome = run_file_import_with(
        native.path(),
        Some(electron.path()),
        |_| Err(ServersError::DecryptFailed("keyring locked".into())),
        |_| LoadedPrefs {
            settings: prefs_settings.clone(),
            activity_player: None,
            device_reset_notice: true,
            warnings: 0,
        },
    )
    .unwrap();

    let FileImportOutcome::Imported { state } = outcome else {
        panic!("expected Imported, got {outcome:?}");
    };
    // No pending passwords -> straight to Done, keeping both notices.
    assert_eq!(state.phase, MigrationPhase::Done);
    assert!(state.device_reset_notice);
    assert!(state.servers_decrypt_failed_notice);

    let written_settings: NativeSettings =
        serde_json::from_slice(&fs::read(native.path().join(NATIVE_SETTINGS_FILE)).unwrap())
            .unwrap();
    assert_eq!(written_settings.appearance.theme, ThemeId::Midnight);
}

#[test]
fn file_import_recovers_idempotently_from_crashes_at_every_stage_without_duplicates() {
    use pylon_call_api::{NativeSettings, ThemeId};
    use pylon_client_host::migration::{FileImportOutcome, LoadedPrefs, run_file_import_with};

    let electron = TempDir::new("crash-electron");
    let servers_json = serde_json::json!([
        { "id": "", "nickname": "BlankId", "host": "h1.example", "username": "ada", "password": "pw1" },
        { "id": "dup", "nickname": "FirstDup", "host": "h2.example", "username": "bob", "password": "pw2" },
        { "id": "dup", "nickname": "SecondDup", "host": "h2.example", "username": "bob", "password": "pw3" }
    ]);
    fs::write(
        electron.path().join(SERVERS_FILE),
        serde_json::json!({ "plain": servers_json.to_string() }).to_string(),
    )
    .unwrap();

    let expected_servers =
        read_servers_linux_with_v11_lookup(electron.path(), || Ok(Vec::new())).unwrap();
    let expected_ids = expected_servers.pending_keyring_ids();
    assert_eq!(expected_ids.len(), 3);

    let run_once = |native_dir: &Path| {
        let mut settings = NativeSettings::default();
        settings.appearance.theme = ThemeId::Aurora;
        run_file_import_with(
            native_dir,
            None,
            |dir| read_servers_linux_with_v11_lookup(dir, || Ok(Vec::new())),
            |_| LoadedPrefs {
                settings,
                activity_player: None,
                device_reset_notice: false,
                warnings: 0,
            },
        )
        .unwrap()
    };

    // Case 1: killed right after writing `Started` (no settings.json or bookmarks.json yet).
    let crash_after_started = TempDir::new("crash-started");
    MigrationState::started(electron.path().to_path_buf())
        .save(crash_after_started.path())
        .unwrap();
    let FileImportOutcome::Imported { state } = run_once(crash_after_started.path()) else {
        panic!("expected Imported after Started crash");
    };
    assert_eq!(state.pending_ids(), expected_ids.as_slice());

    // Case 2: killed after writing `settings.json` only (still `Started`).
    let crash_after_settings = TempDir::new("crash-settings-only");
    MigrationState::started(electron.path().to_path_buf())
        .save(crash_after_settings.path())
        .unwrap();
    fs::write(
        crash_after_settings.path().join(NATIVE_SETTINGS_FILE),
        r#"{"version":1}"#,
    )
    .unwrap();
    let FileImportOutcome::Imported { state } = run_once(crash_after_settings.path()) else {
        panic!("expected Imported after settings-only crash");
    };
    assert_eq!(state.pending_ids(), expected_ids.as_slice());
    let reloaded_settings: NativeSettings = serde_json::from_slice(
        &fs::read(crash_after_settings.path().join(NATIVE_SETTINGS_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(reloaded_settings.appearance.theme, ThemeId::Aurora);

    // Case 3: killed after writing `bookmarks.json` only (still `Started`).
    let crash_after_bookmarks = TempDir::new("crash-bookmarks-only");
    MigrationState::started(electron.path().to_path_buf())
        .save(crash_after_bookmarks.path())
        .unwrap();
    fs::write(
        crash_after_bookmarks.path().join(BOOKMARKS_FILE),
        r#"{"bookmarks":[{"id":"stale","nickname":"Stale","host":"old","username":"old"}]}"#,
    )
    .unwrap();
    let FileImportOutcome::Imported { state } = run_once(crash_after_bookmarks.path()) else {
        panic!("expected Imported after bookmarks-only crash");
    };
    assert_eq!(state.pending_ids(), expected_ids.as_slice());
    let bm: serde_json::Value = serde_json::from_slice(
        &fs::read(crash_after_bookmarks.path().join(BOOKMARKS_FILE)).unwrap(),
    )
    .unwrap();
    let bm_ids: Vec<&str> = bm["bookmarks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(bm_ids, expected_ids);

    // Case 4: killed after `FilesDone` -> next start returns ResumePasswords and does not overwrite
    // user changes made to `settings.json` or `bookmarks.json`.
    let custom_settings = r#"{"version":1,"appearance":{"theme":"daylight"}}"#;
    fs::write(
        crash_after_bookmarks.path().join(NATIVE_SETTINGS_FILE),
        custom_settings,
    )
    .unwrap();
    let next = run_once(crash_after_bookmarks.path());
    assert_eq!(
        next,
        FileImportOutcome::ResumePasswords {
            source_dir: electron.path().to_path_buf(),
            pending_ids: expected_ids,
        }
    );
    assert_eq!(
        fs::read_to_string(crash_after_bookmarks.path().join(NATIVE_SETTINGS_FILE)).unwrap(),
        custom_settings
    );
}

#[test]
fn file_import_skips_existing_native_settings_or_missing_electron_and_validates_cleanup() {
    use pylon_client_host::migration::{
        FileImportOutcome, delete_old_electron_data, run_file_import,
    };

    let electron = TempDir::new("skip-electron");
    fs::write(electron.path().join(SERVERS_FILE), r#"{"plain":"[]"}"#).unwrap();

    // Existing `settings.json`-only native profile records `Skipped` and never overwrites it.
    let existing = TempDir::new("skip-existing-settings");
    let original = r#"{"version":1,"appearance":{"theme":"mocha"}}"#;
    fs::write(existing.path().join(NATIVE_SETTINGS_FILE), original).unwrap();
    assert_eq!(
        run_file_import(existing.path(), Some(electron.path())).unwrap(),
        FileImportOutcome::Skipped
    );
    assert_eq!(
        fs::read_to_string(existing.path().join(NATIVE_SETTINGS_FILE)).unwrap(),
        original
    );
    let LoadOutcome::Loaded(skipped_state) = MigrationState::load(existing.path()).unwrap() else {
        panic!("expected Skipped state recorded");
    };
    assert!(skipped_state.is_skipped());
    assert!(!skipped_state.can_offer_cleanup());
    assert!(delete_old_electron_data(existing.path()).is_err());

    // Missing Electron folder records `Skipped`.
    let fresh = TempDir::new("skip-no-electron");
    let absent_electron = fresh.path().join("does-not-exist");
    assert_eq!(
        run_file_import(fresh.path(), Some(&absent_electron)).unwrap(),
        FileImportOutcome::Skipped
    );
    let LoadOutcome::Loaded(no_elec_state) = MigrationState::load(fresh.path()).unwrap() else {
        panic!("expected Skipped state recorded");
    };
    assert!(no_elec_state.is_skipped());

    // Cleanup rejects root/relative/native paths and removes valid recorded folder once Done.
    let cleanup_data = TempDir::new("cleanup-data");
    for unsafe_dir in [
        PathBuf::from("/"),
        PathBuf::from("relative/path"),
        cleanup_data.path().to_path_buf(),
    ] {
        MigrationState::done(Some(unsafe_dir))
            .save(cleanup_data.path())
            .unwrap();
        assert!(delete_old_electron_data(cleanup_data.path()).is_err());
    }

    let removable = TempDir::new("cleanup-target");
    fs::write(removable.path().join(SERVERS_FILE), r#"{"plain":"[]"}"#).unwrap();
    MigrationState::done(Some(removable.path().to_path_buf()))
        .save(cleanup_data.path())
        .unwrap();
    assert!(removable.path().is_dir());
    delete_old_electron_data(cleanup_data.path()).unwrap();
    assert!(!removable.path().exists());
}
