//! Read-only parser and cross-platform decryptor for Electron's `servers.json`.
//!
//! All derived keys, decrypted JSON buffers, and individual passwords are wrapped in
//! [`zeroize::Zeroizing`] and redacted from `Debug` output so secret bytes are scrubbed on drop
//! and never logged.

use std::{collections::HashSet, fmt, fs, io, path::Path};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit as AeadKeyInit},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::keychain::{Bookmark, PASSWORD_MAX_BYTES};

/// File name of Electron's saved server list inside its `userData` directory.
pub const SERVERS_FILE: &str = "servers.json";
/// File name of Chromium/Electron's `Local State` JSON inside its `userData` directory (Windows).
pub const LOCAL_STATE_FILE: &str = "Local State";

const MAX_SERVERS_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_LOCAL_STATE_BYTES: u64 = 16 * 1024 * 1024;

const LINUX_V10_PASSWORD: &[u8] = b"peanuts";
const LINUX_PBKDF2_SALT: &[u8] = b"saltysalt";
const LINUX_PBKDF2_ITERATIONS: u32 = 1;
const LINUX_CBC_IV: [u8; 16] = [b' '; 16];

const WINDOWS_DPAPI_KEY_PREFIX: &[u8] = b"DPAPI";
const WINDOWS_GCM_NONCE_LEN: usize = 12;
const WINDOWS_GCM_TAG_LEN: usize = 16;

/// Application attribute values tried when looking up Chromium/Electron's `v11` Secret Service key.
#[cfg(target_os = "linux")]
const LINUX_V11_APPLICATIONS: [&str; 5] = ["pylon", "Pylon", "chromium", "chrome", "Electron"];
#[cfg(target_os = "linux")]
const LINUX_V11_SCHEMA: &str = "chrome_libsecret_os_crypt_password_v2";

/// Classification of a migrated server's password relative to [`PASSWORD_MAX_BYTES`].
#[derive(Clone, PartialEq, Eq)]
pub enum MigratedPassword {
    /// No password was stored for this server.
    Empty,
    /// Non-empty password within `PASSWORD_MAX_BYTES`, eligible for OS keyring storage.
    Storable(Zeroizing<String>),
    /// Password exceeds `PASSWORD_MAX_BYTES`; cannot be written to the OS keyring and is excluded
    /// from the migration pending list so migration can still reach `Done`.
    TooLong(Zeroizing<String>),
}

impl MigratedPassword {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    pub fn is_storable(&self) -> bool {
        matches!(self, Self::Storable(_))
    }

    pub fn is_too_long(&self) -> bool {
        matches!(self, Self::TooLong(_))
    }

    pub fn expose(&self) -> Option<&str> {
        match self {
            Self::Empty => None,
            Self::Storable(s) | Self::TooLong(s) => Some(s.as_str()),
        }
    }
}

impl fmt::Debug for MigratedPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("MigratedPassword::Empty"),
            Self::Storable(_) => f.write_str("MigratedPassword::Storable(<redacted>)"),
            Self::TooLong(_) => f.write_str("MigratedPassword::TooLong(<redacted>)"),
        }
    }
}

/// A validated server entry ready to be written into `bookmarks.json` and the OS keyring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigratedServer {
    pub bookmark: Bookmark,
    pub password: MigratedPassword,
}

/// Result of reading and validating Electron's `servers.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedServers {
    pub servers: Vec<MigratedServer>,
    /// Entries skipped because `host` or `username` was blank.
    pub skipped_invalid: usize,
    /// Entries whose password exceeded `PASSWORD_MAX_BYTES`.
    pub oversized_passwords: usize,
}

impl LoadedServers {
    /// Bookmark IDs whose passwords should be persisted to the OS keyring.
    pub fn pending_keyring_ids(&self) -> Vec<String> {
        self.servers
            .iter()
            .filter(|server| server.password.is_storable())
            .map(|server| server.bookmark.id.clone())
            .collect()
    }
}

