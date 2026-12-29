use std::{
    fs,
    io::{self, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use pylon_client_host::{
    exit::{APPLY_UPDATE_EXIT_CODE, ExitKind, classify_exit_code},
    instance::InstanceLock,
    updater::{
        ApplyOutcome, DEFAULT_UPDATE_BASE_URL, InstallKind, PENDING_UPDATE_FILE,
        PendingInstallKind, PendingUpdate, RELEASES_PAGE_URL, ReleaseFile, UPDATE_VERIFYING_KEY,
        UpdateCheckResult, UpdateError, UpdaterConfig, Version, WindowsApplyOutcome,
        apply::{
            apply_appimage_in_place, apply_pending_update, consume_pending_update,
            deb_manual_install_banner, deb_pkexec_args, run_deb_install_with,
            run_windows_install_with, strip_windows_verbatim_prefix, verify_pending_installer,
            windows_installer_args, write_pending_update,
        },
        check_for_update, detect_install_kind_with, download_release_file,
        format_update_failed_banner, parse_update_failed_banner, prune_updates_dir,
        safe_filename_from_url, updates_dir, verify_and_parse_manifest,
        verify_file_sha256_and_size,
    },
    windows_install::{WindowsInstallScope, match_install_location},
};
use sha2::{Digest, Sha256};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "pylon-updater-test-{}-{label}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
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

fn test_keypair(seed_byte: u8) -> (SigningKey, [u8; 32]) {
    let signing = SigningKey::from_bytes(&[seed_byte; 32]);
    let verifying = signing.verifying_key().to_bytes();
    (signing, verifying)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn prod_config(verifying_key: [u8; 32]) -> UpdaterConfig {
    UpdaterConfig {
        base_url: DEFAULT_UPDATE_BASE_URL.to_owned(),
        verifying_key,
        allow_insecure_test_feed: false,
        request_timeout: Duration::from_secs(5),
    }
}

fn valid_manifest_json(version: &str, sha: &str, size: u64) -> String {
    serde_json::json!({
        "schema": 1,
        "version": version,
        "notes_url": format!("https://github.com/Phloxin/client/releases/tag/v{version}"),
        "files": {
            "windows": {
                "url": format!("https://github.com/Phloxin/client/releases/download/v{version}/Pylon-Setup-{version}.exe"),
                "sha256": sha,
                "size": size
            },
            "appimage": {
                "url": format!("https://github.com/Phloxin/client/releases/download/v{version}/pylon-{version}.AppImage"),
                "sha256": sha,
                "size": size
            },
            "deb": {
                "url": format!("https://github.com/Phloxin/client/releases/download/v{version}/pylon_{version}_amd64.deb"),
                "sha256": sha,
                "size": size
            }
        }
    })
    .to_string()
}

/// Spawns a single-use HTTP server returning custom responses per path.
fn spawn_http_server(
    routes: Vec<(String, String, Vec<u8>)>,
    truncate_after: Option<usize>,
    advertised_content_length: Option<usize>,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        for _ in 0..routes.len() {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut req = [0u8; 4096];
            let n = stream.read(&mut req).unwrap_or(0);
            let req_line = String::from_utf8_lossy(&req[..n]);
            let path = req_line
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("");
            if let Some((_, status, body)) = routes.iter().find(|(p, _, _)| p == path) {
                let cl = advertised_content_length.unwrap_or(body.len());
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {cl}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(header.as_bytes());
                let to_send = match truncate_after {
                    Some(limit) => &body[..limit.min(body.len())],
                    None => body.as_slice(),
                };
                let _ = stream.write_all(to_send);
                let _ = stream.flush();
            } else {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
    });
    (format!("http://{addr}/"), handle)
}

#[test]
fn signed_manifest_accepts_raw_and_base64_signatures() {
    let (signing, verifying) = test_keypair(0x11);
    let sha = sha256_hex(b"installer-bytes");
    let raw = valid_manifest_json("0.2.1", &sha, 1024);
    let sig = signing.sign(raw.as_bytes());
    let cfg = prod_config(verifying);
    let cur = Version::new(0, 2, 0);

    // Raw 64-byte signature
    let res_raw = verify_and_parse_manifest(raw.as_bytes(), &sig.to_bytes(), &cur, &cfg).unwrap();
    match res_raw {
        UpdateCheckResult::Available(m) => {
            assert_eq!(m.version, Version::new(0, 2, 1));
            assert!(m.files.windows.is_some());
            assert!(m.files.appimage.is_some());
            assert!(m.files.deb.is_some());
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // ASCII base64 signature with trailing newline
    let b64 = format!("{}\n", BASE64_STANDARD.encode(sig.to_bytes()));
    let res_b64 = verify_and_parse_manifest(raw.as_bytes(), b64.as_bytes(), &cur, &cfg).unwrap();
    assert!(matches!(res_b64, UpdateCheckResult::Available(_)));
}

#[test]
fn unconfigured_all_zero_key_fails_closed() {
    let (signing, _) = test_keypair(0x22);
    let sha = sha256_hex(b"payload");
    let raw = valid_manifest_json("0.2.1", &sha, 512);
    let sig = signing.sign(raw.as_bytes());
    let cfg = prod_config(UPDATE_VERIFYING_KEY);
    let err = verify_and_parse_manifest(
        raw.as_bytes(),
        &sig.to_bytes(),
        &Version::new(0, 1, 0),
        &cfg,
    )
    .unwrap_err();
    assert!(matches!(err, UpdateError::UnconfiguredKey), "got {err:?}");
}

#[test]
fn invalid_signature_rejected_before_json_parsing() {
    let (_signing, verifying) = test_keypair(0x33);
    let (wrong_signing, _) = test_keypair(0x44);
    let cfg = prod_config(verifying);
    let cur = Version::new(0, 1, 0);

    // Malformed JSON signed with the wrong key must fail with InvalidSignature, never InvalidManifest.
    let garbage = b"{not even valid json!!!";
    let bad_sig = wrong_signing.sign(garbage);
    let err = verify_and_parse_manifest(garbage, &bad_sig.to_bytes(), &cur, &cfg).unwrap_err();
    assert!(matches!(err, UpdateError::InvalidSignature), "got {err:?}");

    // Tampered valid JSON after signing must also fail with InvalidSignature.
    let (real_signing, verifying2) = test_keypair(0x55);
    let sha = sha256_hex(b"abc");
    let raw = valid_manifest_json("0.2.1", &sha, 128);
    let sig = real_signing.sign(raw.as_bytes());
    let tampered = raw.replace("0.2.1", "0.2.2");
    let err2 = verify_and_parse_manifest(
        tampered.as_bytes(),
        &sig.to_bytes(),
        &cur,
        &prod_config(verifying2),
    )
    .unwrap_err();
    assert!(
        matches!(err2, UpdateError::InvalidSignature),
        "got {err2:?}"
    );
}

#[test]
fn equal_or_lower_version_returns_up_to_date() {
    let (signing, verifying) = test_keypair(0x66);
    let sha = sha256_hex(b"data");
    let raw = valid_manifest_json("0.2.0", &sha, 256);
    let sig = signing.sign(raw.as_bytes());
    let cfg = prod_config(verifying);

    assert_eq!(
        verify_and_parse_manifest(
            raw.as_bytes(),
            &sig.to_bytes(),
            &Version::new(0, 2, 0),
            &cfg
        )
        .unwrap(),
        UpdateCheckResult::UpToDate
    );
    assert_eq!(
        verify_and_parse_manifest(
            raw.as_bytes(),
            &sig.to_bytes(),
            &Version::new(0, 3, 0),
            &cfg
        )
        .unwrap(),
        UpdateCheckResult::UpToDate
    );
}

#[test]
fn unsupported_manifest_schema_returns_releases_page_url() {
    let (signing, verifying) = test_keypair(0x77);
    let future_manifest = serde_json::json!({
        "schema": 2,
        "future_field": "incompatible structure"
    })
    .to_string();
    let sig = signing.sign(future_manifest.as_bytes());
    let cfg = prod_config(verifying);

    let res = verify_and_parse_manifest(
        future_manifest.as_bytes(),
        &sig.to_bytes(),
        &Version::new(0, 2, 0),
        &cfg,
    )
    .unwrap();
    assert_eq!(
        res,
        UpdateCheckResult::UnsupportedSchema {
            releases_url: RELEASES_PAGE_URL.to_owned()
        }
    );
}

#[test]
fn manifest_url_policy_rejects_non_github_latest_wrong_version_and_traversal() {
    let (signing, verifying) = test_keypair(0x88);
    let sha = sha256_hex(b"ok");
    let cfg = prod_config(verifying);
    let cur = Version::new(0, 2, 0);

    let cases = [
        // Non-GitHub notes_url
        serde_json::json!({
            "schema": 1,
            "version": "0.2.1",
            "notes_url": "https://evil.example/Phloxin/client/releases/tag/v0.2.1",
            "files": {}
        }),
        // Non-GitHub file URL
        serde_json::json!({
            "schema": 1,
            "version": "0.2.1",
            "notes_url": "https://github.com/Phloxin/client/releases/tag/v0.2.1",
            "files": {
                "appimage": {
                    "url": "https://evil.example/releases/download/v0.2.1/pylon-0.2.1.AppImage",
                    "sha256": sha,
                    "size": 100
                }
            }
        }),
        // `/latest/` file URL
        serde_json::json!({
            "schema": 1,
            "version": "0.2.1",
            "notes_url": "https://github.com/Phloxin/client/releases/tag/v0.2.1",
            "files": {
                "appimage": {
                    "url": "https://github.com/Phloxin/client/releases/latest/download/pylon-0.2.1.AppImage",
                    "sha256": sha,
                    "size": 100
                }
            }
        }),
        // Wrong version in file URL
        serde_json::json!({
            "schema": 1,
            "version": "0.2.1",
            "notes_url": "https://github.com/Phloxin/client/releases/tag/v0.2.1",
            "files": {
                "deb": {
                    "url": "https://github.com/Phloxin/client/releases/download/v0.2.0/pylon_0.2.0_amd64.deb",
                    "sha256": sha,
                    "size": 100
                }
            }
        }),
        // Traversal in URL
        serde_json::json!({
            "schema": 1,
            "version": "0.2.1",
            "notes_url": "https://github.com/Phloxin/client/releases/tag/v0.2.1",
            "files": {
                "windows": {
                    "url": "https://github.com/Phloxin/client/releases/download/v0.2.1/../../evil.exe",
                    "sha256": sha,
                    "size": 100
                }
            }
        }),
    ];

    for (idx, val) in cases.iter().enumerate() {
        let raw = val.to_string();
        let sig = signing.sign(raw.as_bytes());
        let err = verify_and_parse_manifest(raw.as_bytes(), &sig.to_bytes(), &cur, &cfg)
            .expect_err(&format!("case {idx} should fail"));
        assert!(
            matches!(err, UpdateError::InvalidUrl(_)),
            "case {idx} expected InvalidUrl, got {err:?}"
        );
    }

    // Invalid sha256 and zero size
    let bad_sha = serde_json::json!({
        "schema": 1,
        "version": "0.2.1",
        "notes_url": "https://github.com/Phloxin/client/releases/tag/v0.2.1",
        "files": {
            "deb": {
                "url": "https://github.com/Phloxin/client/releases/download/v0.2.1/pylon_0.2.1_amd64.deb",
                "sha256": "not-hex",
                "size": 100
            }
        }
    })
    .to_string();
    let sig = signing.sign(bad_sha.as_bytes());
    assert!(matches!(
        verify_and_parse_manifest(bad_sha.as_bytes(), &sig.to_bytes(), &cur, &cfg),
        Err(UpdateError::InvalidManifest(_))
    ));

    let zero_size = serde_json::json!({
        "schema": 1,
        "version": "0.2.1",
        "notes_url": "https://github.com/Phloxin/client/releases/tag/v0.2.1",
        "files": {
            "deb": {
                "url": "https://github.com/Phloxin/client/releases/download/v0.2.1/pylon_0.2.1_amd64.deb",
                "sha256": sha,
                "size": 0
            }
        }
    })
    .to_string();
    let sig = signing.sign(zero_size.as_bytes());
    assert!(matches!(
        verify_and_parse_manifest(zero_size.as_bytes(), &sig.to_bytes(), &cur, &cfg),
        Err(UpdateError::InvalidManifest(_))
    ));

    // Base URL with query string or fragment is rejected.
    let valid_raw = valid_manifest_json("0.2.1", &sha, 100);
    let valid_sig = signing.sign(valid_raw.as_bytes());
    for bad_base in [
        "https://github.com/Phloxin/client/releases/latest/download?foo=1",
        "https://github.com/Phloxin/client/releases/latest/download#frag",
    ] {
        let bad_cfg = UpdaterConfig {
            base_url: bad_base.to_owned(),
            ..cfg.clone()
        };
        assert!(
            matches!(
                verify_and_parse_manifest(
                    valid_raw.as_bytes(),
                    &valid_sig.to_bytes(),
                    &cur,
                    &bad_cfg
                ),
                Err(UpdateError::InvalidUrl(_))
            ),
            "expected InvalidUrl for base_url={bad_base}"
        );
    }
}

#[test]
fn streaming_download_verifies_hash_size_and_cleans_part_on_failures() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. Valid end-to-end check_for_update + download_release_file
    {
        let dir = TempDir::new("dl-ok");
        let (signing, verifying) = test_keypair(0x91);
        let payload = vec![0x5Au8; 128 * 1024 + 37];
        let payload_sha = sha256_hex(&payload);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}/releases/download/v0.2.1/");
        let file_url = format!("{base_url}pylon-0.2.1.AppImage");
        let manifest_raw = serde_json::json!({
            "schema": 1,
            "version": "0.2.1",
            "notes_url": format!("{base_url}notes"),
            "files": {
                "appimage": {
                    "url": file_url,
                    "sha256": payload_sha,
                    "size": payload.len() as u64
                }
            }
        })
        .to_string();
        let sig_bytes = signing.sign(manifest_raw.as_bytes()).to_bytes().to_vec();
        let routes = [
            (
                "/releases/download/v0.2.1/native.json".to_owned(),
                "200 OK".to_owned(),
                manifest_raw.into_bytes(),
            ),
            (
                "/releases/download/v0.2.1/native.json.sig".to_owned(),
                "200 OK".to_owned(),
                sig_bytes,
            ),
            (
                "/releases/download/v0.2.1/pylon-0.2.1.AppImage".to_owned(),
                "200 OK".to_owned(),
                payload.clone(),
            ),
        ];
        let captured_ua = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_ua_srv = Arc::clone(&captured_ua);
        let server = thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 4096];
                let n = stream.read(&mut req).unwrap_or(0);
                let line = String::from_utf8_lossy(&req[..n]);
                let path = line
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");
                if let Some(ua) = line.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("user-agent")
                        .then(|| v.trim().to_owned())
                }) {
                    captured_ua_srv.lock().unwrap().push(ua);
                }
                let (_, status, body) = routes.iter().find(|(p, _, _)| p == path).unwrap();
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        });

        let cfg = UpdaterConfig {
            base_url,
            verifying_key: verifying,
            allow_insecure_test_feed: true,
            request_timeout: Duration::from_secs(5),
        };
        let checked = rt
            .block_on(check_for_update(&cfg, &Version::new(0, 2, 0)))
            .unwrap();
        let UpdateCheckResult::Available(manifest) = checked else {
            panic!("expected Available");
        };
        let file = manifest.files.appimage.as_ref().unwrap();
        let mut progress_points = Vec::new();
        let dest = rt
            .block_on(download_release_file(
                &cfg,
                dir.path(),
                &manifest.version,
                file,
                None,
                |p| progress_points.push(p),
            ))
            .unwrap();
        server.join().unwrap();

        let uas = captured_ua.lock().unwrap();
        assert_eq!(uas.first().map(String::as_str), Some("Pylon/0.2.0"));
        assert_eq!(uas.get(1).map(String::as_str), Some("Pylon/0.2.0"));

        assert!(dest.is_file());
        assert_eq!(fs::read(&dest).unwrap(), payload);
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage.part")
                .exists()
        );
        assert_eq!(
            progress_points.last().map(|p| (p.downloaded, p.total)),
            Some((payload.len() as u64, payload.len() as u64))
        );
    }

    // 2. Wrong SHA-256 deletes `.part`
    {
        let dir = TempDir::new("dl-bad-sha");
        let payload = b"corrupted installer bytes".to_vec();
        let (base, server) = spawn_http_server(
            vec![(
                "/v0.2.1/pylon-0.2.1.AppImage".to_owned(),
                "200 OK".to_owned(),
                payload.clone(),
            )],
            None,
            None,
        );
        let cfg = UpdaterConfig {
            base_url: base.clone(),
            verifying_key: [1u8; 32],
            allow_insecure_test_feed: true,
            request_timeout: Duration::from_secs(5),
        };
        let file = ReleaseFile {
            url: format!("{base}v0.2.1/pylon-0.2.1.AppImage"),
            sha256: "0".repeat(64),
            size: payload.len() as u64,
        };
        let err = rt
            .block_on(download_release_file(
                &cfg,
                dir.path(),
                &Version::new(0, 2, 1),
                &file,
                None,
                |_| {},
            ))
            .unwrap_err();
        server.join().unwrap();
        assert!(
            matches!(err, UpdateError::HashMismatch { .. }),
            "got {err:?}"
        );
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage.part")
                .exists()
        );
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage")
                .exists()
        );
    }

    // 3. Truncated/interrupted download deletes `.part`
    {
        let dir = TempDir::new("dl-truncated");
        let payload = vec![0xABu8; 4096];
        let (base, server) = spawn_http_server(
            vec![(
                "/v0.2.1/pylon-0.2.1.AppImage".to_owned(),
                "200 OK".to_owned(),
                payload.clone(),
            )],
            Some(512),
            Some(payload.len()),
        );
        let cfg = UpdaterConfig {
            base_url: base.clone(),
            verifying_key: [1u8; 32],
            allow_insecure_test_feed: true,
            request_timeout: Duration::from_secs(5),
        };
        let file = ReleaseFile {
            url: format!("{base}v0.2.1/pylon-0.2.1.AppImage"),
            sha256: sha256_hex(&payload),
            size: payload.len() as u64,
        };
        let err = rt
            .block_on(download_release_file(
                &cfg,
                dir.path(),
                &Version::new(0, 2, 1),
                &file,
                None,
                |_| {},
            ))
            .unwrap_err();
        server.join().unwrap();
        assert!(
            matches!(err, UpdateError::SizeMismatch { .. } | UpdateError::Http(_)),
            "got {err:?}"
        );
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage.part")
                .exists()
        );
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage")
                .exists()
        );
    }

    // 4. Oversized body aborts and deletes `.part`
    {
        let dir = TempDir::new("dl-oversized");
        let payload = vec![0xCCu8; 4096];
        let (base, server) = spawn_http_server(
            vec![(
                "/v0.2.1/pylon-0.2.1.AppImage".to_owned(),
                "200 OK".to_owned(),
                payload.clone(),
            )],
            None,
            None,
        );
        let cfg = UpdaterConfig {
            base_url: base.clone(),
            verifying_key: [1u8; 32],
            allow_insecure_test_feed: true,
            request_timeout: Duration::from_secs(5),
        };
        let file = ReleaseFile {
            url: format!("{base}v0.2.1/pylon-0.2.1.AppImage"),
            sha256: sha256_hex(&payload),
            size: 1024, // Smaller than actual body
        };
        let err = rt
            .block_on(download_release_file(
                &cfg,
                dir.path(),
                &Version::new(0, 2, 1),
                &file,
                None,
                |_| {},
            ))
            .unwrap_err();
        server.join().unwrap();
        assert!(
            matches!(err, UpdateError::SizeMismatch { .. }),
            "got {err:?}"
        );
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage.part")
                .exists()
        );
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage")
                .exists()
        );
    }

    // 5. Cancelled download aborts and deletes `.part`
    {
        let dir = TempDir::new("dl-cancel");
        let payload = vec![0xDDu8; 4096];
        let (base, server) = spawn_http_server(
            vec![(
                "/v0.2.1/pylon-0.2.1.AppImage".to_owned(),
                "200 OK".to_owned(),
                payload.clone(),
            )],
            None,
            None,
        );
        let cfg = UpdaterConfig {
            base_url: base.clone(),
            verifying_key: [1u8; 32],
            allow_insecure_test_feed: true,
            request_timeout: Duration::from_secs(5),
        };
        let file = ReleaseFile {
            url: format!("{base}v0.2.1/pylon-0.2.1.AppImage"),
            sha256: sha256_hex(&payload),
            size: payload.len() as u64,
        };
        let cancel = Arc::new(AtomicBool::new(true));
        let err = rt
            .block_on(download_release_file(
                &cfg,
                dir.path(),
                &Version::new(0, 2, 1),
                &file,
                Some(&cancel),
                |_| {},
            ))
            .unwrap_err();
        server.join().unwrap();
        assert!(matches!(err, UpdateError::Cancelled), "got {err:?}");
        assert!(
            !updates_dir(dir.path())
                .join("pylon-0.2.1.AppImage.part")
                .exists()
        );
    }
}

