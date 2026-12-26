#!/usr/bin/env python3
"""Unit tests for scripts/check-cef-security.py."""

from __future__ import annotations

import http.client
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_PATH = Path(__file__).resolve().parent / "check-cef-security.py"


def _load_module():
    spec = importlib.util.spec_from_file_location("check_cef_security", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


mod = _load_module()


class _BytesResponse(io.BytesIO):
    def __enter__(self) -> "_BytesResponse":
        return self

    def __exit__(self, *args: object) -> None:
        self.close()


class CheckCefSecurityTests(unittest.TestCase):
    def _write_cargo_lock(self, directory: Path, cef_version: str = "158.0.7") -> Path:
        lock = directory / "Cargo.lock"
        lock.write_text(
            '[[package]]\nname = "cef-dll-sys"\nversion = "158.1.1+' + cef_version + '"\n',
            encoding="utf-8",
        )
        return lock

    def test_incomplete_read_returns_exit_code_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock = self._write_cargo_lock(Path(tmp))
            with mock.patch.object(
                mod.urllib.request,
                "urlopen",
                side_effect=http.client.IncompleteRead(b'{"partial":'),
            ):
                rc = mod.main(["--cargo-lock", str(lock)])
            self.assertEqual(rc, 2)

    def test_http_exception_returns_exit_code_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock = self._write_cargo_lock(Path(tmp))
            with mock.patch.object(
                mod.urllib.request,
                "urlopen",
                side_effect=http.client.BadStatusLine("HTTP/1.1"),
            ):
                rc = mod.main(["--cargo-lock", str(lock)])
            self.assertEqual(rc, 2)

    def test_unicode_decode_error_returns_exit_code_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock = self._write_cargo_lock(Path(tmp))
            with mock.patch.object(
                mod.urllib.request,
                "urlopen",
                return_value=_BytesResponse(b"\xff\xfe\xfd"),
            ):
                rc = mod.main(["--cargo-lock", str(lock)])
            self.assertEqual(rc, 2)

    def test_invalid_json_returns_exit_code_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            lock = self._write_cargo_lock(Path(tmp))
            with mock.patch.object(
                mod.urllib.request,
                "urlopen",
                return_value=_BytesResponse(b"{not-valid-json"),
            ):
                rc = mod.main(["--cargo-lock", str(lock)])
            self.assertEqual(rc, 2)

    def test_read_pinned_cef_version_from_repo_cargo_lock(self) -> None:
        crate_ver, cef_ver = mod.read_pinned_cef_version(mod.default_cargo_lock_path())
        self.assertRegex(crate_ver, r"^\d+\.\d+\.\d+$")
        self.assertRegex(cef_ver, r"^\d+\.\d+\.\d+")

    def test_compare_versions_statuses(self) -> None:
        self.assertEqual(mod.compare_versions("140.0.7000.10", "140.0.7000.10")[0], "current")
        self.assertEqual(mod.compare_versions("141.0.7100.1", "140.0.7000.10")[0], "current")
        self.assertEqual(mod.compare_versions("139.0.6900.99", "140.0.7000.10")[0], "behind_major")
        self.assertEqual(mod.compare_versions("140.0.6999.99", "140.0.7000.10")[0], "behind_build")
        self.assertEqual(mod.compare_versions("140.0.7000.9", "140.0.7000.10")[0], "behind_patch")

    def test_main_current_behind_and_allow_behind_exit_codes(self) -> None:
        spotify = {
            "linux64": {
                "versions": [
                    {
                        "cef_version": "158.0.7+g1234+chromium-140.0.7000.10",
                        "chromium_version": "140.0.7000.10",
                        "channel": "stable",
                    }
                ]
            },
            "windows64": {
                "versions": [
                    {
                        "cef_version": "158.0.7+g1234+chromium-140.0.7000.10",
                        "chromium_version": "140.0.7000.10",
                        "channel": "stable",
                    }
                ]
            },
        }
        dash_current = [{"version": "140.0.7000.10", "time": 2000}]
        dash_newer = [{"version": "140.0.7000.12", "time": 3000}]

        def fake_urlopen(dash_payload):
            def _open(req, timeout=30.0):
                url = req.full_url if hasattr(req, "full_url") else str(req)
                if "spotifycdn" in url:
                    return _BytesResponse(json.dumps(spotify).encode("utf-8"))
                return _BytesResponse(json.dumps(dash_payload).encode("utf-8"))

            return _open

        with tempfile.TemporaryDirectory() as tmp:
            lock = self._write_cargo_lock(Path(tmp), "158.0.7")
            with mock.patch.object(mod.urllib.request, "urlopen", side_effect=fake_urlopen(dash_current)):
                self.assertEqual(mod.main(["--cargo-lock", str(lock)]), 0)
            with mock.patch.object(mod.urllib.request, "urlopen", side_effect=fake_urlopen(dash_newer)):
                self.assertEqual(mod.main(["--cargo-lock", str(lock)]), 1)
            with mock.patch.object(mod.urllib.request, "urlopen", side_effect=fake_urlopen(dash_newer)):
                self.assertEqual(mod.main(["--cargo-lock", str(lock), "--allow-behind"]), 0)


if __name__ == "__main__":
    unittest.main()