/// Failure modes when reading or decrypting Electron's `servers.json`.
///
/// Error messages never include secret bytes, ciphertexts, or raw file contents.
#[derive(Debug)]
pub enum ServersError {
    NotFound,
    Io(io::Error),
    FileTooLarge,
    InvalidFormat(String),
    DecryptFailed(String),
    UnsupportedEncryption(&'static str),
}

impl fmt::Display for ServersError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("servers.json not found"),
            Self::Io(err) => write!(f, "failed to read servers.json: {err}"),
            Self::FileTooLarge => f.write_str("servers.json exceeds maximum supported size"),
            Self::InvalidFormat(msg) => write!(f, "invalid servers.json format: {msg}"),
            Self::DecryptFailed(msg) => write!(f, "failed to decrypt servers.json: {msg}"),
            Self::UnsupportedEncryption(tag) => {
                write!(f, "unsupported servers.json encryption format: {tag}")
            }
        }
    }
}

impl std::error::Error for ServersError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

/// Reads, decrypts, and validates `<electron_dir>/servers.json` using the current platform's
/// decryption path. Never writes to `electron_dir`.
pub fn read_servers(electron_dir: &Path) -> Result<LoadedServers, ServersError> {
    #[cfg(target_os = "linux")]
    {
        read_servers_linux_with_v11_lookup(electron_dir, fetch_linux_v11_passphrases)
    }
    #[cfg(target_os = "windows")]
    {
        read_servers_windows_with_dpapi(electron_dir, dpapi_unprotect)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let raw =
            read_capped_secret_file(&electron_dir.join(SERVERS_FILE), MAX_SERVERS_FILE_BYTES)?;
        let envelope = parse_envelope(&raw)?;
        if let Some(plain) = envelope.plain {
            return parse_servers_array(&plain.0);
        }
        Err(ServersError::UnsupportedEncryption("unsupported platform"))
    }
}

/// Linux reader with injectable `v11` Secret Service passphrase lookup.
pub fn read_servers_linux_with_v11_lookup<F>(
    electron_dir: &Path,
    lookup_v11: F,
) -> Result<LoadedServers, ServersError>
where
    F: FnOnce() -> Result<Vec<Zeroizing<Vec<u8>>>, ServersError>,
{
    let raw = read_capped_secret_file(&electron_dir.join(SERVERS_FILE), MAX_SERVERS_FILE_BYTES)?;
    let envelope = parse_envelope(&raw)?;

    if let Some(data_b64) = envelope.data.as_deref().filter(|s| !s.trim().is_empty()) {
        match decrypt_linux_envelope_data(data_b64, lookup_v11) {
            Ok(json) => return parse_servers_array(&json),
            Err(err) => {
                if let Some(plain) = envelope.plain {
                    tracing::warn!(
                        %err,
                        "encrypted servers.json payload could not be decrypted; falling back to plain field"
                    );
                    return parse_servers_array(&plain.0);
                }
                return Err(err);
            }
        }
    }

    if let Some(plain) = envelope.plain {
        return parse_servers_array(&plain.0);
    }

    Err(ServersError::InvalidFormat(
        "envelope has neither data nor plain field".into(),
    ))
}

/// Windows reader with injectable DPAPI unprotect function.
pub fn read_servers_windows_with_dpapi<F>(
    electron_dir: &Path,
    mut unprotect: F,
) -> Result<LoadedServers, ServersError>
where
    F: FnMut(&[u8]) -> Result<Zeroizing<Vec<u8>>, ServersError>,
{
    let raw = read_capped_secret_file(&electron_dir.join(SERVERS_FILE), MAX_SERVERS_FILE_BYTES)?;
    let envelope = parse_envelope(&raw)?;

    if let Some(data_b64) = envelope.data.as_deref().filter(|s| !s.trim().is_empty()) {
        match decrypt_windows_envelope_data(electron_dir, data_b64, &mut unprotect) {
            Ok(json) => return parse_servers_array(&json),
            Err(err) => {
                if let Some(plain) = envelope.plain {
                    tracing::warn!(
                        %err,
                        "encrypted servers.json payload could not be decrypted; falling back to plain field"
                    );
                    return parse_servers_array(&plain.0);
                }
                return Err(err);
            }
        }
    }

    if let Some(plain) = envelope.plain {
        return parse_servers_array(&plain.0);
    }

    Err(ServersError::InvalidFormat(
        "envelope has neither data nor plain field".into(),
    ))
}