#[test]
fn prune_updates_dir_removes_parts_and_old_installers_while_keeping_newer() {
    let dir = TempDir::new("prune");
    let up = updates_dir(dir.path());
    fs::create_dir_all(&up).unwrap();

    fs::write(up.join("pylon-0.2.1.AppImage.part"), b"partial").unwrap();
    fs::write(up.join("stale.tmp"), b"tmp").unwrap();
    fs::write(up.join("pylon-0.1.9.AppImage"), b"old").unwrap();
    fs::write(up.join("pylon-0.2.0-setup.exe"), b"old-setup").unwrap();
    fs::write(up.join("pylon-0.2.1-setup.exe"), b"newer-setup").unwrap();
    fs::write(up.join("pylon_0.2.0_amd64.deb"), b"current").unwrap();
    fs::write(
        up.join("pylon_0.2.0_amd64.deb.meta.json"),
        r#"{"version":"0.2.0","sha256":"aaaa","size":7}"#,
    )
    .unwrap();
    fs::write(up.join("pylon-0.2.1.AppImage"), b"newer").unwrap();
    fs::write(
        up.join("pylon-0.2.1.AppImage.meta.json"),
        r#"{"version":"0.2.1","sha256":"bbbb","size":5}"#,
    )
    .unwrap();
    fs::write(
        up.join("orphan.deb.meta.json"),
        r#"{"version":"0.2.9","sha256":"cccc","size":5}"#,
    )
    .unwrap();

    prune_updates_dir(dir.path(), &Version::new(0, 2, 0)).unwrap();

    assert!(!up.join("pylon-0.2.1.AppImage.part").exists());
    assert!(!up.join("stale.tmp").exists());
    assert!(!up.join("pylon-0.1.9.AppImage").exists());
    assert!(!up.join("pylon-0.2.0-setup.exe").exists());
    assert!(up.join("pylon-0.2.1-setup.exe").exists());
    assert!(!up.join("pylon_0.2.0_amd64.deb").exists());
    assert!(!up.join("pylon_0.2.0_amd64.deb.meta.json").exists());
    assert!(!up.join("orphan.deb.meta.json").exists());
    assert!(up.join("pylon-0.2.1.AppImage").exists());
    assert!(up.join("pylon-0.2.1.AppImage.meta.json").exists());
}

