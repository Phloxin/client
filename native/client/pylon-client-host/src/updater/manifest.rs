//! Signed update manifest fetching, Ed25519 verification, schema gating, and URL policy checks.

use std::time::Duration;

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as BASE64_STANDARD, STANDARD_NO_PAD as BASE64_NO_PAD},
};
use ed25519_dalek::{Signature, VerifyingKey};
use reqwest::redirect::Policy as RedirectPolicy;
use semver::Version;
use serde::{Deserialize, Serialize};

use super::{InstallKind, UpdateError, download::safe_filename_from_url};

/// Default base URL for fetching `native.json` and `native.json.sig`.
pub const DEFAULT_UPDATE_BASE_URL: &str =
    "https://github.com/Phloxin/client/releases/latest/download/";

/// Required origin prefix for all production release URLs and release notes URLs.
pub const GITHUB_REPO_PREFIX: &str = "https://github.com/Phloxin/client/";

/// GitHub releases page offered when the signed manifest uses an unsupported future schema.
pub const RELEASES_PAGE_URL: &str = "https://github.com/Phloxin/client/releases";

/// Environment variable overriding `DEFAULT_UPDATE_BASE_URL` (e.g. for prerelease testing).
pub const UPDATE_URL_ENV_VAR: &str = "PYLON_UPDATE_URL";

/// Test-only environment variable supplying a 64-char hex Ed25519 public key when `--test-hooks`
/// is enabled. Ignored in all production runs.
pub const UPDATE_TEST_PUBKEY_ENV_VAR: &str = "PYLON_UPDATE_TEST_PUBKEY";

/// Supported `native.json` schema version.
pub const SUPPORTED_MANIFEST_SCHEMA: u32 = 1;

/// Maximum accepted byte length of `native.json`.
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// Maximum accepted byte length of `native.json.sig`.
pub const MAX_SIGNATURE_BYTES: usize = 1024;

/// Maximum accepted installer file size (1 GiB).
pub const MAX_INSTALLER_BYTES: u64 = 1024 * 1024 * 1024;

/// Default timeout for manifest and signature HTTP requests.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Maximum HTTP redirects followed for GitHub Releases CDN downloads.
const MAX_REDIRECTS: usize = 10;

/// Compiled-in 32-byte Ed25519 public key for verifying `native.json.sig`.
pub const UPDATE_VERIFYING_KEY: [u8; 32] = [
    0x64, 0x14, 0xcf, 0xd8, 0x9c, 0x4b, 0x46, 0xea, 0x24, 0x6b, 0xfd, 0x46, 0xd7, 0x38, 0xff, 0x2c,
    0x8a, 0x7d, 0x19, 0x47, 0x7a, 0x78, 0x40, 0x05, 0x72, 0x18, 0x58, 0xd4, 0x20, 0x82, 0x72, 0xd9,
];

/// Configuration governing where and how update manifests are fetched and verified.
#[derive(Clone, Debug)]
pub struct UpdaterConfig {
    /// Base URL ending in `/` where `native.json` and `native.json.sig` are hosted.
    pub base_url: String,
    /// 32-byte Ed25519 public key used to verify `native.json.sig`.
    pub verifying_key: [u8; 32],
    /// Allows local `http://` test feeds when running under `--test-hooks` or unit tests.
    /// Must always be `false` in production builds.
    pub allow_insecure_test_feed: bool,
    /// Request timeout for fetching `native.json` and `native.json.sig`.
    pub request_timeout: Duration,
}

impl Default for UpdaterConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_UPDATE_BASE_URL.to_owned(),
            verifying_key: UPDATE_VERIFYING_KEY,
            allow_insecure_test_feed: false,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

impl UpdaterConfig {
    /// Constructs configuration from defaults and `PYLON_UPDATE_URL`.
    ///
    /// Local non-GitHub feeds and `PYLON_UPDATE_TEST_PUBKEY` are ONLY honored when
    /// `allow_test_hooks` is `true` (explicit `--test-hooks` CLI flag).
    pub fn from_env(allow_test_hooks: bool) -> Self {
        let mut cfg = Self::default();
        if let Ok(url) = std::env::var(UPDATE_URL_ENV_VAR) {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                cfg.base_url = ensure_trailing_slash(trimmed);
                if allow_test_hooks && !cfg.base_url.starts_with(GITHUB_REPO_PREFIX) {
                    cfg.allow_insecure_test_feed = true;
                }
            }
        }
        if allow_test_hooks
            && let Ok(hex_key) = std::env::var(UPDATE_TEST_PUBKEY_ENV_VAR)
            && let Ok(bytes) = hex::decode(hex_key.trim())
            && let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice())
        {
            cfg.verifying_key = arr;
        }
        cfg
    }
}