/// Decrypts Chromium/Electron Linux `v10` or `v11` ciphertext (bytes *after* the 3-byte prefix)
/// using PBKDF2-HMAC-SHA1 (`saltysalt`, 1 iteration, 16-byte key) and AES-128-CBC with an IV of
/// 16 ASCII space bytes (`0x20`) and PKCS#7 padding.
pub fn decrypt_linux_aes128_cbc(
    ciphertext: &[u8],
    passphrase: &[u8],
) -> Result<Zeroizing<Vec<u8>>, ServersError> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(ServersError::DecryptFailed(
            "invalid AES-128-CBC ciphertext length".into(),
        ));
    }
    let mut key = Zeroizing::new([0u8; 16]);
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(
        passphrase,
        LINUX_PBKDF2_SALT,
        LINUX_PBKDF2_ITERATIONS,
        &mut *key,
    );
    let mut buf = Zeroizing::new(ciphertext.to_vec());
    let decryptor = cbc::Decryptor::<aes::Aes128>::new_from_slices(&*key, &LINUX_CBC_IV)
        .map_err(|_| ServersError::DecryptFailed("failed to initialize AES-128-CBC".into()))?;
    let plain = decryptor.decrypt_padded::<Pkcs7>(&mut buf).map_err(|_| {
        ServersError::DecryptFailed("AES-128-CBC decryption or padding failed".into())
    })?;
    Ok(Zeroizing::new(plain.to_vec()))
}

/// Decrypts Chromium/Electron Windows `v10` AES-256-GCM payload (bytes *after* the 3-byte `"v10"`
/// prefix: 12-byte nonce followed by ciphertext and 16-byte tag) using the 32-byte key.
pub fn decrypt_windows_v10_with_key(
    payload_after_prefix: &[u8],
    key: &[u8],
) -> Result<Zeroizing<Vec<u8>>, ServersError> {
    if key.len() != 32 {
        return Err(ServersError::DecryptFailed(
            "unexpected AES-256-GCM key length".into(),
        ));
    }
    if payload_after_prefix.len() < WINDOWS_GCM_NONCE_LEN + WINDOWS_GCM_TAG_LEN {
        return Err(ServersError::DecryptFailed(
            "truncated AES-256-GCM payload".into(),
        ));
    }
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| ServersError::DecryptFailed("failed to initialize AES-256-GCM".into()))?;
    let nonce = Nonce::from_slice(&payload_after_prefix[..WINDOWS_GCM_NONCE_LEN]);
    let plaintext = cipher
        .decrypt(nonce, &payload_after_prefix[WINDOWS_GCM_NONCE_LEN..])
        .map_err(|_| ServersError::DecryptFailed("AES-256-GCM authentication failed".into()))?;
    Ok(Zeroizing::new(plaintext))
}

/// Extracts and base64-decodes the DPAPI-wrapped key blob from Chromium/Electron `Local State`
/// (`os_crypt.encrypted_key`), stripping the required 5-byte `"DPAPI"` prefix.
pub fn extract_windows_local_state_dpapi_blob(
    local_state_json: &[u8],
) -> Result<Zeroizing<Vec<u8>>, ServersError> {
    #[derive(Deserialize)]
    struct LocalState {
        os_crypt: Option<OsCrypt>,
    }
    #[derive(Deserialize)]
    struct OsCrypt {
        encrypted_key: Option<String>,
    }

    let parsed: LocalState = serde_json::from_slice(local_state_json)
        .map_err(|_| ServersError::DecryptFailed("failed to parse Local State JSON".into()))?;
    let key_b64 = parsed
        .os_crypt
        .and_then(|c| c.encrypted_key)
        .ok_or_else(|| {
            ServersError::DecryptFailed("Local State missing os_crypt.encrypted_key".into())
        })?;
    let decoded =
        Zeroizing::new(BASE64_STANDARD.decode(key_b64.trim()).map_err(|_| {
            ServersError::DecryptFailed("invalid base64 in Local State key".into())
        })?);
    let dpapi_blob = decoded
        .strip_prefix(WINDOWS_DPAPI_KEY_PREFIX)
        .ok_or_else(|| {
            ServersError::DecryptFailed("Local State key missing DPAPI prefix".into())
        })?;
    Ok(Zeroizing::new(dpapi_blob.to_vec()))
}