#[test]
fn install_kind_detection_covers_priority_order_and_edge_cases() {
    let identity = |p: &Path| Some(p.to_path_buf());

    // 1. Nix wins even if APPIMAGE/APPDIR are inherited.
    let nix = detect_install_kind_with(
        Path::new("/nix/store/abc123-pylon/bin/pylon"),
        Some("/home/user/other.AppImage"),
        Some("/nix/store/abc123-pylon"),
        identity,
        |_| true,
        || true,
        Some(WindowsInstallScope::PerUser),
    );
    assert_eq!(nix, InstallKind::Nix);
    assert!(!nix.can_auto_install());

    // 2. AppImage writable
    let appimage_ok = detect_install_kind_with(
        Path::new("/tmp/.mount_Pylon123/pylon"),
        Some("/home/chris/Apps/Pylon.AppImage"),
        Some("/tmp/.mount_Pylon123"),
        identity,
        |_| true,
        || false,
        None,
    );
    assert_eq!(
        appimage_ok,
        InstallKind::AppImage {
            appimage_path: PathBuf::from("/home/chris/Apps/Pylon.AppImage"),
            writable: true,
        }
    );
    assert!(appimage_ok.can_auto_install());
    assert!(appimage_ok.read_only_reason().is_none());

    // 2b. AppImage in read-only directory reports writable: false and reason
    let appimage_ro = detect_install_kind_with(
        Path::new("/tmp/.mount_Pylon123/pylon"),
        Some("/opt/readonly/Pylon.AppImage"),
        Some("/tmp/.mount_Pylon123"),
        identity,
        |_| false,
        || false,
        None,
    );
    assert_eq!(
        appimage_ro,
        InstallKind::AppImage {
            appimage_path: PathBuf::from("/opt/readonly/Pylon.AppImage"),
            writable: false,
        }
    );
    assert!(!appimage_ro.can_auto_install());
    assert!(appimage_ro.read_only_reason().is_some());

    // 2c. Inherited $APPIMAGE when exe is NOT inside $APPDIR is ignored
    let inherited = detect_install_kind_with(
        Path::new("/home/chris/dev/pylon/target/debug/pylon-client"),
        Some("/home/chris/Apps/OtherApp.AppImage"),
        Some("/tmp/.mount_OtherApp"),
        identity,
        |_| true,
        || false,
        None,
    );
    assert_eq!(inherited, InstallKind::Unsupported);

    // 2d. Relative $APPIMAGE or NUL byte is ignored
    let relative = detect_install_kind_with(
        Path::new("/tmp/.mount_Pylon123/pylon"),
        Some("relative/Pylon.AppImage"),
        Some("/tmp/.mount_Pylon123"),
        identity,
        |_| true,
        || false,
        None,
    );
    assert_eq!(relative, InstallKind::Unsupported);

    let with_nul = detect_install_kind_with(
        Path::new("/tmp/.mount_Pylon123/pylon"),
        Some("/home/chris/Pylon\0.AppImage"),
        Some("/tmp/.mount_Pylon123"),
        identity,
        |_| true,
        || false,
        None,
    );
    assert_eq!(with_nul, InstallKind::Unsupported);

    // 2e. Root $APPDIR, $APPDIR canonicalizing to root, relative $APPDIR, and root/parentless
    // $APPIMAGE must never classify as AppImage.
    let root_appdir = detect_install_kind_with(
        Path::new("/opt/Pylon/pylon"),
        Some("/home/chris/Apps/Pylon.AppImage"),
        Some("/"),
        identity,
        |_| true,
        || true,
        None,
    );
    assert_eq!(root_appdir, InstallKind::Deb);

    let canon_root_appdir = detect_install_kind_with(
        Path::new("/usr/bin/pylon"),
        Some("/home/chris/Apps/Pylon.AppImage"),
        Some("/tmp/.."),
        |p| {
            if p == Path::new("/tmp/..") {
                Some(PathBuf::from("/"))
            } else {
                Some(p.to_path_buf())
            }
        },
        |_| true,
        || false,
        None,
    );
    assert_eq!(canon_root_appdir, InstallKind::Unsupported);

    let relative_appdir = detect_install_kind_with(
        Path::new("/tmp/.mount_Pylon123/pylon"),
        Some("/home/chris/Apps/Pylon.AppImage"),
        Some("relative/appdir"),
        |_| Some(PathBuf::from("/tmp/.mount_Pylon123")),
        |_| true,
        || false,
        None,
    );
    assert_eq!(relative_appdir, InstallKind::Unsupported);

    let root_appimage = detect_install_kind_with(
        Path::new("/tmp/.mount_Pylon123/pylon"),
        Some("/"),
        Some("/tmp/.mount_Pylon123"),
        identity,
        |_| true,
        || false,
        None,
    );
    assert_eq!(root_appimage, InstallKind::Unsupported);

    let dotdot_appimage = detect_install_kind_with(
        Path::new("/tmp/.mount_Pylon123/pylon"),
        Some("/home/chris/.."),
        Some("/tmp/.mount_Pylon123"),
        identity,
        |_| true,
        || false,
        None,
    );
    assert_eq!(dotdot_appimage, InstallKind::Unsupported);

    // 3. `.deb` when exe is /opt/Pylon/pylon and dpkg reports installed
    let deb = detect_install_kind_with(
        Path::new("/opt/Pylon/pylon"),
        None,
        None,
        identity,
        |_| true,
        || true,
        None,
    );
    assert_eq!(deb, InstallKind::Deb);
    assert!(deb.can_auto_install());

    let deb_not_installed = detect_install_kind_with(
        Path::new("/opt/Pylon/pylon"),
        None,
        None,
        identity,
        |_| true,
        || false,
        None,
    );
    assert_eq!(deb_not_installed, InstallKind::Unsupported);

    // 4. Windows PerUser and PerMachine (plus casing & `\\?\` prefix via match_install_location)
    let per_user_scope = match_install_location(
        r"\\?\C:\Users\Chris\AppData\Local\Programs\Pylon\",
        Some(r"C:\Users\chris\AppData\Local\Programs\pylon"),
        Some(r"C:\Program Files\Pylon"),
    );
    let win_user = detect_install_kind_with(
        Path::new(r"C:\Users\Chris\AppData\Local\Programs\Pylon\pylon.exe"),
        None,
        None,
        identity,
        |_| true,
        || false,
        per_user_scope,
    );
    assert_eq!(win_user, InstallKind::WindowsPerUser);
    assert!(win_user.can_auto_install());

    let per_machine_scope = match_install_location(
        r"\\?\C:\Program Files\PYLON",
        Some(r"C:\Users\chris\AppData\Local\Programs\pylon"),
        Some(r"C:\Program Files\Pylon\"),
    );
    let win_machine = detect_install_kind_with(
        Path::new(r"C:\Program Files\Pylon\pylon.exe"),
        None,
        None,
        identity,
        |_| true,
        || false,
        per_machine_scope,
    );
    assert_eq!(win_machine, InstallKind::WindowsPerMachine);
    assert!(win_machine.can_auto_install());
}

#[test]
fn pending_update_is_consumed_immediately_and_installer_path_and_hash_are_reverified() {
    let dir = TempDir::new("pending");
    let up = updates_dir(dir.path());
    fs::create_dir_all(&up).unwrap();

    // Corrupt pending-update.json is still deleted on consume.
    fs::write(dir.path().join(PENDING_UPDATE_FILE), b"{broken").unwrap();
    assert!(consume_pending_update(dir.path()).is_err());
    assert!(!dir.path().join(PENDING_UPDATE_FILE).exists());
    assert_eq!(consume_pending_update(dir.path()).unwrap(), None);

    // Valid installer inside updates/ passes verification.
    let payload = b"new-appimage-binary-contents";
    let sha = sha256_hex(payload);
    let installer = up.join("pylon-0.2.1.AppImage");
    fs::write(&installer, payload).unwrap();
    let target = dir.path().join("Pylon.AppImage");
    fs::write(&target, b"old-appimage").unwrap();

    let pending = PendingUpdate {
        version: "0.2.1".into(),
        installer_path: installer.clone(),
        expected_sha256: sha.clone(),
        expected_size: payload.len() as u64,
        install_kind: PendingInstallKind::AppImage {
            target_path: target.clone(),
        },
        restart: true,
    };
    write_pending_update(dir.path(), &pending).unwrap();
    let consumed = consume_pending_update(dir.path()).unwrap().unwrap();
    assert_eq!(consumed, pending);
    assert!(!dir.path().join(PENDING_UPDATE_FILE).exists());

    let verified = verify_pending_installer(dir.path(), &consumed).unwrap();
    assert_eq!(verified, fs::canonicalize(&installer).unwrap());

    // Installer outside updates/ is rejected.
    let outside = dir.path().join("outside.AppImage");
    fs::write(&outside, payload).unwrap();
    let bad_path = PendingUpdate {
        installer_path: outside,
        ..pending.clone()
    };
    assert!(matches!(
        verify_pending_installer(dir.path(), &bad_path),
        Err(UpdateError::UnsafePath(_))
    ));

    // Tampered file inside updates/ fails SHA-256 re-verification.
    fs::write(&installer, b"tampered-appimage-binary-xyz").unwrap();
    assert!(matches!(
        verify_pending_installer(dir.path(), &pending),
        Err(UpdateError::HashMismatch { .. })
    ));

    // Symlink inside updates/ pointing outside updates/ is rejected, and a symlink inside
    // updates/ pointing to another regular file inside updates/ is also rejected.
    #[cfg(unix)]
    {
        let link = up.join("escape.AppImage");
        let outside_file = dir.path().join("outside-target.AppImage");
        fs::write(&outside_file, payload).unwrap();
        std::os::unix::fs::symlink(&outside_file, &link).unwrap();
        let sym_pending = PendingUpdate {
            installer_path: link,
            ..pending.clone()
        };
        assert!(matches!(
            verify_pending_installer(dir.path(), &sym_pending),
            Err(UpdateError::UnsafePath(_))
        ));

        let real_inside = up.join("real-inside.AppImage");
        fs::write(&real_inside, payload).unwrap();
        let internal_link = up.join("internal-link.AppImage");
        std::os::unix::fs::symlink(&real_inside, &internal_link).unwrap();
        let internal_sym_pending = PendingUpdate {
            installer_path: internal_link.clone(),
            ..pending
        };
        assert!(matches!(
            verify_pending_installer(dir.path(), &internal_sym_pending),
            Err(UpdateError::UnsafePath(_))
        ));
        assert!(matches!(
            verify_file_sha256_and_size(&internal_link, &sha, payload.len() as u64),
            Err(UpdateError::UnsafePath(_))
        ));
    }
}

#[cfg(unix)]
#[test]
fn download_rejects_symlinks_at_destination_and_part_path() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let dir = TempDir::new("dl-symlink");
    let up = updates_dir(dir.path());
    fs::create_dir_all(&up).unwrap();

    let payload = b"legit-installer-bytes";
    let sha = sha256_hex(payload);
    let target_file = up.join("target-regular.AppImage");
    fs::write(&target_file, payload).unwrap();

    let cfg = UpdaterConfig {
        base_url: "http://127.0.0.1:1/".to_owned(),
        verifying_key: [1u8; 32],
        allow_insecure_test_feed: true,
        request_timeout: Duration::from_secs(5),
    };
    let file = ReleaseFile {
        url: "http://127.0.0.1:1/v0.2.1/pylon-0.2.1.AppImage".to_owned(),
        sha256: sha,
        size: payload.len() as u64,
    };

    // 1. Symlink at final destination path is rejected without reusing or following it.
    let final_link = up.join("pylon-0.2.1.AppImage");
    std::os::unix::fs::symlink(&target_file, &final_link).unwrap();
    let err = rt
        .block_on(download_release_file(
            &cfg,
            dir.path(),
            &Version::new(0, 2, 1),
            &file,
            None,
            |_| {},
        ))
        .unwrap_err();
    assert!(matches!(err, UpdateError::UnsafePath(_)), "got {err:?}");
    fs::remove_file(&final_link).unwrap();

    // 2. Symlink at `.part` path is rejected without following or overwriting its target.
    let sentinel = dir.path().join("outside-sentinel");
    fs::write(&sentinel, b"do-not-overwrite").unwrap();
    let part_link = up.join("pylon-0.2.1.AppImage.part");
    std::os::unix::fs::symlink(&sentinel, &part_link).unwrap();
    let err = rt
        .block_on(download_release_file(
            &cfg,
            dir.path(),
            &Version::new(0, 2, 1),
            &file,
            None,
            |_| {},
        ))
        .unwrap_err();
    assert!(matches!(err, UpdateError::UnsafePath(_)), "got {err:?}");
    assert_eq!(fs::read(&sentinel).unwrap(), b"do-not-overwrite");
}