/// One downloadable release artifact entry inside `native.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFile {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// Platform artifact map inside `native.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFiles {
    #[serde(default)]
    pub windows: Option<ReleaseFile>,
    #[serde(default)]
    pub appimage: Option<ReleaseFile>,
    #[serde(default)]
    pub deb: Option<ReleaseFile>,
}

/// Verified and validated `native.json` update manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub schema: u32,
    pub version: Version,
    pub notes_url: String,
    pub files: ReleaseFiles,
}

impl UpdateManifest {
    /// Returns the downloadable artifact matching `kind`, if present in the manifest.
    pub fn file_for(&self, kind: &InstallKind) -> Option<&ReleaseFile> {
        match kind {
            InstallKind::WindowsPerUser | InstallKind::WindowsPerMachine => {
                self.files.windows.as_ref()
            }
            InstallKind::AppImage { .. } => self.files.appimage.as_ref(),
            InstallKind::Deb => self.files.deb.as_ref(),
            InstallKind::Nix | InstallKind::Unsupported => None,
        }
    }
}

/// Outcome of checking for updates against a signed manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckResult {
    /// Running version is equal to or newer than the published manifest version.
    UpToDate,
    /// A strictly newer verified release is available.
    Available(Box<UpdateManifest>),
    /// A validly signed manifest exists, but its `schema` is not supported by this client.
    UnsupportedSchema { releases_url: String },
}

#[derive(Deserialize)]
struct SchemaProbe {
    schema: u32,
}

/// Builds a `reqwest::Client` using the shared workspace `rustls` + `aws-lc-rs` TLS configuration.
pub(crate) fn build_http_client(
    user_agent_version: Option<&Version>,
    allow_insecure_test_feed: bool,
    request_timeout: Option<Duration>,
    read_timeout: Option<Duration>,
) -> Result<reqwest::Client, UpdateError> {
    let mut tls = pylon_call_core::auth::default_tls_config();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    let redirect = RedirectPolicy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if !allow_insecure_test_feed && attempt.url().scheme() != "https" {
            attempt.error("refusing non-HTTPS redirect")
        } else {
            attempt.follow()
        }
    });
    let user_agent = match user_agent_version {
        Some(ver) => format!("Pylon/{ver}"),
        None => "Pylon".to_owned(),
    };
    let mut builder = reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(user_agent)
        .referer(false)
        .connect_timeout(Duration::from_secs(15))
        .redirect(redirect);
    if let Some(timeout) = request_timeout {
        builder = builder.timeout(timeout);
    }
    if let Some(timeout) = read_timeout {
        builder = builder.read_timeout(timeout);
    }
    builder
        .build()
        .map_err(|err| UpdateError::Http(err.to_string()))
}

/// Fetches `native.json` and `native.json.sig`, verifies the signature over raw bytes, and parses
/// and validates the manifest.
pub async fn check_for_update(
    config: &UpdaterConfig,
    current_version: &Version,
) -> Result<UpdateCheckResult, UpdateError> {
    let base = validate_base_url(config)?;
    let client = build_http_client(
        Some(current_version),
        config.allow_insecure_test_feed,
        Some(config.request_timeout),
        Some(config.request_timeout),
    )?;
    let manifest_url = format!("{base}native.json");
    let sig_url = format!("{base}native.json.sig");

    let manifest_bytes = fetch_bounded(&client, &manifest_url, MAX_MANIFEST_BYTES).await?;
    let sig_bytes = fetch_bounded(&client, &sig_url, MAX_SIGNATURE_BYTES).await?;

    verify_and_parse_manifest(&manifest_bytes, &sig_bytes, current_version, config)
}