/// Parses a decrypted JSON string containing Electron's saved server array.
pub fn parse_servers_array(json_text: &str) -> Result<LoadedServers, ServersError> {
    let raw_entries: Vec<RawServerEntry> = serde_json::from_str(json_text)
        .map_err(|_| ServersError::InvalidFormat("server list is not a valid JSON array".into()))?;

    let mut seen_ids = HashSet::with_capacity(raw_entries.len());
    let mut servers = Vec::with_capacity(raw_entries.len());
    let mut skipped_invalid = 0usize;
    let mut oversized_passwords = 0usize;

    for (index, entry) in raw_entries.into_iter().enumerate() {
        let host = entry.host.as_deref().unwrap_or("").trim();
        let username = entry.username.as_deref().unwrap_or("").trim();
        if host.is_empty() || username.is_empty() {
            skipped_invalid += 1;
            continue;
        }

        let nickname_trimmed = entry.nickname.as_deref().unwrap_or("").trim();
        let nickname = if nickname_trimmed.is_empty() {
            host.to_owned()
        } else {
            nickname_trimmed.to_owned()
        };

        let candidate_id = entry.id.as_deref().unwrap_or("").trim();
        let id = if candidate_id.is_empty() || seen_ids.contains(candidate_id) {
            deterministic_fallback_id(index, host, username, &seen_ids)
        } else {
            candidate_id.to_owned()
        };
        seen_ids.insert(id.clone());

        let password = match entry.password {
            None => MigratedPassword::Empty,
            Some(SecretString(pw)) if pw.is_empty() => MigratedPassword::Empty,
            Some(SecretString(pw)) if pw.len() > PASSWORD_MAX_BYTES => {
                oversized_passwords += 1;
                MigratedPassword::TooLong(pw)
            }
            Some(SecretString(pw)) => MigratedPassword::Storable(pw),
        };

        servers.push(MigratedServer {
            bookmark: Bookmark {
                id,
                nickname,
                host: host.to_owned(),
                username: username.to_owned(),
            },
            password,
        });
    }

    Ok(LoadedServers {
        servers,
        skipped_invalid,
        oversized_passwords,
    })
}

/// Computes a deterministic UUID-shaped ID from `(index, host, username)` that does not collide
/// with any ID already present in `used_ids`.
pub fn deterministic_fallback_id(
    index: usize,
    host: &str,
    username: &str,
    used_ids: &HashSet<String>,
) -> String {
    for attempt in 0u64.. {
        let mut hasher = Sha256::new();
        hasher.update(b"pylon-electron-migration-id-v1\0");
        hasher.update((index as u64).to_le_bytes());
        hasher.update(attempt.to_le_bytes());
        hasher.update((host.len() as u64).to_le_bytes());
        hasher.update(host.as_bytes());
        hasher.update((username.len() as u64).to_le_bytes());
        hasher.update(username.as_bytes());
        let digest = hasher.finalize();

        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        // RFC 4122 version 5 / variant 1 bit layout so the ID matches standard UUID formatting.
        bytes[6] = (bytes[6] & 0x0f) | 0x50;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;

        let formatted = format_uuid(bytes);
        if !used_ids.contains(&formatted) {
            return formatted;
        }
    }
    unreachable!("u64 attempt counter cannot be exhausted")
}

fn format_uuid(b: [u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15],
    )
}