#[test]
fn appimage_in_place_apply_replaces_atomically_sets_mode_and_cleans_temp() {
    let dir = TempDir::new("appimage-apply");
    let up = updates_dir(dir.path());
    fs::create_dir_all(&up).unwrap();
    let payload = b"#!/bin/sh\necho updated\n";
    let installer = up.join("pylon-0.2.1.AppImage");
    fs::write(&installer, payload).unwrap();

    let target_dir = dir.path().join("apps");
    fs::create_dir_all(&target_dir).unwrap();
    let target = target_dir.join("Pylon.AppImage");
    fs::write(&target, b"old-content").unwrap();

    apply_appimage_in_place(&installer, &target).unwrap();
    assert_eq!(fs::read(&target).unwrap(), payload);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    // No `.tmp` sibling left behind.
    let entries: Vec<String> = fs::read_dir(&target_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["Pylon.AppImage"]);

    // Full apply_pending_update with restart: true returns ExecRestart; restart: false drops lock.
    let pending = PendingUpdate {
        version: "0.2.1".into(),
        installer_path: installer,
        expected_sha256: sha256_hex(payload),
        expected_size: payload.len() as u64,
        install_kind: PendingInstallKind::AppImage {
            target_path: target.clone(),
        },
        restart: true,
    };
    write_pending_update(dir.path(), &pending).unwrap();
    let mut lock = Some(InstanceLock::try_acquire(dir.path()).unwrap());
    let outcome = apply_pending_update(dir.path(), &mut lock);
    assert_eq!(outcome, ApplyOutcome::ExecRestart { program: target });
    assert!(!dir.path().join(PENDING_UPDATE_FILE).exists());
}

