#!/usr/bin/env python3
"""Generate, sign, and verify signed native update manifests (`native.json` + `native.json.sig`).

Matches the manifest schema, URL policy, signature decoding, and verifying key
embedding implemented in `native/client/pylon-client-host/src/updater/manifest.rs`.

Uses only the Python 3 standard library. Uses OpenSSL (`openssl pkeyutl`) with
PKCS#8/SPKI DER keys whenever `openssl` is available on PATH, with a built-in
RFC 8032 Ed25519 fallback for environments without `openssl`.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

SUPPORTED_SCHEMA = 1
DEFAULT_REPO = "Phloxin/client"
SIGNING_KEY_ENV_VAR = "PYLON_UPDATE_SIGNING_KEY"
MAX_MANIFEST_BYTES = 256 * 1024
MAX_SIGNATURE_BYTES = 1024
MAX_INSTALLER_BYTES = 1024 * 1024 * 1024
CHUNK_SIZE = 1024 * 1024
OPENSSL_TIMEOUT_SECS = 30

# RFC 8410 DER prefixes for Ed25519 (OID 1.3.101.112).
ED25519_PKCS8_PREFIX = bytes.fromhex("302e020100300506032b657004220420")
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")

_PRERELEASE_ID = (
    r"(?:0|[1-9][0-9]*|[0-9]*[A-Za-z](?:[0-9A-Za-z-]*[0-9A-Za-z])?"
    r"|[0-9]+-[0-9A-Za-z-]*[0-9A-Za-z])"
)
SEMVER_RE = re.compile(
    rf"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    rf"(?:-({_PRERELEASE_ID}(?:\.{_PRERELEASE_ID})*))?$"
)
REPO_RE = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$")
SHA256_RE = re.compile(r"^[0-9a-fA-F]{64}$")
REQUIRED_PLATFORMS = ("windows", "appimage", "deb")

# Edwards25519 curve constants (RFC 8032 section 5.1).
_P = (1 << 255) - 19
_L = (1 << 252) + 27742317777372353535851937790883648493
_D = (-121665 * pow(121666, -1, _P)) % _P
_I = pow(2, (_P - 1) // 4, _P)
_BY = (4 * pow(5, -1, _P)) % _P


def _recover_x(y: int, sign: int) -> int | None:
    if y >= _P:
        return None
    x2 = ((y * y - 1) * pow(_D * y * y + 1, -1, _P)) % _P
    if x2 == 0:
        return None if sign else 0
    x = pow(x2, (_P + 3) // 8, _P)
    if (x * x - x2) % _P != 0:
        x = (x * _I) % _P
    if (x * x - x2) % _P != 0:
        return None
    if (x & 1) != sign:
        x = _P - x
    return x


_BX = _recover_x(_BY, 0)
assert _BX is not None
_BASE = (_BX, _BY, 1, (_BX * _BY) % _P)
_IDENTITY = (0, 1, 1, 0)


class ManifestError(RuntimeError):
    """Raised when manifest validation, key parsing, or Ed25519 operations fail."""


def _point_add(
    p: tuple[int, int, int, int], q: tuple[int, int, int, int]
) -> tuple[int, int, int, int]:
    x1, y1, z1, t1 = p
    x2, y2, z2, t2 = q
    a = ((y1 - x1) * (y2 - x2)) % _P
    b = ((y1 + x1) * (y2 + x2)) % _P
    c = (2 * _D * t1 * t2) % _P
    d = (2 * z1 * z2) % _P
    e = (b - a) % _P
    f = (d - c) % _P
    g = (d + c) % _P
    h = (b + a) % _P
    return ((e * f) % _P, (g * h) % _P, (f * g) % _P, (e * h) % _P)


def _point_mul(point: tuple[int, int, int, int], scalar: int) -> tuple[int, int, int, int]:
    acc = _IDENTITY
    addend = point
    k = scalar
    while k > 0:
        if k & 1:
            acc = _point_add(acc, addend)
        addend = _point_add(addend, addend)
        k >>= 1
    return acc


def _point_equal(p: tuple[int, int, int, int], q: tuple[int, int, int, int]) -> bool:
    x1, y1, z1, _ = p
    x2, y2, z2, _ = q
    return ((x1 * z2 - x2 * z1) % _P == 0) and ((y1 * z2 - y2 * z1) % _P == 0)


def _point_encode(point: tuple[int, int, int, int]) -> bytes:
    x, y, z, _ = point
    zi = pow(z, -1, _P)
    x_aff = (x * zi) % _P
    y_aff = (y * zi) % _P
    encoded = y_aff | ((x_aff & 1) << 255)
    return encoded.to_bytes(32, "little")


def _point_decode(raw: bytes) -> tuple[int, int, int, int] | None:
    if len(raw) != 32:
        return None
    val = int.from_bytes(raw, "little")
    sign = val >> 255
    y = val & ((1 << 255) - 1)
    x = _recover_x(y, sign)
    if x is None:
        return None
    return (x, y, 1, (x * y) % _P)


def _is_small_order(point: tuple[int, int, int, int]) -> bool:
    return _point_equal(_point_mul(point, 8), _IDENTITY)


def _python_public_from_seed(seed: bytes) -> bytes:
    if len(seed) != 32:
        raise ManifestError(f"Ed25519 private seed must be 32 bytes, got {len(seed)}")
    h = hashlib.sha512(seed).digest()
    s_bytes = bytearray(h[:32])
    s_bytes[0] &= 248
    s_bytes[31] &= 127
    s_bytes[31] |= 64
    s = int.from_bytes(s_bytes, "little")
    return _point_encode(_point_mul(_BASE, s))


def _python_sign(seed: bytes, message: bytes) -> bytes:
    if len(seed) != 32:
        raise ManifestError(f"Ed25519 private seed must be 32 bytes, got {len(seed)}")
    h = hashlib.sha512(seed).digest()
    s_bytes = bytearray(h[:32])
    s_bytes[0] &= 248
    s_bytes[31] &= 127
    s_bytes[31] |= 64
    s = int.from_bytes(s_bytes, "little")
    prefix = h[32:]
    pub = _point_encode(_point_mul(_BASE, s))

    r = int.from_bytes(hashlib.sha512(prefix + message).digest(), "little") % _L
    r_bytes = _point_encode(_point_mul(_BASE, r))
    k = int.from_bytes(hashlib.sha512(r_bytes + pub + message).digest(), "little") % _L
    sig_s = (r + k * s) % _L
    return r_bytes + sig_s.to_bytes(32, "little")


def _python_verify(pubkey: bytes, message: bytes, sig: bytes) -> bool:
    if len(pubkey) != 32 or len(sig) != 64:
        return False
    if all(b == 0 for b in pubkey):
        return False
    s_int = int.from_bytes(sig[32:], "little")
    if s_int >= _L:
        return False
    a_point = _point_decode(pubkey)
    r_point = _point_decode(sig[:32])
    if a_point is None or r_point is None:
        return False
    # Reject small-order public keys and R points to match ed25519-dalek verify_strict.
    if _is_small_order(a_point) or _is_small_order(r_point):
        return False
    k = int.from_bytes(hashlib.sha512(sig[:32] + pubkey + message).digest(), "little") % _L
    lhs = _point_mul(_BASE, s_int)
    rhs = _point_add(r_point, _point_mul(a_point, k))
    return _point_equal(lhs, rhs)


def _write_mode_0600(path: Path, data: bytes) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        fp = os.fdopen(fd, "wb")
    except Exception:
        try:
            os.close(fd)
        except OSError:
            pass
        _wipe_and_unlink(path)
        raise
    try:
        with fp:
            fp.write(data)
            fp.flush()
    except Exception:
        _wipe_and_unlink(path)
        raise


def _wipe_and_unlink(path: Path) -> None:
    try:
        if path.exists():
            size = path.stat().st_size
            if size > 0:
                with open(path, "r+b") as fp:
                    fp.write(b"\x00" * size)
                    fp.flush()
            path.unlink()
    except OSError:
        try:
            path.unlink()
        except OSError:
            pass


def _find_openssl() -> str | None:
    return shutil.which("openssl")


def _resolve_backend(backend: str) -> str:
    if backend == "auto":
        return "openssl" if _find_openssl() is not None else "python"
    if backend == "openssl":
        if _find_openssl() is None:
            raise ManifestError("openssl backend requested, but 'openssl' was not found on PATH")
        return "openssl"
    if backend == "python":
        return "python"
    raise ManifestError(f"unsupported backend: {backend!r}")


def _openssl_public_from_seed(seed: bytes, openssl_bin: str) -> bytes:
    if len(seed) != 32:
        raise ManifestError(f"Ed25519 private seed must be 32 bytes, got {len(seed)}")
    with tempfile.TemporaryDirectory(prefix="pylon-ed25519-") as tmp:
        key_path = Path(tmp) / "priv.der"
        _write_mode_0600(key_path, ED25519_PKCS8_PREFIX + seed)
        try:
            proc = subprocess.run(
                [
                    openssl_bin,
                    "pkey",
                    "-inform",
                    "DER",
                    "-in",
                    str(key_path),
                    "-pubout",
                    "-outform",
                    "DER",
                ],
                capture_output=True,
                check=False,
                timeout=OPENSSL_TIMEOUT_SECS,
            )
        except subprocess.TimeoutExpired as exc:
            raise ManifestError(
                f"openssl pkey timed out after {OPENSSL_TIMEOUT_SECS}s"
            ) from exc
        finally:
            _wipe_and_unlink(key_path)
    if proc.returncode != 0:
        err = proc.stderr.decode("utf-8", errors="replace").strip()
        raise ManifestError(f"openssl pkey failed: {err}")
    spki = proc.stdout
    if len(spki) != 44 or not spki.startswith(ED25519_SPKI_PREFIX):
        raise ManifestError(f"unexpected OpenSSL Ed25519 SPKI output ({len(spki)} bytes)")
    return spki[len(ED25519_SPKI_PREFIX) :]


def _openssl_sign(seed: bytes, message: bytes, openssl_bin: str) -> bytes:
    if len(seed) != 32:
        raise ManifestError(f"Ed25519 private seed must be 32 bytes, got {len(seed)}")
    # OpenSSL 3.x `pkeyutl -rawin` refuses 0-byte input buffers; RFC 8032 Ed25519 is deterministic.
    if not message:
        return _python_sign(seed, message)
    with tempfile.TemporaryDirectory(prefix="pylon-ed25519-") as tmp:
        tmp_dir = Path(tmp)
        key_path = tmp_dir / "priv.der"
        msg_path = tmp_dir / "msg.bin"
        sig_path = tmp_dir / "sig.bin"
        _write_mode_0600(key_path, ED25519_PKCS8_PREFIX + seed)
        try:
            msg_path.write_bytes(message)
            try:
                proc = subprocess.run(
                    [
                        openssl_bin,
                        "pkeyutl",
                        "-sign",
                        "-inkey",
                        str(key_path),
                        "-keyform",
                        "DER",
                        "-rawin",
                        "-in",
                        str(msg_path),
                        "-out",
                        str(sig_path),
                    ],
                    capture_output=True,
                    check=False,
                    timeout=OPENSSL_TIMEOUT_SECS,
                )
            except subprocess.TimeoutExpired as exc:
                raise ManifestError(
                    f"openssl pkeyutl -sign timed out after {OPENSSL_TIMEOUT_SECS}s"
                ) from exc
            if proc.returncode != 0:
                err = proc.stderr.decode("utf-8", errors="replace").strip()
                raise ManifestError(f"openssl pkeyutl -sign failed: {err}")
            sig = sig_path.read_bytes()
        finally:
            _wipe_and_unlink(key_path)
    if len(sig) != 64:
        raise ManifestError(f"openssl produced {len(sig)}-byte signature, expected 64")
    return sig


def _openssl_verify(pubkey: bytes, message: bytes, sig: bytes, openssl_bin: str) -> bool:
    if len(pubkey) != 32 or len(sig) != 64 or all(b == 0 for b in pubkey):
        return False
    # Enforce canonical scalar S < L and non-small-order checks regardless of OpenSSL version.
    if int.from_bytes(sig[32:], "little") >= _L:
        return False
    a_point = _point_decode(pubkey)
    r_point = _point_decode(sig[:32])
    if a_point is None or r_point is None:
        return False
    if _is_small_order(a_point) or _is_small_order(r_point):
        return False
    # OpenSSL 3.x `pkeyutl -rawin` refuses 0-byte input buffers.
    if not message:
        return _python_verify(pubkey, message, sig)
    with tempfile.TemporaryDirectory(prefix="pylon-ed25519-") as tmp:
        tmp_dir = Path(tmp)
        pub_path = tmp_dir / "pub.der"
        msg_path = tmp_dir / "msg.bin"
        sig_path = tmp_dir / "sig.bin"
        pub_path.write_bytes(ED25519_SPKI_PREFIX + pubkey)
        msg_path.write_bytes(message)
        sig_path.write_bytes(sig)
        try:
            proc = subprocess.run(
                [
                    openssl_bin,
                    "pkeyutl",
                    "-verify",
                    "-pubin",
                    "-inkey",
                    str(pub_path),
                    "-keyform",
                    "DER",
                    "-rawin",
                    "-in",
                    str(msg_path),
                    "-sigfile",
                    str(sig_path),
                ],
                capture_output=True,
                check=False,
                timeout=OPENSSL_TIMEOUT_SECS,
            )
        except subprocess.TimeoutExpired as exc:
            raise ManifestError(
                f"openssl pkeyutl -verify timed out after {OPENSSL_TIMEOUT_SECS}s"
            ) from exc
    return proc.returncode == 0


def ed25519_public_from_seed(seed: bytes, backend: str = "auto") -> bytes:
    resolved = _resolve_backend(backend)
    if resolved == "openssl":
        openssl_bin = _find_openssl()
        assert openssl_bin is not None
        return _openssl_public_from_seed(seed, openssl_bin)
    return _python_public_from_seed(seed)


def ed25519_sign(seed: bytes, message: bytes, backend: str = "auto") -> bytes:
    resolved = _resolve_backend(backend)
    if resolved == "openssl":
        openssl_bin = _find_openssl()
        assert openssl_bin is not None
        return _openssl_sign(seed, message, openssl_bin)
    return _python_sign(seed, message)


def ed25519_verify(pubkey: bytes, message: bytes, sig: bytes, backend: str = "auto") -> bool:
    resolved = _resolve_backend(backend)
    if resolved == "openssl":
        openssl_bin = _find_openssl()
        assert openssl_bin is not None
        return _openssl_verify(pubkey, message, sig, openssl_bin)
    return _python_verify(pubkey, message, sig)


def decode_base64_exact(raw: str, expected_len: int, label: str) -> bytes:
    text = raw.strip()
    if not text:
        raise ManifestError(f"{label} is empty")
    padding = (-len(text)) % 4
    try:
        decoded = base64.b64decode(text + ("=" * padding), validate=True)
    except Exception as exc:
        raise ManifestError(f"{label} is not valid base64: {exc}") from exc
    if len(decoded) != expected_len:
        raise ManifestError(
            f"{label} decoded to {len(decoded)} bytes, expected {expected_len}"
        )
    return decoded


def decode_signature_bytes(raw: bytes) -> bytes:
    if len(raw) > MAX_SIGNATURE_BYTES:
        raise ManifestError(
            f"signature exceeds maximum size ({len(raw)} > {MAX_SIGNATURE_BYTES} bytes)"
        )
    if len(raw) == 64:
        return raw
    try:
        text = raw.decode("utf-8").strip()
    except UnicodeDecodeError as exc:
        raise ManifestError("signature must be 64 raw bytes or base64-encoded 64 bytes") from exc
    return decode_base64_exact(text, 64, "signature")


def extract_verifying_key_from_manifest_rs(path: Path) -> bytes:
    """Parse `pub const UPDATE_VERIFYING_KEY: [u8; 32] = [...];` from manifest.rs."""
    try:
        source = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise ManifestError(f"failed to read {path}: {exc}") from exc

    match = re.search(
        r"pub\s+const\s+UPDATE_VERIFYING_KEY\s*:\s*\[\s*u8\s*;\s*32\s*\]\s*=\s*\[(?P<body>[^\]]*)\]\s*;",
        source,
        re.DOTALL,
    )
    if not match:
        raise ManifestError(f"UPDATE_VERIFYING_KEY constant not found in {path}")

    body = re.sub(r"//[^\n]*", "", match.group("body")).strip()
    if ";" in body:
        parts = [p.strip() for p in body.split(";")]
        if len(parts) != 2:
            raise ManifestError(f"malformed repeat array in UPDATE_VERIFYING_KEY: [{body}]")
        val = _parse_rust_u8_literal(parts[0])
        count = int(parts[1].replace("_", ""), 0)
        if count != 32:
            raise ManifestError(f"UPDATE_VERIFYING_KEY repeat count is {count}, expected 32")
        return bytes([val] * 32)

    items = [item.strip() for item in body.split(",") if item.strip()]
    if len(items) != 32:
        raise ManifestError(
            f"UPDATE_VERIFYING_KEY in {path} has {len(items)} bytes, expected 32"
        )
    return bytes(_parse_rust_u8_literal(item) for item in items)


def _parse_rust_u8_literal(token: str) -> int:
    cleaned = token.strip().removesuffix("u8").replace("_", "")
    try:
        val = int(cleaned, 0)
    except ValueError as exc:
        raise ManifestError(f"invalid Rust u8 literal in UPDATE_VERIFYING_KEY: {token!r}") from exc
    if not (0 <= val <= 255):
        raise ManifestError(f"byte value out of range in UPDATE_VERIFYING_KEY: {token!r}")
    return val


def validate_safe_filename(name: str) -> None:
    if (
        not name
        or len(name) > 200
        or name in (".", "..")
        or name.startswith(".")
        or name.startswith("-")
        or ".." in name
        or any(ch in name for ch in ("/", "\\", "\0", ":"))
        or not all(0x21 <= ord(ch) <= 0x7E for ch in name)
    ):
        raise ManifestError(f"disallowed release artifact filename: {name!r}")


def reject_url_hazards(url: str) -> None:
    if not url or any(
        b <= 0x20 or b == 0x7F or b in (ord("\\"), 0) for b in url.encode("utf-8")
    ):
        raise ManifestError(f"URL contains invalid or whitespace characters: {url!r}")
    lower = url.lower()
    if "%2e" in lower or "%2f" in lower or "%5c" in lower:
        raise ManifestError(f"URL contains disallowed percent-encoded characters: {url!r}")
    if "://" not in url:
        raise ManifestError(f"URL is missing a scheme: {url!r}")
    _, after_scheme = url.split("://", 1)
    for segment in after_scheme.split("/")[1:]:
        if segment in (".", ".."):
            raise ManifestError(f"URL must not contain path traversal segments: {url!r}")


def validate_repo(repo: str) -> str:
    if not REPO_RE.match(repo):
        raise ManifestError(f"invalid GitHub repository slug: {repo!r}")
    return repo


def validate_semver(version: str) -> str:
    if not SEMVER_RE.match(version):
        raise ManifestError(
            f"invalid semver version {version!r} (expected e.g. '0.2.0', without leading 'v')"
        )
    return version


def sha256_and_size(path: Path) -> tuple[str, int]:
    if not path.is_file():
        raise ManifestError(f"artifact file not found: {path}")
    digest = hashlib.sha256()
    total = 0
    with path.open("rb") as fp:
        while True:
            chunk = fp.read(CHUNK_SIZE)
            if not chunk:
                break
            digest.update(chunk)
            total += len(chunk)
    if total == 0 or total > MAX_INSTALLER_BYTES:
        raise ManifestError(
            f"artifact {path} has invalid size {total} (must be 1..={MAX_INSTALLER_BYTES})"
        )
    return digest.hexdigest().lower(), total


def validate_manifest_dict(
    data: Any,
    repo: str = DEFAULT_REPO,
    expected_version: str | None = None,
) -> dict[str, Any]:
    validate_repo(repo)
    repo_prefix = f"https://github.com/{repo}/"

    if not isinstance(data, dict):
        raise ManifestError("manifest root must be a JSON object")

    schema = data.get("schema")
    if not isinstance(schema, int) or isinstance(schema, bool) or schema != SUPPORTED_SCHEMA:
        raise ManifestError(f"unsupported manifest schema: {schema!r} (expected {SUPPORTED_SCHEMA})")

    version = data.get("version")
    if not isinstance(version, str):
        raise ManifestError("manifest 'version' must be a string")
    validate_semver(version)
    if expected_version is not None:
        validate_semver(expected_version)
        if version != expected_version:
            raise ManifestError(
                f"manifest version {version!r} does not match expected {expected_version!r}"
            )

    notes_url = data.get("notes_url")
    if not isinstance(notes_url, str):
        raise ManifestError("manifest 'notes_url' must be a string")
    reject_url_hazards(notes_url)
    expected_notes_url = f"{repo_prefix}releases/tag/v{version}"
    if notes_url != expected_notes_url:
        raise ManifestError(
            f"manifest notes_url {notes_url!r} does not match expected {expected_notes_url!r}"
        )

    files = data.get("files")
    if not isinstance(files, dict):
        raise ManifestError("manifest 'files' must be an object")

    expected_dl_prefix = f"{repo_prefix}releases/download/v{version}/"
    for platform in REQUIRED_PLATFORMS:
        entry = files.get(platform)
        if not isinstance(entry, dict):
            raise ManifestError(f"manifest files.{platform} must be an object")
        url = entry.get("url")
        sha = entry.get("sha256")
        size = entry.get("size")

        if not isinstance(url, str):
            raise ManifestError(f"manifest files.{platform}.url must be a string")
        reject_url_hazards(url)
        if "?" in url or "#" in url:
            raise ManifestError(f"files.{platform}.url must not contain query or fragment: {url!r}")
        if "/latest/" in url or url.endswith("/latest"):
            raise ManifestError(
                f"files.{platform}.url must be version-pinned and never reference /latest: {url!r}"
            )
        if not url.startswith(expected_dl_prefix):
            raise ManifestError(
                f"files.{platform}.url must start with {expected_dl_prefix!r}, got {url!r}"
            )
        remainder = url[len(expected_dl_prefix) :]
        if not remainder or "/" in remainder:
            raise ManifestError(
                f"files.{platform}.url must point directly to a single filename: {url!r}"
            )
        validate_safe_filename(remainder)

        if not isinstance(sha, str) or not SHA256_RE.match(sha) or sha != sha.lower():
            raise ManifestError(
                f"files.{platform}.sha256 must be 64 lowercase hexadecimal characters"
            )
        if (
            not isinstance(size, int)
            or isinstance(size, bool)
            or size <= 0
            or size > MAX_INSTALLER_BYTES
        ):
            raise ManifestError(
                f"files.{platform}.size must be an integer in 1..={MAX_INSTALLER_BYTES}, got {size!r}"
            )

    return data


def build_manifest(
    version: str,
    windows_path: Path,
    appimage_path: Path,
    deb_path: Path,
    repo: str = DEFAULT_REPO,
) -> dict[str, Any]:
    validate_semver(version)
    validate_repo(repo)
    base_dl = f"https://github.com/{repo}/releases/download/v{version}/"

    files: dict[str, dict[str, Any]] = {}
    for platform, path in (
        ("windows", windows_path),
        ("appimage", appimage_path),
        ("deb", deb_path),
    ):
        validate_safe_filename(path.name)
        digest, size = sha256_and_size(path)
        files[platform] = {
            "url": f"{base_dl}{path.name}",
            "sha256": digest,
            "size": size,
        }

    manifest: dict[str, Any] = {
        "schema": SUPPORTED_SCHEMA,
        "version": version,
        "notes_url": f"https://github.com/{repo}/releases/tag/v{version}",
        "files": files,
    }
    validate_manifest_dict(manifest, repo=repo, expected_version=version)
    return manifest


def serialize_manifest(manifest: dict[str, Any]) -> bytes:
    encoded = (json.dumps(manifest, indent=2, ensure_ascii=True) + "\n").encode("utf-8")
    if len(encoded) > MAX_MANIFEST_BYTES:
        raise ManifestError(
            f"serialized manifest exceeds maximum size ({len(encoded)} > {MAX_MANIFEST_BYTES})"
        )
    return encoded


def format_rust_key_array(pubkey: bytes) -> str:
    if len(pubkey) != 32:
        raise ManifestError(f"expected 32-byte public key, got {len(pubkey)}")
    rows = []
    for offset in range(0, 32, 8):
        chunk = ", ".join(f"0x{b:02x}" for b in pubkey[offset : offset + 8])
        rows.append(f"    {chunk},")
    return "pub const UPDATE_VERIFYING_KEY: [u8; 32] = [\n" + "\n".join(rows) + "\n];"


def default_manifest_rs_path() -> Path:
    return (
        Path(__file__).resolve().parent.parent
        / "native"
        / "client"
        / "pylon-client-host"
        / "src"
        / "updater"
        / "manifest.rs"
    )


def cmd_generate(args: argparse.Namespace) -> int:
    manifest = build_manifest(
        version=args.version,
        windows_path=args.windows,
        appimage_path=args.appimage,
        deb_path=args.deb,
        repo=args.repo,
    )
    raw = serialize_manifest(manifest)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_bytes(raw)
    print(f"wrote {args.out} ({len(raw)} bytes, version {args.version})")
    return 0


def cmd_sign(args: argparse.Namespace) -> int:
    raw_key = os.environ.get(SIGNING_KEY_ENV_VAR, "")
    if not raw_key.strip():
        raise ManifestError(
            f"environment variable {SIGNING_KEY_ENV_VAR} is required for signing"
        )
    seed = decode_base64_exact(raw_key, 32, SIGNING_KEY_ENV_VAR)

    try:
        manifest_bytes = args.manifest.read_bytes()
    except OSError as exc:
        raise ManifestError(f"failed to read manifest {args.manifest}: {exc}") from exc
    if not manifest_bytes or len(manifest_bytes) > MAX_MANIFEST_BYTES:
        raise ManifestError(
            f"manifest byte length {len(manifest_bytes)} out of bounds (1..={MAX_MANIFEST_BYTES})"
        )

    sig = ed25519_sign(seed, manifest_bytes, backend=args.backend)
    pub = ed25519_public_from_seed(seed, backend=args.backend)
    if not ed25519_verify(pub, manifest_bytes, sig, backend=args.backend):
        raise ManifestError("internal error: generated signature failed self-verification")

    out_path = args.out if args.out is not None else Path(f"{args.manifest}.sig")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_bytes(sig)
    print(
        f"wrote {out_path} ({len(sig)} bytes, pubkey={pub.hex()[:16]}..., "
        f"backend={_resolve_backend(args.backend)})"
    )
    return 0


def cmd_verify(args: argparse.Namespace) -> int:
    try:
        manifest_bytes = args.manifest.read_bytes()
    except OSError as exc:
        raise ManifestError(f"failed to read manifest {args.manifest}: {exc}") from exc
    if len(manifest_bytes) > MAX_MANIFEST_BYTES:
        raise ManifestError(
            f"manifest exceeds maximum size ({len(manifest_bytes)} > {MAX_MANIFEST_BYTES} bytes)"
        )

    sig_path = args.sig if args.sig is not None else Path(f"{args.manifest}.sig")
    try:
        sig_raw = sig_path.read_bytes()
    except OSError as exc:
        raise ManifestError(f"failed to read signature {sig_path}: {exc}") from exc
    sig = decode_signature_bytes(sig_raw)

    if args.pubkey_hex is not None:
        try:
            pubkey = bytes.fromhex(args.pubkey_hex.strip())
        except ValueError as exc:
            raise ManifestError(f"invalid --pubkey-hex: {exc}") from exc
        if len(pubkey) != 32:
            raise ManifestError(f"--pubkey-hex must be 64 hex chars (32 bytes), got {len(pubkey)}")
        key_source = "--pubkey-hex"
    elif args.pubkey_b64 is not None:
        pubkey = decode_base64_exact(args.pubkey_b64, 32, "--pubkey-b64")
        key_source = "--pubkey-b64"
    else:
        manifest_rs = args.manifest_rs if args.manifest_rs is not None else default_manifest_rs_path()
        pubkey = extract_verifying_key_from_manifest_rs(manifest_rs)
        key_source = str(manifest_rs)

    if all(b == 0 for b in pubkey):
        raise ManifestError(
            f"refusing to verify with all-zero placeholder verifying key from {key_source}"
        )

    # Verify Ed25519 signature over exact raw manifest bytes BEFORE parsing JSON.
    if not ed25519_verify(pubkey, manifest_bytes, sig, backend=args.backend):
        raise ManifestError(f"Ed25519 signature verification FAILED against key from {key_source}")

    try:
        parsed = json.loads(manifest_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ManifestError(f"signed manifest is not valid UTF-8 JSON: {exc}") from exc

    validate_manifest_dict(parsed, repo=args.repo, expected_version=args.expected_version)
    print(
        f"OK verified {args.manifest} v{parsed['version']} against {key_source} "
        f"(pubkey={pubkey.hex()[:16]}..., backend={_resolve_backend(args.backend)})"
    )
    return 0


def cmd_keygen(args: argparse.Namespace) -> int:
    seed = secrets.token_bytes(32)
    pub = ed25519_public_from_seed(seed, backend=args.backend)
    probe = b"pylon-ed25519-keygen-self-test"
    sig = ed25519_sign(seed, probe, backend=args.backend)
    if not ed25519_verify(pub, probe, sig, backend=args.backend):
        raise ManifestError("internal error: generated keypair failed self-verification")

    seed_b64 = base64.b64encode(seed).decode("ascii")
    pub_b64 = base64.b64encode(pub).decode("ascii")
    pub_hex = pub.hex()
    rust_const = format_rust_key_array(pub)

    if args.json:
        print(
            json.dumps(
                {
                    "private_seed_b64": seed_b64,
                    "public_key_hex": pub_hex,
                    "public_key_b64": pub_b64,
                    "rust_const": rust_const,
                },
                indent=2,
            )
        )
        return 0

    print(f"# GitHub Actions environment secret ({SIGNING_KEY_ENV_VAR}):")
    print(seed_b64)
    print()
    print("# Public key (hex):")
    print(pub_hex)
    print()
    print("# Public key (base64):")
    print(pub_b64)
    print()
    print("# Paste into native/client/pylon-client-host/src/updater/manifest.rs:")
    print(rust_const)
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Generate, sign, and verify Pylon native update manifests (native.json)."
    )
    parser.add_argument(
        "--backend",
        choices=("auto", "openssl", "python"),
        default="auto",
        help="Ed25519 backend (default: auto, preferring openssl when on PATH).",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    p_gen = sub.add_parser("generate", help="Generate canonical native.json from release artifacts.")
    p_gen.add_argument("--version", required=True, help="Release semver version (e.g. 0.2.0).")
    p_gen.add_argument("--windows", type=Path, required=True, help="Path to Windows NSIS setup.exe.")
    p_gen.add_argument("--appimage", type=Path, required=True, help="Path to Linux AppImage.")
    p_gen.add_argument("--deb", type=Path, required=True, help="Path to Linux .deb package.")
    p_gen.add_argument("--out", type=Path, required=True, help="Output path for native.json.")
    p_gen.add_argument(
        "--repo",
        default=DEFAULT_REPO,
        help="GitHub owner/repo slug (default: %(default)s).",
    )
    p_gen.set_defaults(func=cmd_generate)

    p_sign = sub.add_parser(
        "sign",
        help=f"Sign native.json using the base64 32-byte Ed25519 seed in ${SIGNING_KEY_ENV_VAR}.",
    )
    p_sign.add_argument("--manifest", type=Path, required=True, help="Path to native.json.")
    p_sign.add_argument(
        "--out",
        type=Path,
        default=None,
        help="Output signature path (default: <manifest>.sig).",
    )
    p_sign.set_defaults(func=cmd_sign)

    p_ver = sub.add_parser(
        "verify",
        help="Verify native.json.sig and validate native.json schema and URL policy.",
    )
    p_ver.add_argument("--manifest", type=Path, required=True, help="Path to native.json.")
    p_ver.add_argument(
        "--sig",
        type=Path,
        default=None,
        help="Path to native.json.sig (default: <manifest>.sig).",
    )
    key_group = p_ver.add_mutually_exclusive_group()
    key_group.add_argument(
        "--manifest-rs",
        type=Path,
        default=None,
        help="Path to updater/manifest.rs containing UPDATE_VERIFYING_KEY.",
    )
    key_group.add_argument("--pubkey-hex", default=None, help="64-char hex Ed25519 public key.")
    key_group.add_argument("--pubkey-b64", default=None, help="Base64 32-byte Ed25519 public key.")
    p_ver.add_argument(
        "--repo",
        default=DEFAULT_REPO,
        help="Expected GitHub owner/repo slug (default: %(default)s).",
    )
    p_ver.add_argument(
        "--expected-version",
        default=None,
        help="Optional expected manifest semver version (e.g. 0.2.0).",
    )
    p_ver.set_defaults(func=cmd_verify)

    p_key = sub.add_parser(
        "keygen",
        help="Generate a fresh Ed25519 keypair for release signing and manifest.rs embedding.",
    )
    p_key.add_argument("--json", action="store_true", help="Emit JSON output.")
    p_key.set_defaults(func=cmd_keygen)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except ManifestError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