fn decrypt_linux_envelope_data<F>(
    data_b64: &str,
    lookup_v11: F,
) -> Result<Zeroizing<String>, ServersError>
where
    F: FnOnce() -> Result<Vec<Zeroizing<Vec<u8>>>, ServersError>,
{
    let blob = Zeroizing::new(
        BASE64_STANDARD
            .decode(data_b64.trim())
            .map_err(|_| ServersError::InvalidFormat("data field is not valid base64".into()))?,
    );
    if let Some(ciphertext) = blob.strip_prefix(b"v10") {
        let plain = decrypt_linux_aes128_cbc(ciphertext, LINUX_V10_PASSWORD)?;
        return utf8_zeroizing(plain);
    }
    if let Some(ciphertext) = blob.strip_prefix(b"v11") {
        let passphrases = lookup_v11()?;
        if passphrases.is_empty() {
            return Err(ServersError::DecryptFailed(
                "no Secret Service key found for v11 servers.json".into(),
            ));
        }
        for passphrase in passphrases {
            if let Ok(plain) = decrypt_linux_aes128_cbc(ciphertext, &passphrase)
                && let Ok(text) = utf8_zeroizing(plain)
                && serde_json::from_str::<Vec<serde::de::IgnoredAny>>(&text).is_ok()
            {
                return Ok(text);
            }
        }
        return Err(ServersError::DecryptFailed(
            "none of the Secret Service keys decrypted v11 servers.json".into(),
        ));
    }
    if blob.starts_with(b"v20") {
        return Err(ServersError::UnsupportedEncryption("v20"));
    }
    Err(ServersError::DecryptFailed(
        "unrecognized Linux encrypted payload prefix".into(),
    ))
}

fn decrypt_windows_envelope_data<F>(
    electron_dir: &Path,
    data_b64: &str,
    unprotect: &mut F,
) -> Result<Zeroizing<String>, ServersError>
where
    F: FnMut(&[u8]) -> Result<Zeroizing<Vec<u8>>, ServersError>,
{
    let blob = Zeroizing::new(
        BASE64_STANDARD
            .decode(data_b64.trim())
            .map_err(|_| ServersError::InvalidFormat("data field is not valid base64".into()))?,
    );
    if blob.starts_with(b"v20") {
        return Err(ServersError::UnsupportedEncryption("v20"));
    }
    if blob.starts_with(b"v11") {
        return Err(ServersError::UnsupportedEncryption("v11"));
    }
    if let Some(payload) = blob.strip_prefix(b"v10") {
        let local_state_path = electron_dir.join(LOCAL_STATE_FILE);
        let local_state_bytes = read_capped_secret_file(&local_state_path, MAX_LOCAL_STATE_BYTES)
            .map_err(|err| match err {
            ServersError::NotFound => {
                ServersError::DecryptFailed("Local State file not found for v10 payload".into())
            }
            other => other,
        })?;
        let dpapi_key_blob = extract_windows_local_state_dpapi_blob(&local_state_bytes)?;
        let aes_key = unprotect(&dpapi_key_blob)?;
        let plain = decrypt_windows_v10_with_key(payload, &aes_key)?;
        return utf8_zeroizing(plain);
    }

    // Raw DPAPI blob (no v10/v11/v20 version prefix).
    let plain = unprotect(&blob)?;
    utf8_zeroizing(plain)
}

fn utf8_zeroizing(mut bytes: Zeroizing<Vec<u8>>) -> Result<Zeroizing<String>, ServersError> {
    let taken = std::mem::take(&mut *bytes);
    match String::from_utf8(taken) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(err) => {
            // Re-wrap the invalid bytes so they are scrubbed on drop.
            let _scrub = Zeroizing::new(err.into_bytes());
            Err(ServersError::DecryptFailed(
                "decrypted servers.json payload is not valid UTF-8".into(),
            ))
        }
    }
}

fn read_capped_secret_file(
    path: &Path,
    max_bytes: u64,
) -> Result<Zeroizing<Vec<u8>>, ServersError> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Err(ServersError::NotFound),
        Err(err) => return Err(ServersError::Io(err)),
    };
    if meta.len() > max_bytes {
        return Err(ServersError::FileTooLarge);
    }
    let bytes = fs::read(path).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            ServersError::NotFound
        } else {
            ServersError::Io(err)
        }
    })?;
    Ok(Zeroizing::new(bytes))
}