#[test]
fn windows_installer_args_and_uac_cancel_exit_zero_behavior() {
    assert_eq!(
        windows_installer_args(false, true),
        vec!["--updated", "/S", "/currentuser", "--force-run"]
    );
    assert_eq!(
        windows_installer_args(true, true),
        vec!["--updated", "/S", "/allusers", "--force-run"]
    );
    assert_eq!(
        windows_installer_args(false, false),
        vec!["--updated", "/S", "/currentuser"]
    );
    assert_eq!(
        windows_installer_args(true, false),
        vec!["--updated", "/S", "/allusers"]
    );

    let fake_setup = Path::new("/tmp/updates/Pylon-Setup-0.2.1.exe");

    // Install on quit: does not wait and returns LaunchedNoRestart.
    let quit_outcome =
        run_windows_install_with(fake_setup, false, false, |_, args, should_wait| {
            assert!(!should_wait);
            assert!(!args.contains(&"--force-run"));
            Ok(None)
        });
    assert_eq!(quit_outcome, WindowsApplyOutcome::LaunchedNoRestart);

    // Restart & Install: even exit code 0 (UAC cancel on silent all-users install) means Pylon
    // was NOT replaced, so old worker must be relaunched with a banner.
    let zero_status = exit_status_from_code(0);
    let verbatim_setup =
        Path::new(r"\\?\C:\Users\Chris\AppData\Local\Pylon\updates\pylon-0.2.1-setup.exe");
    let uac_cancel =
        run_windows_install_with(verbatim_setup, true, true, |path, args, should_wait| {
            assert_eq!(
                path,
                Path::new(r"C:\Users\Chris\AppData\Local\Pylon\updates\pylon-0.2.1-setup.exe")
            );
            assert!(should_wait);
            assert!(args.contains(&"/allusers"));
            assert!(args.contains(&"--force-run"));
            Ok(Some(zero_status))
        });
    assert!(matches!(uac_cancel, WindowsApplyOutcome::DidNotReplace(_)));
}