async fn fetch_bounded(
    client: &reqwest::Client,
    url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, UpdateError> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| UpdateError::Http(err.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(UpdateError::HttpStatus(status.as_u16()));
    }
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return Err(UpdateError::ResponseTooLarge {
            limit: max_bytes as u64,
        });
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| UpdateError::Http(err.to_string()))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(UpdateError::ResponseTooLarge {
                limit: max_bytes as u64,
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Verifies `sig_bytes` over the exact raw `manifest_bytes` BEFORE any JSON parsing, then checks
/// `schema`, version monotonicity, URL origin/version rules, SHA-256 format, and size bounds.
pub fn verify_and_parse_manifest(
    manifest_bytes: &[u8],
    sig_bytes: &[u8],
    current_version: &Version,
    config: &UpdaterConfig,
) -> Result<UpdateCheckResult, UpdateError> {
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::ResponseTooLarge {
            limit: MAX_MANIFEST_BYTES as u64,
        });
    }
    if sig_bytes.len() > MAX_SIGNATURE_BYTES {
        return Err(UpdateError::ResponseTooLarge {
            limit: MAX_SIGNATURE_BYTES as u64,
        });
    }

    // 1. Verify Ed25519 signature over raw manifest bytes BEFORE parsing any JSON.
    verify_manifest_signature(manifest_bytes, sig_bytes, &config.verifying_key)?;

    // 2. Inspect `schema` before full deserialization so future schema versions gracefully direct
    // the user to the releases page.
    let probe: SchemaProbe = serde_json::from_slice(manifest_bytes)
        .map_err(|err| UpdateError::InvalidManifest(err.to_string()))?;
    if probe.schema != SUPPORTED_MANIFEST_SCHEMA {
        return Ok(UpdateCheckResult::UnsupportedSchema {
            releases_url: RELEASES_PAGE_URL.to_owned(),
        });
    }

    // 3. Parse full schema-1 manifest.
    let mut manifest: UpdateManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|err| UpdateError::InvalidManifest(err.to_string()))?;

    // 4. Require strictly higher version (equal or downgrade returns UpToDate).
    if manifest.version <= *current_version {
        return Ok(UpdateCheckResult::UpToDate);
    }

    // 5. Enforce URL origin, version pinning, SHA-256 format, and size bounds.
    let base = validate_base_url(config)?;
    validate_notes_url(&manifest.notes_url, &base, config.allow_insecure_test_feed)?;
    for file in [
        &mut manifest.files.windows,
        &mut manifest.files.appimage,
        &mut manifest.files.deb,
    ]
    .into_iter()
    .flatten()
    {
        validate_release_file(
            file,
            &manifest.version,
            &base,
            config.allow_insecure_test_feed,
        )?;
    }

    Ok(UpdateCheckResult::Available(Box::new(manifest)))
}

fn verify_manifest_signature(
    manifest_bytes: &[u8],
    sig_bytes: &[u8],
    verifying_key_bytes: &[u8; 32],
) -> Result<(), UpdateError> {
    if verifying_key_bytes.iter().all(|&b| b == 0) {
        return Err(UpdateError::UnconfiguredKey);
    }
    let key =
        VerifyingKey::from_bytes(verifying_key_bytes).map_err(|_| UpdateError::UnconfiguredKey)?;
    let sig_arr = decode_signature_bytes(sig_bytes).ok_or(UpdateError::InvalidSignature)?;
    let signature = Signature::from_bytes(&sig_arr);
    key.verify_strict(manifest_bytes, &signature)
        .map_err(|_| UpdateError::InvalidSignature)
}

fn decode_signature_bytes(raw: &[u8]) -> Option<[u8; 64]> {
    if raw.len() == 64 {
        return <[u8; 64]>::try_from(raw).ok();
    }
    let text = std::str::from_utf8(raw).ok()?.trim();
    let decoded = BASE64_STANDARD
        .decode(text)
        .or_else(|_| BASE64_NO_PAD.decode(text))
        .ok()?;
    <[u8; 64]>::try_from(decoded.as_slice()).ok()
}

pub(crate) fn validate_base_url(config: &UpdaterConfig) -> Result<String, UpdateError> {
    let trimmed = config.base_url.trim();
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(UpdateError::InvalidUrl(
            "update base URL must not contain query parameters or fragments".into(),
        ));
    }
    let normalized = ensure_trailing_slash(trimmed);
    reject_url_hazards(&normalized)?;
    if !config.allow_insecure_test_feed {
        if !normalized.starts_with(GITHUB_REPO_PREFIX) {
            return Err(UpdateError::InvalidUrl(format!(
                "update base URL must start with {GITHUB_REPO_PREFIX}"
            )));
        }
    } else if !normalized.starts_with("http://") && !normalized.starts_with("https://") {
        return Err(UpdateError::InvalidUrl(
            "test update base URL must use http:// or https://".into(),
        ));
    }
    Ok(normalized)
}