/// Wrapper that deserializes a JSON string directly into `Zeroizing<String>` so secret bytes are
/// wiped on drop.
struct SecretString(Zeroizing<String>);

impl<'de> Deserialize<'de> for SecretString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct SecretVisitor;
        impl serde::de::Visitor<'_> for SecretVisitor {
            type Value = SecretString;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(SecretString(Zeroizing::new(v.to_owned())))
            }

            fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(SecretString(Zeroizing::new(v)))
            }
        }
        deserializer.deserialize_string(SecretVisitor)
    }
}

#[derive(Deserialize)]
struct ServersEnvelope {
    #[serde(default)]
    data: Option<String>,
    #[serde(default)]
    plain: Option<SecretString>,
}

fn parse_envelope(raw: &[u8]) -> Result<ServersEnvelope, ServersError> {
    serde_json::from_slice(raw)
        .map_err(|_| ServersError::InvalidFormat("file is not valid JSON".into()))
}

#[derive(Deserialize)]
struct RawServerEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    nickname: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<SecretString>,
}

#[cfg(target_os = "linux")]
fn fetch_linux_v11_passphrases() -> Result<Vec<Zeroizing<Vec<u8>>>, ServersError> {
    futures_lite::future::block_on(async {
        let keyring = oo7::Keyring::host().await.map_err(|err| {
            ServersError::DecryptFailed(format!("Secret Service unavailable: {err}"))
        })?;
        keyring.unlock().await.map_err(|err| {
            ServersError::DecryptFailed(format!("Secret Service locked or unavailable: {err}"))
        })?;

        let mut found = Vec::new();
        for app in LINUX_V11_APPLICATIONS {
            let items = match keyring
                .search_items(&[("xdg:schema", LINUX_V11_SCHEMA), ("application", app)])
                .await
            {
                Ok(items) => items,
                Err(err) => {
                    tracing::debug!(%err, app, "Secret Service search failed for v11 application");
                    continue;
                }
            };
            for item in items {
                if item.unlock().await.is_err() {
                    continue;
                }
                if let Ok(secret) = item.secret().await {
                    let bytes = Zeroizing::new(secret.as_bytes().to_vec());
                    if !bytes.is_empty() && !found.iter().any(|existing| existing == &bytes) {
                        found.push(bytes);
                    }
                }
            }
        }
        Ok(found)
    })
}

#[cfg(target_os = "windows")]
fn dpapi_unprotect(ciphertext: &[u8]) -> Result<Zeroizing<Vec<u8>>, ServersError> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };
    use zeroize::Zeroize;

    let cb_data = u32::try_from(ciphertext.len())
        .map_err(|_| ServersError::DecryptFailed("DPAPI blob exceeds u32 length".into()))?;
    let data_in = CRYPT_INTEGER_BLOB {
        cbData: cb_data,
        pbData: ciphertext.as_ptr().cast_mut(),
    };
    let mut data_out = CRYPT_INTEGER_BLOB::default();

    // SAFETY: `data_in` points to `ciphertext` for `cb_data` bytes, `data_out` is a valid
    // zero-initialized out-parameter, and `CRYPTPROTECT_UI_FORBIDDEN` prevents blocking UI prompts.
    unsafe {
        CryptUnprotectData(
            &raw const data_in,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &raw mut data_out,
        )
    }
    .map_err(|err| ServersError::DecryptFailed(format!("DPAPI decryption failed: {err}")))?;

    if data_out.pbData.is_null() {
        return Ok(Zeroizing::new(Vec::new()));
    }

    let len = data_out.cbData as usize;
    // SAFETY: `CryptUnprotectData` allocated `pbData` with `LocalAlloc` of `cbData` bytes.
    // We copy the bytes into a `Zeroizing` buffer, wipe the OS buffer in place, and free it with
    // `LocalFree`.
    Ok(unsafe {
        let slice = std::slice::from_raw_parts_mut(data_out.pbData, len);
        let copy = Zeroizing::new(slice.to_vec());
        slice.zeroize();
        let _ = LocalFree(Some(HLOCAL(data_out.pbData.cast())));
        copy
    })
}
