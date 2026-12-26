#!/usr/bin/env python3
"""Unit tests for scripts/native-manifest.py and release tag SemVer validation."""

from __future__ import annotations

import base64
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT_PATH = REPO_ROOT / "scripts" / "native-manifest.py"
RELEASE_WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "native-release.yml"


def _load_module():
    spec = importlib.util.spec_from_file_location("native_manifest", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


mod = _load_module()

VALID_SEMVERS = (
    "0.2.0",
    "0.2.0-rc.1",
    "0.2.0-0a",
    "0.2.0-0",
    "0.2.0-a",
    "0.2.0-beta-1",
    "0.2.0-0-1",
    "0.2.0-1-rc.2",
    "10.20.30",
)

INVALID_SEMVERS = (
    "01.2.3",
    "0.02.3",
    "0.2.03",
    "0.2.0-01",
    "0.2.0-rc.01",
    "0.2.0--",
    "0.2.0-",
    "0.2.0-rc.",
    "0.2.0-rc..1",
    "0.2.0-.rc",
    "0.2.0-rc-",
    "0.2.0+build.1",
    "v0.2.0",
)


class NativeManifestTests(unittest.TestCase):
    def test_semver_accepts_valid_versions(self) -> None:
        for version in VALID_SEMVERS:
            with self.subTest(version=version):
                self.assertEqual(mod.validate_semver(version), version)

    def test_semver_rejects_invalid_versions(self) -> None:
        for version in INVALID_SEMVERS:
            with self.subTest(version=version):
                with self.assertRaises(mod.ManifestError):
                    mod.validate_semver(version)

    def test_release_workflow_bash_semver_regex_matches_python(self) -> None:
        workflow_text = RELEASE_WORKFLOW_PATH.read_text(encoding="utf-8")
        m_id = re.search(r"semver_id='([^']+)'", workflow_text)
        m_re = re.search(r'semver_re="([^"]+)"', workflow_text)
        self.assertIsNotNone(m_id, "semver_id missing from native-release.yml")
        self.assertIsNotNone(m_re, "semver_re missing from native-release.yml")
        assert m_id is not None and m_re is not None

        script = (
            f"semver_id='{m_id.group(1)}'\n"
            f'semver_re="{m_re.group(1)}"\n'
            '[[ "$1" =~ $semver_re ]]\n'
        )
        for version in VALID_SEMVERS:
            tag = f"v{version}"
            with self.subTest(valid_tag=tag):
                proc = subprocess.run(["bash", "-c", script, "_", tag], check=False)
                self.assertEqual(proc.returncode, 0, f"expected bash regex to accept {tag}")
        for version in INVALID_SEMVERS:
            tag = version if version.startswith("v") else f"v{version}"
            if version == "v0.2.0":
                tag = "0.2.0"
            with self.subTest(invalid_tag=tag):
                proc = subprocess.run(["bash", "-c", script, "_", tag], check=False)
                self.assertNotEqual(proc.returncode, 0, f"expected bash regex to reject {tag}")

    def test_write_mode_0600_wipes_and_unlinks_on_mid_write_failure(self) -> None:
        real_fdopen = os.fdopen
        real_wipe = mod._wipe_and_unlink
        wiped_paths: list[tuple[Path, bytes]] = []

        class _FailingWriter:
            def __init__(self, inner):
                self._inner = inner

            def __enter__(self):
                return self

            def __exit__(self, exc_type, exc, tb):
                self._inner.close()

            def write(self, data: bytes) -> int:
                self._inner.write(data[:16])
                self._inner.flush()
                raise OSError("simulated mid-write I/O failure")

            def flush(self) -> None:
                self._inner.flush()

        def spy_wipe(path: Path) -> None:
            pre_bytes = path.read_bytes() if path.exists() else b""
            wiped_paths.append((path, pre_bytes))
            real_wipe(path)

        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "priv.der"
            secret_payload = b"SECRET-PRIVATE-KEY-MATERIAL-0123456789"
            with (
                mock.patch.object(
                    os, "fdopen", side_effect=lambda fd, mode: _FailingWriter(real_fdopen(fd, mode))
                ),
                mock.patch.object(mod, "_wipe_and_unlink", side_effect=spy_wipe),
            ):
                with self.assertRaises(OSError):
                    mod._write_mode_0600(target, secret_payload)

            self.assertEqual(len(wiped_paths), 1)
            self.assertEqual(wiped_paths[0][0], target)
            self.assertEqual(wiped_paths[0][1], secret_payload[:16])
            self.assertFalse(target.exists())

    def test_openssl_helpers_pass_timeout_and_fail_closed_on_timeout(self) -> None:
        seed = bytes(range(32))
        pub = mod._python_public_from_seed(seed)
        sig = mod._python_sign(seed, b"hello")

        seen_timeouts: list[object] = []

        def fake_timeout(*args, **kwargs):
            seen_timeouts.append(kwargs.get("timeout"))
            raise subprocess.TimeoutExpired(cmd=args[0], timeout=kwargs.get("timeout", 0))

        with mock.patch.object(mod.subprocess, "run", side_effect=fake_timeout):
            with self.assertRaises(mod.ManifestError):
                mod._openssl_public_from_seed(seed, "openssl")
            with self.assertRaises(mod.ManifestError):
                mod._openssl_sign(seed, b"hello", "openssl")
            with self.assertRaises(mod.ManifestError):
                mod._openssl_verify(pub, b"hello", sig, "openssl")

        self.assertEqual(seen_timeouts, [30, 30, 30])

    def test_ed25519_rfc8032_vectors_and_strict_verification(self) -> None:
        vectors = [
            (
                "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
                "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
                "",
                "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
                "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
            ),
            (
                "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
                "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
                "72",
                "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da"
                "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
            ),
            (
                "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
                "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
                "af82",
                "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac"
                "18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
            ),
        ]
        for seed_hex, pub_hex, msg_hex, sig_hex in vectors:
            seed = bytes.fromhex(seed_hex)
            pub = bytes.fromhex(pub_hex)
            msg = bytes.fromhex(msg_hex)
            sig = bytes.fromhex(sig_hex)
            self.assertEqual(mod._python_public_from_seed(seed), pub)
            self.assertEqual(mod._python_sign(seed, msg), sig)
            self.assertTrue(mod._python_verify(pub, msg, sig))

            # Non-canonical scalar S >= L must be rejected.
            s_val = int.from_bytes(sig[32:], "little") + mod._L
            if s_val < (1 << 256):
                bad_sig = sig[:32] + s_val.to_bytes(32, "little")
                self.assertFalse(mod._python_verify(pub, msg, bad_sig))

        # Small-order public key (identity point y=1) must be rejected.
        identity_pub = (1).to_bytes(32, "little")
        self.assertFalse(mod._python_verify(identity_pub, b"msg", bytes(64)))

    def test_generate_sign_verify_roundtrip_and_placeholder_rejection(self) -> None:
        seed = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
        pub_hex = mod._python_public_from_seed(seed).hex()

        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            win = tmp_dir / "pylon-0.2.0-rc.1-setup.exe"
            ai = tmp_dir / "pylon-0.2.0-rc.1.AppImage"
            deb = tmp_dir / "pylon_0.2.0-rc.1_amd64.deb"
            for path, body in ((win, b"win"), (ai, b"appimage"), (deb, b"deb")):
                path.write_bytes(body)

            manifest_path = tmp_dir / "native.json"
            sig_path = tmp_dir / "native.json.sig"

            rc = mod.main(
                [
                    "--backend",
                    "python",
                    "generate",
                    "--version",
                    "0.2.0-rc.1",
                    "--windows",
                    str(win),
                    "--appimage",
                    str(ai),
                    "--deb",
                    str(deb),
                    "--out",
                    str(manifest_path),
                ]
            )
            self.assertEqual(rc, 0)

            with mock.patch.dict(
                os.environ, {mod.SIGNING_KEY_ENV_VAR: base64.b64encode(seed).decode("ascii")}
            ):
                rc = mod.main(
                    [
                        "--backend",
                        "python",
                        "sign",
                        "--manifest",
                        str(manifest_path),
                        "--out",
                        str(sig_path),
                    ]
                )
            self.assertEqual(rc, 0)

            rc = mod.main(
                [
                    "--backend",
                    "python",
                    "verify",
                    "--manifest",
                    str(manifest_path),
                    "--sig",
                    str(sig_path),
                    "--pubkey-hex",
                    pub_hex,
                    "--expected-version",
                    "0.2.0-rc.1",
                ]
            )
            self.assertEqual(rc, 0)

            # Repo manifest.rs placeholder key [0u8; 32] must fail closed.
            rc = mod.main(
                [
                    "--backend",
                    "python",
                    "verify",
                    "--manifest",
                    str(manifest_path),
                    "--sig",
                    str(sig_path),
                    "--manifest-rs",
                    str(mod.default_manifest_rs_path()),
                ]
            )
            self.assertEqual(rc, 1)


if __name__ == "__main__":
    unittest.main()