#[test]
fn strip_windows_verbatim_prefix_normalizes_drive_and_unc_paths() {
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(
            r"\\?\C:\Users\Chris\AppData\Local\Pylon\updates\pylon-0.2.1-setup.exe"
        )),
        PathBuf::from(r"C:\Users\Chris\AppData\Local\Pylon\updates\pylon-0.2.1-setup.exe")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(
            r"\\?\UNC\FileServer\Share\updates\pylon-0.2.1-setup.exe"
        )),
        PathBuf::from(r"\\FileServer\Share\updates\pylon-0.2.1-setup.exe")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(
            r"\\?\unc\FileServer\Share\updates\pylon-0.2.1-setup.exe"
        )),
        PathBuf::from(r"\\FileServer\Share\updates\pylon-0.2.1-setup.exe")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"C:\Normal\Path\pylon-0.2.1-setup.exe")),
        PathBuf::from(r"C:\Normal\Path\pylon-0.2.1-setup.exe")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new("/home/chris/updates/pylon-0.2.1.AppImage")),
        PathBuf::from("/home/chris/updates/pylon-0.2.1.AppImage")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\")),
        PathBuf::from(r"\\?\")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\")),
        PathBuf::from(r"\\?\UNC\")
    );
}

#[test]
fn deb_pkexec_args_and_fallback_manual_command_banner() {
    let abs_deb = Path::new("/home/user/.local/share/pylon-client/updates/pylon_0.2.1_amd64.deb");
    let args = deb_pkexec_args(abs_deb).unwrap();
    assert_eq!(
        args,
        vec![
            "--disable-internal-agent",
            "apt-get",
            "install",
            "-y",
            "/home/user/.local/share/pylon-client/updates/pylon_0.2.1_amd64.deb"
        ]
    );

    assert!(deb_pkexec_args(Path::new("relative.deb")).is_err());
    assert!(deb_pkexec_args(Path::new("/tmp/-leading-dash.deb")).is_err());
    assert!(deb_pkexec_args(Path::new("/tmp/not-a-deb.AppImage")).is_err());

    // Missing pkexec binary produces a clear manual `sudo apt-get install -y` command.
    let missing_err = run_deb_install_with(abs_deb, |_| {
        Err(io::Error::new(io::ErrorKind::NotFound, "pkexec not found"))
    })
    .unwrap_err();
    assert!(
        missing_err.contains("sudo apt-get install -y '/home/user/.local/share/pylon-client/updates/pylon_0.2.1_amd64.deb'"),
        "unexpected banner: {missing_err}"
    );

    // Paths containing spaces and single quotes are safely POSIX single-quoted.
    let quoted_banner = deb_manual_install_banner(
        Path::new("/home/chris's home/my updates/pylon_0.2.1_amd64.deb"),
        "Administrator authentication was cancelled",
    );
    assert!(
        quoted_banner.contains(
            "sudo apt-get install -y '/home/chris'\\''s home/my updates/pylon_0.2.1_amd64.deb'"
        ),
        "unexpected quoted banner: {quoted_banner}"
    );

    // Polkit cancelled (126) also includes manual command.
    let cancelled_err =
        run_deb_install_with(abs_deb, |_| Ok(exit_status_from_code(126))).unwrap_err();
    assert!(
        cancelled_err.contains("sudo apt-get install -y"),
        "{cancelled_err}"
    );
    assert!(cancelled_err.contains("cancelled"), "{cancelled_err}");

    // Success returns Ok(()).
    run_deb_install_with(abs_deb, |_| Ok(exit_status_from_code(0))).unwrap();
}

