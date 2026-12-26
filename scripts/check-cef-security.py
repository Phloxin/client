#!/usr/bin/env python3
"""Check whether the pinned CEF/Chromium version lags behind Chromium Stable.

Reads the pinned `cef-dll-sys` version from `native/web/Cargo.lock`, resolves
its Chromium version via Spotify's CEF builds index, and compares it against
the latest Chromium Stable releases on Linux and Windows from Chromium Dash.

Uses only the Python 3 standard library.
"""

from __future__ import annotations

import argparse
import http.client
import json
import re
import sys
import urllib.error
import urllib.request
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

SPOTIFY_INDEX_URL = "https://cef-builds.spotifycdn.com/index.json"
CHROMIUM_DASH_URLS = {
    "linux": "https://chromiumdash.appspot.com/fetch_releases?channel=Stable&platform=Linux&num=5",
    "windows": "https://chromiumdash.appspot.com/fetch_releases?channel=Stable&platform=Windows&num=5",
}
PLATFORM_CONFIG = {
    "linux": ("Linux", "linux64"),
    "windows": ("Windows", "windows64"),
}

VERSION_4_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)\.(\d+)$")
CEF_SHORT_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:\+|$)")


class CheckError(RuntimeError):
    """Raised when lockfile parsing, network fetch, or API validation fails."""


@dataclass(frozen=True)
class PlatformResult:
    platform: str
    label: str
    spotify_platform: str
    pinned_cef: str
    pinned_cef_full: str
    pinned_chromium: str
    stable_chromium: str
    status: str  # "current", "behind_major", "behind_build", "behind_patch"
    delta: str
    latest_cef_for_stable_milestone: str | None
    latest_cef_for_stable_chromium: str | None
    latest_cef_for_stable_channel: str | None
    latest_stable_cef_overall: str | None
    latest_stable_cef_overall_chromium: str | None


def parse_chromium_version(raw: str) -> tuple[int, int, int, int]:
    """Parse a four-part Chromium version string `M.m.B.P`."""
    match = VERSION_4_RE.match(raw.strip())
    if not match:
        raise CheckError(f"invalid Chromium version string: {raw!r}")
    return tuple(int(part) for part in match.groups())  # type: ignore[return-value]


def parse_cef_short_tuple(raw: str) -> tuple[int, int, int]:
    """Parse the leading `M.m.p` portion of a CEF version for tie-breaking."""
    match = CEF_SHORT_RE.match(raw.strip())
    if not match:
        return (0, 0, 0)
    return tuple(int(part) for part in match.groups())  # type: ignore[return-value]


def read_pinned_cef_version(cargo_lock_path: Path) -> tuple[str, str]:
    """Return `(crate_version, cef_version)` for `cef-dll-sys` in Cargo.lock."""
    try:
        text = cargo_lock_path.read_text(encoding="utf-8")
    except OSError as exc:
        raise CheckError(f"failed to read {cargo_lock_path}: {exc}") from exc

    in_pkg = False
    is_cef_dll_sys = False
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if line == "[[package]]":
            in_pkg = True
            is_cef_dll_sys = False
            continue
        if in_pkg and line.startswith("name = "):
            name = line.split("=", 1)[1].strip().strip('"')
            is_cef_dll_sys = name == "cef-dll-sys"
            continue
        if in_pkg and is_cef_dll_sys and line.startswith("version = "):
            full = line.split("=", 1)[1].strip().strip('"')
            if "+" not in full:
                raise CheckError(
                    f"cef-dll-sys version {full!r} in {cargo_lock_path} has no '+<cef>' suffix"
                )
            crate_ver, cef_ver = full.split("+", 1)
            if not cef_ver:
                raise CheckError(
                    f"cef-dll-sys version {full!r} in {cargo_lock_path} has an empty CEF version"
                )
            return crate_ver, cef_ver

    raise CheckError(f"package 'cef-dll-sys' not found in {cargo_lock_path}")