fn validate_notes_url(
    url: &str,
    normalized_base: &str,
    allow_insecure_test_feed: bool,
) -> Result<(), UpdateError> {
    reject_url_hazards(url)?;
    if allow_insecure_test_feed {
        if !url.starts_with(GITHUB_REPO_PREFIX) && !url.starts_with(normalized_base) {
            return Err(UpdateError::InvalidUrl(format!(
                "notes_url must start with {GITHUB_REPO_PREFIX} or the configured test base URL"
            )));
        }
    } else if !url.starts_with(GITHUB_REPO_PREFIX) {
        return Err(UpdateError::InvalidUrl(format!(
            "notes_url must start with {GITHUB_REPO_PREFIX}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_release_file(
    file: &mut ReleaseFile,
    version: &Version,
    normalized_base: &str,
    allow_insecure_test_feed: bool,
) -> Result<(), UpdateError> {
    validate_release_file_url(
        &file.url,
        version,
        normalized_base,
        allow_insecure_test_feed,
    )?;
    if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::InvalidManifest(
            "sha256 must be 64 hexadecimal characters".into(),
        ));
    }
    file.sha256 = file.sha256.to_ascii_lowercase();
    if file.size == 0 || file.size > MAX_INSTALLER_BYTES {
        return Err(UpdateError::InvalidManifest(format!(
            "invalid file size {} (must be 1..={MAX_INSTALLER_BYTES})",
            file.size
        )));
    }
    Ok(())
}

pub(crate) fn validate_release_file_url(
    url: &str,
    version: &Version,
    normalized_base: &str,
    allow_insecure_test_feed: bool,
) -> Result<(), UpdateError> {
    reject_url_hazards(url)?;
    if url.contains('?') || url.contains('#') {
        return Err(UpdateError::InvalidUrl(
            "release file URL must not contain query parameters or fragments".into(),
        ));
    }
    if url.contains("/latest/") || url.ends_with("/latest") {
        return Err(UpdateError::InvalidUrl(
            "release file URL must be version-pinned and never reference /latest/".into(),
        ));
    }
    if allow_insecure_test_feed {
        if !url.starts_with(normalized_base) {
            return Err(UpdateError::InvalidUrl(
                "test release file URL must start with the configured test base URL".into(),
            ));
        }
        let ver_str = version.to_string();
        if !url.contains(&format!("v{ver_str}")) && !url.contains(&ver_str) {
            return Err(UpdateError::InvalidUrl(format!(
                "test release file URL must include version {ver_str}"
            )));
        }
    } else {
        let expected_prefix = format!("{GITHUB_REPO_PREFIX}releases/download/v{version}/");
        let Some(remainder) = url.strip_prefix(&expected_prefix) else {
            return Err(UpdateError::InvalidUrl(format!(
                "release file URL must start with {expected_prefix}"
            )));
        };
        if remainder.is_empty() || remainder.contains('/') {
            return Err(UpdateError::InvalidUrl(
                "release file URL must point directly to a single artifact filename".into(),
            ));
        }
    }
    let _ = safe_filename_from_url(url)?;
    Ok(())
}

fn reject_url_hazards(url: &str) -> Result<(), UpdateError> {
    if url.is_empty()
        || url
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7f || b == b'\\' || b == b'\0')
    {
        return Err(UpdateError::InvalidUrl(
            "URL contains invalid or whitespace characters".into(),
        ));
    }
    // Check path segments for `.` or `..` (including percent-encoded `%2e`).
    let lower = url.to_ascii_lowercase();
    if lower.contains("%2e") || lower.contains("%2f") || lower.contains("%5c") {
        return Err(UpdateError::InvalidUrl(
            "URL contains disallowed percent-encoded path characters".into(),
        ));
    }
    if let Some((_, after_scheme)) = url.split_once("://") {
        for segment in after_scheme.split('/').skip(1) {
            if segment == "." || segment == ".." {
                return Err(UpdateError::InvalidUrl(
                    "URL must not contain path traversal segments".into(),
                ));
            }
        }
    } else {
        return Err(UpdateError::InvalidUrl("URL is missing a scheme".into()));
    }
    Ok(())
}

fn ensure_trailing_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}