#[test]
fn exit_code_76_classifies_as_apply_update_and_banner_helpers_round_trip() {
    assert_eq!(APPLY_UPDATE_EXIT_CODE, 76);
    assert_eq!(classify_exit_code(Some(0)), ExitKind::Clean);
    assert_eq!(classify_exit_code(Some(2)), ExitKind::Usage);
    assert_eq!(classify_exit_code(Some(75)), ExitKind::RestartNormal);
    assert_eq!(classify_exit_code(Some(76)), ExitKind::ApplyUpdate);
    assert_eq!(classify_exit_code(Some(1)), ExitKind::Crash);
    assert_eq!(classify_exit_code(None), ExitKind::Crash);

    let formatted = format_update_failed_banner("The update was cancelled.");
    assert_eq!(
        parse_update_failed_banner(&formatted),
        Some("The update was cancelled.")
    );
    assert_eq!(
        parse_update_failed_banner("Rejoined call after crash (exit 1)"),
        None
    );

    // Safe filename validation rejects traversal and leading dash.
    assert_eq!(
        safe_filename_from_url(
            "https://github.com/Phloxin/client/releases/download/v0.2.1/pylon-0.2.1.AppImage"
        )
        .unwrap(),
        "pylon-0.2.1.AppImage"
    );
    assert!(safe_filename_from_url("https://example.com/-bad.deb").is_err());
    assert!(safe_filename_from_url("https://example.com/..").is_err());

    // Direct verify_file_sha256_and_size check
    let dir = TempDir::new("sha-check");
    let f = dir.path().join("bin");
    fs::write(&f, b"hello").unwrap();
    verify_file_sha256_and_size(&f, &sha256_hex(b"hello"), 5).unwrap();
    assert!(matches!(
        verify_file_sha256_and_size(&f, &sha256_hex(b"hello"), 6),
        Err(UpdateError::SizeMismatch { .. })
    ));
}

#[cfg(unix)]
fn exit_status_from_code(code: i32) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    ExitStatus::from_raw(code << 8)
}

#[cfg(windows)]
fn exit_status_from_code(code: i32) -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(code as u32)
}