def fetch_json(url: str, timeout: float) -> Any:
    """Fetch and decode JSON from `url` with a timeout."""
    req = urllib.request.Request(
        url,
        headers={
            "User-Agent": "pylon-check-cef-security/1.0",
            "Accept": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return json.load(resp)
    except urllib.error.HTTPError as exc:
        raise CheckError(f"HTTP {exc.code} fetching {url}: {exc.reason}") from exc
    except (urllib.error.URLError, TimeoutError, OSError, http.client.HTTPException) as exc:
        raise CheckError(f"network error fetching {url}: {exc}") from exc
    except (json.JSONDecodeError, UnicodeDecodeError) as exc:
        raise CheckError(f"invalid JSON from {url}: {exc}") from exc


def extract_latest_stable_chromium(dash_payload: Any, label: str) -> str:
    """Pick the most recently released Chromium Stable version from Chromium Dash.

    When a next milestone is in Early Stable alongside a newer security patch on
    the current Stable milestone, prefer the higher release timestamp and break
    ties by `(major, build, patch, minor)`.
    """
    if not isinstance(dash_payload, list) or not dash_payload:
        raise CheckError(f"Chromium Dash returned no Stable releases for {label}")

    candidates: list[tuple[tuple[int, int, int, int, int], str]] = []
    for entry in dash_payload:
        if not isinstance(entry, dict):
            continue
        version = entry.get("version")
        if isinstance(version, str) and VERSION_4_RE.match(version.strip()):
            ver = version.strip()
            parsed = parse_chromium_version(ver)
            raw_time = entry.get("time")
            ts = int(raw_time) if isinstance(raw_time, (int, float)) else 0
            candidates.append(((ts, parsed[0], parsed[2], parsed[3], parsed[1]), ver))

    if not candidates:
        raise CheckError(f"Chromium Dash payload for {label} contained no valid versions")

    candidates.sort(key=lambda item: item[0])
    return candidates[-1][1]


def _version_sort_key(entry: dict[str, Any]) -> tuple[int, int, int, int, int, int, int]:
    chrom = parse_chromium_version(str(entry["chromium_version"]))
    cef_short = parse_cef_short_tuple(str(entry.get("cef_version", "")))
    return (chrom[0], chrom[2], chrom[3], chrom[1], cef_short[0], cef_short[1], cef_short[2])


def resolve_spotify_cef_info(
    spotify_index: Any,
    spotify_platform: str,
    pinned_cef: str,
    stable_milestone: int,
) -> tuple[dict[str, Any], dict[str, Any] | None, dict[str, Any] | None]:
    """Return `(pinned_entry, latest_for_milestone, latest_stable_overall)`."""
    if not isinstance(spotify_index, dict) or spotify_platform not in spotify_index:
        raise CheckError(
            f"platform {spotify_platform!r} missing from Spotify CEF builds index"
        )
    plat_obj = spotify_index[spotify_platform]
    versions = plat_obj.get("versions") if isinstance(plat_obj, dict) else None
    if not isinstance(versions, list) or not versions:
        raise CheckError(
            f"no CEF versions listed for {spotify_platform!r} in Spotify index"
        )

    valid_entries: list[dict[str, Any]] = []
    for entry in versions:
        if not isinstance(entry, dict):
            continue
        cef_ver = entry.get("cef_version")
        chrom_ver = entry.get("chromium_version")
        if isinstance(cef_ver, str) and isinstance(chrom_ver, str):
            if VERSION_4_RE.match(chrom_ver.strip()):
                valid_entries.append(entry)

    if not valid_entries:
        raise CheckError(f"no valid CEF version entries for {spotify_platform!r}")

    pinned_matches = [
        entry
        for entry in valid_entries
        if entry["cef_version"] == pinned_cef
        or entry["cef_version"].startswith(f"{pinned_cef}+")
    ]
    if not pinned_matches:
        raise CheckError(
            f"pinned CEF version {pinned_cef!r} not found for {spotify_platform!r} in Spotify index"
        )
    pinned_matches.sort(key=_version_sort_key)
    pinned_entry = pinned_matches[-1]

    milestone_entries = [
        entry
        for entry in valid_entries
        if parse_chromium_version(entry["chromium_version"])[0] == stable_milestone
    ]
    milestone_stable = [
        entry for entry in milestone_entries if str(entry.get("channel", "")).lower() == "stable"
    ]
    latest_for_milestone: dict[str, Any] | None = None
    if milestone_stable:
        milestone_stable.sort(key=_version_sort_key)
        latest_for_milestone = milestone_stable[-1]
    elif milestone_entries:
        milestone_entries.sort(key=_version_sort_key)
        latest_for_milestone = milestone_entries[-1]

    all_stable = [
        entry for entry in valid_entries if str(entry.get("channel", "")).lower() == "stable"
    ]
    latest_stable_overall: dict[str, Any] | None = None
    if all_stable:
        all_stable.sort(key=_version_sort_key)
        latest_stable_overall = all_stable[-1]

    return pinned_entry, latest_for_milestone, latest_stable_overall


def compare_versions(pinned_chromium: str, stable_chromium: str) -> tuple[str, str]:
    """Compare `(major, build, patch)` of pinned vs Stable Chromium."""
    p_maj, _p_min, p_bld, p_pat = parse_chromium_version(pinned_chromium)
    s_maj, _s_min, s_bld, s_pat = parse_chromium_version(stable_chromium)

    if p_maj < s_maj:
        diff = s_maj - p_maj
        noun = "milestone" if diff == 1 else "milestones"
        return "behind_major", f"{diff} major {noun} behind ({p_maj} -> {s_maj})"
    if p_maj > s_maj:
        return "current", f"ahead of Stable milestone ({p_maj} > {s_maj})"

    if p_bld < s_bld:
        return "behind_build", f"build branch behind ({p_bld} -> {s_bld})"
    if p_bld > s_bld:
        return "current", f"ahead of Stable build ({p_bld} > {s_bld})"

    if p_pat < s_pat:
        diff = s_pat - p_pat
        noun = "patch" if diff == 1 else "patches"
        return "behind_patch", f"{diff} security {noun} behind ({p_pat} -> {s_pat})"
    if p_pat > s_pat:
        return "current", f"ahead of Stable patch ({p_pat} > {s_pat})"

    return "current", "up to date"


def evaluate_platforms(
    pinned_cef: str,
    spotify_index: Any,
    dash_payloads: dict[str, Any],
) -> list[PlatformResult]:
    """Evaluate all configured platforms against pre-fetched API payloads."""
    results: list[PlatformResult] = []
    for key, (label, spotify_platform) in PLATFORM_CONFIG.items():
        if key not in dash_payloads:
            raise CheckError(f"missing Chromium Dash payload for {label}")
        stable_chromium = extract_latest_stable_chromium(dash_payloads[key], label)
        stable_milestone = parse_chromium_version(stable_chromium)[0]
        pinned_entry, milestone_cef, overall_cef = resolve_spotify_cef_info(
            spotify_index, spotify_platform, pinned_cef, stable_milestone
        )
        pinned_chromium = str(pinned_entry["chromium_version"]).strip()
        status, delta = compare_versions(pinned_chromium, stable_chromium)
        results.append(
            PlatformResult(
                platform=key,
                label=label,
                spotify_platform=spotify_platform,
                pinned_cef=pinned_cef,
                pinned_cef_full=str(pinned_entry["cef_version"]),
                pinned_chromium=pinned_chromium,
                stable_chromium=stable_chromium,
                status=status,
                delta=delta,
                latest_cef_for_stable_milestone=(
                    str(milestone_cef["cef_version"]) if milestone_cef else None
                ),
                latest_cef_for_stable_chromium=(
                    str(milestone_cef["chromium_version"]) if milestone_cef else None
                ),
                latest_cef_for_stable_channel=(
                    str(milestone_cef.get("channel")) if milestone_cef else None
                ),
                latest_stable_cef_overall=(
                    str(overall_cef["cef_version"]) if overall_cef else None
                ),
                latest_stable_cef_overall_chromium=(
                    str(overall_cef["chromium_version"]) if overall_cef else None
                ),
            )
        )
    return results


def format_text_report(
    cargo_lock: Path,
    crate_ver: str,
    pinned_cef: str,
    results: list[PlatformResult],
) -> str:
    behind = any(r.status != "current" for r in results)
    lines = [
        f"CEF pin: cef-dll-sys {crate_ver}+{pinned_cef} ({cargo_lock})",
        f"Status: {'BEHIND' if behind else 'CURRENT'}",
        "",
    ]
    for r in results:
        lines.append(f"[{r.label} / {r.spotify_platform}] {r.status}: {r.delta}")
        lines.append(f"  Pinned CEF:      {r.pinned_cef_full} (Chromium {r.pinned_chromium})")
        lines.append(f"  Stable Chromium: {r.stable_chromium}")
        if r.latest_cef_for_stable_milestone:
            chan = r.latest_cef_for_stable_channel or "unknown"
            lines.append(
                f"  Latest Spotify CEF for M{parse_chromium_version(r.stable_chromium)[0]} ({chan}): "
                f"{r.latest_cef_for_stable_milestone} (Chromium {r.latest_cef_for_stable_chromium})"
            )
        else:
            lines.append(
                f"  Latest Spotify CEF for M{parse_chromium_version(r.stable_chromium)[0]}: "
                "not yet published"
            )
            if r.latest_stable_cef_overall:
                lines.append(
                    f"  Latest stable Spotify CEF overall: {r.latest_stable_cef_overall} "
                    f"(Chromium {r.latest_stable_cef_overall_chromium})"
                )
        lines.append("")
    return "\n".join(lines).rstrip()


def default_cargo_lock_path() -> Path:
    return Path(__file__).resolve().parent.parent / "native" / "web" / "Cargo.lock"


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Check whether the pinned CEF/Chromium version lags behind Chromium Stable."
    )
    parser.add_argument(
        "--cargo-lock",
        type=Path,
        default=default_cargo_lock_path(),
        help="Path to native/web/Cargo.lock (default: %(default)s)",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit machine-readable JSON output.",
    )
    parser.add_argument(
        "--allow-behind",
        action="store_true",
        help="Exit 0 even when the pinned CEF version is behind Chromium Stable.",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=30.0,
        help="HTTP request timeout in seconds (default: %(default)s).",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        crate_ver, pinned_cef = read_pinned_cef_version(args.cargo_lock)
        spotify_index = fetch_json(SPOTIFY_INDEX_URL, timeout=args.timeout)
        dash_payloads = {
            platform: fetch_json(url, timeout=args.timeout)
            for platform, url in CHROMIUM_DASH_URLS.items()
        }
        results = evaluate_platforms(pinned_cef, spotify_index, dash_payloads)
    except CheckError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    behind = any(r.status != "current" for r in results)
    if args.json:
        payload = {
            "cargo_lock": str(args.cargo_lock),
            "cef_dll_sys_version": f"{crate_ver}+{pinned_cef}",
            "pinned_cef": pinned_cef,
            "status": "behind" if behind else "current",
            "platforms": [asdict(r) for r in results],
        }
        print(json.dumps(payload, indent=2))
    else:
        print(format_text_report(args.cargo_lock, crate_ver, pinned_cef, results))

    if behind and not args.allow_behind:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
