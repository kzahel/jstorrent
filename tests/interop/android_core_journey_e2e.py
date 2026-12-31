#!/usr/bin/env python3
"""Pure-UI Android core user journey E2E & crash sweep against a local seed.

Uses zero debug-only intent hooks and zero `run-as` calls, so it runs
identically against the R8-minified `benchmark` APK (`org.rstorrent.benchmark`),
the `debug` APK (`org.rstorrent.bootstrap`), or a disposable fresh-AVD
production install (`com.jstorrent.app`).

With `--profile-capture-mode`, exercises onboarding, SAF folder selection,
live seeded download, all 6 torrent detail tabs, Library, Speed, DHT Info,
Settings, and Logs against an already-installed package without wiping the app
afterward, so `scripts/generate-android-baseline-profile.sh` can dump real ART
profiles covering seeded torrent views.
"""

from __future__ import annotations

import argparse
import gc
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import platform
import re
import shlex
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
import xml.etree.ElementTree as ET
from pathlib import Path

import libtorrent as lt

from android_reactive_surface import (
    STORAGE_SELECTION_LABELS,
    Adb,
    bounds_area,
    click_labeled,
    dump_ui,
    tap_bounds,
)
from browser_media_library_surface import FILES as MEDIA_FILES
from browser_media_library_surface import ROOT_NAME as MEDIA_ROOT_NAME
from browser_media_library_surface import create_media_fixture
from first_verified_piece import (
    ScenarioFailure,
    add_seed,
    create_session,
    wait_for_listener,
)
from headless_avd import (
    OwnedHeadlessAvd,
    android_sdk_root,
    default_adb,
    default_emulator,
)
from magnet_metadata import magnet_uri

GRANT_FOLDER = "JSTorrentCoreJourney"
GRANT_PATH = f"/sdcard/Download/{GRANT_FOLDER}"
IN_APP_MAGNET_FILE = "InAppMagnetFixture.bin"
PICKED_TORRENT_FILE = "PickedTorrentFixture.bin"
PICKED_TORRENT_META = "picked-fixture.torrent"
SHOW_TITLE = "North Shore Stories"
DETAIL_TABS = ("Details", "Status", "Files", "Trackers", "Peers", "Pieces")
UI_TIMEOUT_SECONDS = 30
DOWNLOAD_TIMEOUT_SECONDS = 120

CRASH_PATTERNS = (
    ("fatal_exception", re.compile(r"FATAL EXCEPTION")),
    ("anr", re.compile(r"ANR in\s+")),
    ("native_abort", re.compile(r"(?:Fatal signal \d+|Abort message:)")),
    ("class_cast", re.compile(r"java\.lang\.ClassCastException:")),
    ("r8_linkage", re.compile(r"java\.lang\.(?:NoSuchMethodError|NoClassDefFoundError|NoSuchFieldError):")),
    ("lateinit_uninitialized", re.compile(r"kotlin\.UninitializedPropertyAccessException:")),
)


def parse_arguments() -> argparse.Namespace:
    repository = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__)
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--serial", help="explicit authorized ADB serial")
    target.add_argument("--avd", help="existing AVD name for a harness-owned headless emulator")
    target.add_argument(
        "--fresh-avd",
        action="store_true",
        help="create and reap a fresh disposable API 35 AVD",
    )
    parser.add_argument(
        "--headless",
        action="store_true",
        help="required with --avd; launch with no host window",
    )
    parser.add_argument(
        "--package",
        choices=("org.rstorrent.benchmark", "org.rstorrent.bootstrap", "com.jstorrent.app"),
        default="org.rstorrent.benchmark",
    )
    parser.add_argument(
        "--apk",
        type=Path,
        default=None,
        help="APK to install (defaults to benchmark/debug APK for the chosen package)",
    )
    parser.add_argument(
        "--profile-capture-mode",
        action="store_true",
        help="run against an already-installed package and skip final force-stop/delete/reset",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=None,
        help="optional directory to save report.json, screenshots, and logcat.txt",
    )
    parser.add_argument("--adb", type=Path, default=default_adb())
    parser.add_argument("--emulator", type=Path, default=default_emulator())
    args = parser.parse_args()
    if args.avd and not args.headless:
        parser.error("--avd requires --headless")
    if args.package == "com.jstorrent.app" and not args.fresh_avd:
        parser.error("com.jstorrent.app is allowed only with --fresh-avd")
    if args.apk is None and not args.profile_capture_mode:
        if args.package == "org.rstorrent.benchmark":
            args.apk = repository / "clients/android/app/build/outputs/apk/benchmark/app-benchmark.apk"
        elif args.package == "org.rstorrent.bootstrap":
            args.apk = repository / "clients/android/app/build/outputs/apk/debug/app-debug.apk"
        else:
            parser.error("--apk is required for com.jstorrent.app")
    return args


def activity_component(package: str) -> str:
    if package == "com.jstorrent.app":
        return "com.jstorrent.app/com.jstorrent.app.MainActivity"
    return f"{package}/org.rstorrent.bootstrap.MainActivity"


def fresh_ui(adb: Adb) -> ET.Element:
    last_error: Exception | None = None
    for _ in range(6):
        adb.shell("rm", "-f", "/sdcard/rstorrent-window.xml", check=False)
        dumped = adb.shell("uiautomator", "dump", "/sdcard/rstorrent-window.xml", check=False)
        if dumped.returncode == 0:
            xml = adb.shell("cat", "/sdcard/rstorrent-window.xml", check=False)
            if xml.returncode == 0 and "<hierarchy" in xml.stdout:
                try:
                    return ET.fromstring(xml.stdout)
                except ET.ParseError as error:
                    last_error = error
            else:
                last_error = ScenarioFailure(xml.stderr or xml.stdout)
        else:
            last_error = ScenarioFailure(dumped.stderr or dumped.stdout)
        time.sleep(0.3)
    raise ScenarioFailure(f"uiautomator dump failed after retries: {last_error}")


def node_texts(root: ET.Element, package: str | None = None) -> list[str]:
    values: list[str] = []
    for node in root.iter():
        if package is not None and node.attrib.get("package") != package:
            continue
        for key in ("text", "content-desc"):
            val = node.attrib.get(key, "")
            if val:
                values.append(val)
    return values


def contains_text(root: ET.Element, fragment: str, *, package: str | None = None, exact: bool = False) -> bool:
    needle = fragment.casefold()
    for val in node_texts(root, package):
        if exact and val.casefold() == needle:
            return True
        if not exact and needle in val.casefold():
            return True
    return False


def find_clickable(
    root: ET.Element,
    label: str,
    *,
    package: str | None = None,
    exact: bool = True,
) -> ET.Element | None:
    needle = label.casefold()
    candidates: list[ET.Element] = []
    for node in root.iter():
        if node.attrib.get("clickable") != "true" or node.attrib.get("enabled") == "false":
            continue
        if package is not None and node.attrib.get("package") != package:
            continue
        if bounds_area(node.attrib.get("bounds", "")) <= 0:
            continue
        matched = False
        for desc in node.iter():
            for key in ("text", "content-desc"):
                val = desc.attrib.get(key, "").strip().casefold()
                if not val:
                    continue
                if (exact and val == needle) or (not exact and needle in val):
                    matched = True
                    break
            if matched:
                break
        if matched:
            candidates.append(node)
    return min(candidates, key=lambda n: bounds_area(n.attrib["bounds"]), default=None)


def wait_for_ui(adb: Adb, description: str, predicate, *, timeout: float = UI_TIMEOUT_SECONDS) -> ET.Element:
    deadline = time.monotonic() + timeout
    last_root = fresh_ui(adb)
    while time.monotonic() < deadline:
        if predicate(last_root):
            return last_root
        time.sleep(0.25)
        last_root = fresh_ui(adb)
    raise ScenarioFailure(
        f"Timed out waiting for {description}.\nVisible texts: {node_texts(last_root)}"
    )


def tap_label(
    adb: Adb,
    label: str,
    *,
    package: str | None = None,
    exact: bool = True,
    timeout: float = UI_TIMEOUT_SECONDS,
) -> None:
    root = wait_for_ui(
        adb,
        f"clickable {label!r}",
        lambda r: find_clickable(r, label, package=package, exact=exact) is not None,
        timeout=timeout,
    )
    node = find_clickable(root, label, package=package, exact=exact)
    assert node is not None
    tap_bounds(adb, node.attrib["bounds"])


def long_press_bounds(adb: Adb, bounds: str, duration_ms: int = 800) -> None:
    coords = [int(v) for v in re.findall(r"-?\d+", bounds)]
    cx = (coords[0] + coords[2]) // 2
    cy = (coords[1] + coords[3]) // 2
    adb.shell("input", "swipe", str(cx), str(cy), str(cx), str(cy), str(duration_ms))


def long_press_label(
    adb: Adb,
    label: str,
    *,
    package: str | None = None,
    exact: bool = False,
    timeout: float = UI_TIMEOUT_SECONDS,
) -> None:
    root = wait_for_ui(
        adb,
        f"long-pressable {label!r}",
        lambda r: find_clickable(r, label, package=package, exact=exact) is not None,
        timeout=timeout,
    )
    node = find_clickable(root, label, package=package, exact=exact)
    assert node is not None
    long_press_bounds(adb, node.attrib["bounds"])


def resumed_activity(adb: Adb) -> str:
    activities = adb.shell("dumpsys", "activity", "activities").stdout
    for line in activities.splitlines():
        if "mResumedActivity" in line or "topResumedActivity" in line:
            return line.strip()
    return ""


class LocalHttpTracker:
    """Minimal loopback HTTP/1.1 tracker returning one compact IPv4 peer."""

    def __init__(self, peer_port: int) -> None:
        compact_peer = socket.inet_aton("127.0.0.1") + struct.pack("!H", peer_port)
        body = bytes(
            lt.bencode(
                {
                    b"interval": 900,
                    b"peers": compact_peer,
                    b"tracker id": b"controlled",
                }
            )
        )
        self.requests: list[str] = []
        tracker = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self) -> None:
                tracker.requests.append(self.path)
                try:
                    self.send_response(200)
                    self.send_header("Content-Type", "text/plain")
                    self.send_header("Content-Length", str(len(body)))
                    self.send_header("Connection", "close")
                    self.end_headers()
                    self.wfile.write(body)
                except (BrokenPipeError, ConnectionResetError):
                    return

            def log_message(self, format: str, *args) -> None:
                return

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = int(self.server.server_address[1])
        self._thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self._thread.start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


def create_single_file_fixture(
    directory: Path,
    filename: str,
    size: int,
    seed_byte: int,
    *,
    announce: str | None = None,
) -> tuple[lt.torrent_info, str, str, bytes]:
    directory.mkdir(parents=True, exist_ok=True)
    payload = bytes((i * 29 + seed_byte) % 256 for i in range(size))
    expected_sha256 = hashlib.sha256(payload).hexdigest()
    (directory / filename).write_bytes(payload)
    piece_size = 16 * 1024
    pieces = b"".join(
        hashlib.sha1(payload[i : i + piece_size]).digest()
        for i in range(0, len(payload), piece_size)
    )
    info = {
        b"name": filename.encode(),
        b"length": len(payload),
        b"piece length": piece_size,
        b"pieces": pieces,
    }
    metainfo: dict[bytes, object] = {b"info": info}
    if announce is not None:
        metainfo[b"announce"] = announce.encode()
    torrent_bytes = bytes(lt.bencode(metainfo))
    # Seed libtorrent without the tracker URL so only the Android app announces to it.
    ti = lt.torrent_info(bytes(lt.bencode({b"info": info})))
    infohash = hashlib.sha1(lt.bencode(info)).hexdigest()
    return ti, infohash, expected_sha256, torrent_bytes


def wait_for_file_sha256(adb: Adb, device_path: str, expected: str) -> None:
    deadline = time.monotonic() + DOWNLOAD_TIMEOUT_SECONDS
    last_out = ""
    while time.monotonic() < deadline:
        res = adb.shell("sha256sum", shlex.quote(device_path), check=False)
        if res.returncode == 0 and res.stdout.startswith(expected + " "):
            return
        last_out = f"rc={res.returncode} out={res.stdout.strip()!r}"
        time.sleep(0.4)
    raise ScenarioFailure(f"File {device_path} did not match SHA-256 {expected} ({last_out})")


def pick_torrent_file_from_documentsui(adb: Adb, folder: str, filename: str) -> None:
    """Pick <filename> from <folder> in Android DocumentsUI."""
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        root = fresh_ui(adb)
        nodes = list(root.iter())
        if not any("documentsui" in n.attrib.get("package", "").casefold() for n in nodes):
            return
        file_entry = next(
            (
                n
                for n in nodes
                if n.attrib.get("resource-id") == "android:id/title"
                and n.attrib.get("text") == filename
            ),
            None,
        )
        if file_entry is not None:
            tap_bounds(adb, file_entry.attrib["bounds"])
            time.sleep(0.5)
            continue
        folder_entry = next(
            (
                n
                for n in nodes
                if n.attrib.get("resource-id") == "android:id/title"
                and n.attrib.get("text") == folder
            ),
            None,
        )
        if folder_entry is not None:
            tap_bounds(adb, folder_entry.attrib["bounds"])
            time.sleep(0.4)
            continue
        # Navigate via Downloads (or external storage Download) if DocumentsUI opened in Recent.
        download_dir = next(
            (
                n
                for n in nodes
                if n.attrib.get("resource-id") == "android:id/title"
                and n.attrib.get("text") == "Download"
            ),
            None,
        )
        if download_dir is not None:
            tap_bounds(adb, download_dir.attrib["bounds"])
            time.sleep(0.4)
            continue
        downloads = click_labeled(nodes, {"Downloads"})
        nav = click_labeled(nodes, {"Show roots"})
        if downloads is not None:
            tap_bounds(adb, downloads.attrib["bounds"])
        elif nav is not None:
            tap_bounds(adb, nav.attrib["bounds"])
        time.sleep(0.35)
    raise ScenarioFailure(f"DocumentsUI did not pick {folder}/{filename}")


def display_size(adb: Adb) -> tuple[int, int]:
    out = adb.shell("wm", "size").stdout
    dims = next(
        (tok for tok in reversed(out.split()) if "x" in tok and all(p.isdigit() for p in tok.split("x", 1))),
        None,
    )
    if dims is None:
        return (1080, 1920)
    w, h = dims.split("x", 1)
    return int(w), int(h)


def scroll_and_tap(
    adb: Adb,
    label: str,
    *,
    package: str,
    exact: bool = True,
    max_swipes: int = 8,
) -> None:
    w, h = display_size(adb)
    for _ in range(max_swipes):
        root = fresh_ui(adb)
        node = find_clickable(root, label, package=package, exact=exact)
        if node is not None:
            tap_bounds(adb, node.attrib["bounds"])
            return
        adb.shell(
            "input",
            "swipe",
            str(w // 2),
            str(h * 3 // 4),
            str(w // 2),
            str(h // 4),
            "250",
        )
        time.sleep(0.3)
    tap_label(adb, label, package=package, exact=exact, timeout=5)


def find_tab(root: ET.Element, label: str, *, package: str) -> tuple[ET.Element | None, bool]:
    """Find a Material3 Tab node, returning (node, already_selected)."""
    needle = label.casefold()
    candidates: list[tuple[ET.Element, bool]] = []
    for node in root.iter():
        if node.attrib.get("package") != package or node.attrib.get("enabled") == "false":
            continue
        is_clickable = node.attrib.get("clickable") == "true"
        is_selected = node.attrib.get("selected") == "true"
        if not (is_clickable or is_selected):
            continue
        if bounds_area(node.attrib.get("bounds", "")) <= 0:
            continue
        if any(
            desc.attrib.get("text", "").strip().casefold() == needle
            for desc in node.iter()
        ):
            candidates.append((node, is_selected))
    if not candidates:
        return (None, False)
    return min(candidates, key=lambda item: bounds_area(item[0].attrib["bounds"]))


def tap_detail_tab(adb: Adb, label: str, *, package: str) -> None:
    """Tap a tab in SecondaryScrollableTabRow, scrolling horizontally if offscreen."""
    w, _ = display_size(adb)
    for attempt in range(6):
        root = fresh_ui(adb)
        node, already_selected = find_tab(root, label, package=package)
        if node is not None:
            if not already_selected:
                tap_bounds(adb, node.attrib["bounds"])
            return
        # Find the y-center of any visible detail tab to swipe the tab strip horizontally.
        anchor = next(
            (tab_node for tab in DETAIL_TABS
             if (tab_node := find_tab(root, tab, package=package)[0]) is not None),
            None,
        )
        if anchor is None:
            time.sleep(0.3)
            continue
        coords = [int(v) for v in re.findall(r"-?\d+", anchor.attrib["bounds"])]
        y = (coords[1] + coords[3]) // 2
        if attempt < 3:
            adb.shell("input", "swipe", str(w * 4 // 5), str(y), str(w // 5), str(y), "250")
        else:
            adb.shell("input", "swipe", str(w // 5), str(y), str(w * 4 // 5), str(y), "250")
        time.sleep(0.3)
    node, already_selected = find_tab(fresh_ui(adb), label, package=package)
    if node is None:
        raise ScenarioFailure(f"Could not find torrent detail tab {label!r}")
    if not already_selected:
        tap_bounds(adb, node.attrib["bounds"])


def check_no_old_branding(root: ET.Element, stage: str, package: str) -> None:
    leaks = [val for val in node_texts(root, package) if "rstorrent" in val.casefold()]
    if leaks:
        raise ScenarioFailure(f"Visible old branding at {stage}: {leaks}")


def capture_stage(
    adb: Adb,
    output: Path | None,
    stages: list[str],
    stage: str,
    package: str,
) -> ET.Element:
    root = fresh_ui(adb)
    check_no_old_branding(root, stage, package)
    stages.append(stage)
    if output is not None:
        output.mkdir(parents=True, exist_ok=True)
        adb.capture_screenshot(output / f"{stage}.png")
    print(f"stage={stage}", flush=True)
    return root


def dismiss_onboarding(adb: Adb, package: str) -> None:
    root = wait_for_ui(
        adb,
        "onboarding or primary screen",
        lambda r: (
            contains_text(r, "Save and continue", package=package, exact=True)
            or find_clickable(r, "More options", package=package) is not None
            or click_labeled(list(r.iter()), STORAGE_SELECTION_LABELS) is not None
        ),
    )
    if not contains_text(root, "Save and continue", package=package, exact=True):
        return
    for _ in range(4):
        root = fresh_ui(adb)
        option = find_clickable(root, "Include usage statistics", package=package, exact=False)
        still_checked = any(
            n.attrib.get("package") == package
            and n.attrib.get("checkable") == "true"
            and n.attrib.get("checked") == "true"
            for n in root.iter()
        )
        if not still_checked:
            break
        if option is not None:
            tap_bounds(adb, option.attrib["bounds"])
        time.sleep(0.5)
    wait_for_ui(
        adb,
        "usage statistics unchecked",
        lambda r: not any(
            n.attrib.get("package") == package
            and n.attrib.get("checkable") == "true"
            and n.attrib.get("checked") == "true"
            for n in r.iter()
        ),
        timeout=10,
    )
    tap_label(adb, "Save and continue", package=package)
    wait_for_ui(
        adb,
        "onboarding dismissed",
        lambda r: not contains_text(r, "Save and continue", package=package, exact=True),
    )


def grant_saf_folder(adb: Adb, package: str, folder: str) -> None:
    root = wait_for_ui(
        adb,
        "SAF folder button or ready Add button",
        lambda r: (
            click_labeled(list(r.iter()), STORAGE_SELECTION_LABELS) is not None
            or find_clickable(r, "Add torrent", package=package) is not None
        ),
    )
    selection = click_labeled(list(root.iter()), STORAGE_SELECTION_LABELS)
    if selection is None:
        return
    tap_bounds(adb, selection.attrib["bounds"])
    deadline = time.monotonic() + 60
    accepted = False
    while time.monotonic() < deadline:
        root = fresh_ui(adb)
        nodes = list(root.iter())
        documents = any("documentsui" in n.attrib.get("package", "").casefold() for n in nodes)
        if accepted and not documents:
            break
        if accepted:
            allow = click_labeled(nodes, {"Allow"})
            if allow is not None:
                tap_bounds(adb, allow.attrib["bounds"])
                time.sleep(0.3)
                continue
        else:
            entered = any(
                n.attrib.get("text") == folder
                and n.attrib.get("resource-id", "").endswith(":id/breadcrumb_text")
                for n in nodes
            )
            if entered:
                use = click_labeled(
                    [n for n in nodes if n.attrib.get("enabled") != "false"],
                    {"Use this folder", "Select"},
                )
                if use is not None and bounds_area(use.attrib["bounds"]) > 0:
                    tap_bounds(adb, use.attrib["bounds"])
                    accepted = True
                    time.sleep(0.3)
                    continue
            else:
                entry = next(
                    (
                        n
                        for n in nodes
                        if n.attrib.get("resource-id") == "android:id/title"
                        and n.attrib.get("text") == folder
                    ),
                    None,
                )
                if entry is not None:
                    tap_bounds(adb, entry.attrib["bounds"])
                    time.sleep(0.3)
                    continue
                downloads = click_labeled(nodes, {"Downloads"})
                nav = click_labeled(nodes, {"Show roots"})
                if downloads is not None:
                    tap_bounds(adb, downloads.attrib["bounds"])
                elif nav is not None:
                    tap_bounds(adb, nav.attrib["bounds"])
        time.sleep(0.3)
    else:
        raise ScenarioFailure(f"SAF DocumentsUI picker did not grant {folder}")

    wait_for_ui(
        adb,
        "download folder ready",
        lambda r: (
            find_clickable(r, "Add torrent", package=package) is not None
            and not contains_text(r, "Choose a download folder", package=package)
        ),
    )


def verify_files_sha256(adb: Adb, base_dir: str, seed_root: Path) -> dict[str, str]:
    verified: dict[str, str] = {}
    for relative, _ in MEDIA_FILES:
        expected = hashlib.sha256((seed_root / relative).read_bytes()).hexdigest()
        device_path = f"{base_dir}/{relative}"
        result = adb.shell("sha256sum", shlex.quote(device_path), check=False)
        if result.returncode != 0 or not result.stdout.startswith(expected + " "):
            raise ScenarioFailure(
                f"SHA-256 mismatch for {device_path}: expected={expected} got={result.stdout.strip()!r}"
            )
        verified[relative] = expected
    return verified


def wait_for_all_files_verified(adb: Adb, base_dir: str, seed_root: Path) -> dict[str, str]:
    expected_map = {
        relative: hashlib.sha256((seed_root / relative).read_bytes()).hexdigest()
        for relative, _ in MEDIA_FILES
    }
    deadline = time.monotonic() + DOWNLOAD_TIMEOUT_SECONDS
    last_error = ""
    while time.monotonic() < deadline:
        all_ok = True
        for relative, expected in expected_map.items():
            device_path = f"{base_dir}/{relative}"
            res = adb.shell("sha256sum", shlex.quote(device_path), check=False)
            if res.returncode != 0 or not res.stdout.startswith(expected + " "):
                all_ok = False
                last_error = f"{relative}: rc={res.returncode} out={res.stdout.strip()!r}"
                break
        if all_ok:
            return expected_map
        time.sleep(0.5)
    raise ScenarioFailure(f"Download did not finish with verified SHA-256 within {DOWNLOAD_TIMEOUT_SECONDS}s ({last_error})")


def audit_logcat(logcat: str, package: str) -> list[str]:
    findings: list[str] = []
    lines = logcat.splitlines()
    for idx, line in enumerate(lines):
        window = "\n".join(lines[max(0, idx - 2): min(len(lines), idx + 6)])
        relevant = (
            package in window
            or "org.rstorrent.bootstrap" in window
            or "RSTorrentProduct" in window
        )
        if not relevant:
            continue
        for kind, pattern in CRASH_PATTERNS:
            if pattern.search(line):
                findings.append(f"{kind}: {line.strip()}")
    return findings


def run_journey(
    adb: Adb,
    args: argparse.Namespace,
    work: Path,
    report: dict,
) -> None:
    package = args.package
    activity = activity_component(package)
    stages: list[str] = report.setdefault("stages", [])

    if not args.profile_capture_mode:
        assert args.apk is not None
        if not args.apk.is_file():
            raise ScenarioFailure(f"APK does not exist: {args.apk}")
        report["apkSha256"] = hashlib.sha256(args.apk.read_bytes()).hexdigest()
        adb.run("install", "-r", str(args.apk), timeout=120)
        adb.shell("pm", "clear", package)

    api = int(adb.shell("getprop", "ro.build.version.sdk").stdout.strip())
    if api >= 33:
        adb.shell("pm", "grant", package, "android.permission.POST_NOTIFICATIONS", check=False)
    adb.shell("rm", "-rf", GRANT_PATH)
    adb.shell("mkdir", "-p", GRANT_PATH)
    adb.shell("cmd", "statusbar", "collapse", check=False)
    adb.run("logcat", "-c")

    # 1. Fresh launch + onboarding + SAF folder selection
    started = adb.shell("am", "start", "-W", "--activity-clear-task", "-n", activity, timeout=30)
    if "Status: ok" not in started.stdout:
        raise ScenarioFailure(f"Activity launch failed:\n{started.stdout}")
    dismiss_onboarding(adb, package)
    capture_stage(adb, args.output, stages, "after-onboarding", package)
    grant_saf_folder(adb, package, GRANT_FOLDER)
    capture_stage(adb, args.output, stages, "folder-granted", package)

    # 2. Local libtorrent seeder (multi-file TV fixture + in-app magnet + .torrent picker)
    fixture = create_media_fixture(work)
    session = create_session()
    tracker: LocalHttpTracker | None = None
    seeds: list = []
    port = None
    tracker_port = None
    try:
        port = wait_for_listener(session, [])
        tracker = LocalHttpTracker(port)
        tracker_port = tracker.port
        seeds.append(add_seed(session, fixture.torrent_info, fixture.seed_directory, []))

        in_app_dir = work / "in-app-seed"
        in_app_ti, in_app_hash, in_app_sha256, _ = create_single_file_fixture(
            in_app_dir, IN_APP_MAGNET_FILE, 64 * 1024, seed_byte=11
        )
        seeds.append(add_seed(session, in_app_ti, in_app_dir, []))

        picked_dir = work / "picked-seed"
        picked_ti, _, picked_sha256, picked_bytes = create_single_file_fixture(
            picked_dir,
            PICKED_TORRENT_FILE,
            64 * 1024,
            seed_byte=47,
            announce=f"http://127.0.0.1:{tracker_port}/announce",
        )
        seeds.append(add_seed(session, picked_ti, picked_dir, []))
        local_picked_meta = work / PICKED_TORRENT_META
        local_picked_meta.write_bytes(picked_bytes)
        adb.run("push", str(local_picked_meta), f"{GRANT_PATH}/{PICKED_TORRENT_META}", timeout=30)

        adb.run("reverse", f"tcp:{port}", f"tcp:{port}")
        adb.run("reverse", f"tcp:{tracker_port}", f"tcp:{tracker_port}")
        uri = magnet_uri(fixture.info_hash, f"127.0.0.1:{port}")
        report["infoHash"] = fixture.info_hash

        adb.shell(
            "am",
            "start",
            "-W",
            "-n",
            activity,
            "-a",
            "android.intent.action.VIEW",
            "-d",
            shlex.quote(uri),
            timeout=30,
        )
        wait_for_ui(
            adb,
            "Add torrent intake dialog",
            lambda r: contains_text(r, "Add torrent", package=package, exact=True),
        )
        capture_stage(adb, args.output, stages, "external-intake-dialog", package)
        tap_label(adb, "Choose files…", package=package)

        wait_for_ui(
            adb,
            "file selection Download button",
            lambda r: find_clickable(r, "Download", package=package, exact=True) is not None,
            timeout=90,
        )
        capture_stage(adb, args.output, stages, "file-selection-ready", package)
        tap_label(adb, "Download", package=package)

        # 3. Wait for all seeded files to complete and match SHA-256 on disk
        device_content_root = f"{GRANT_PATH}/{MEDIA_ROOT_NAME}"
        seed_content_root = fixture.seed_directory / MEDIA_ROOT_NAME
        verified_hashes = wait_for_all_files_verified(adb, device_content_root, seed_content_root)
        report["verifiedFiles"] = len(verified_hashes)
        capture_stage(adb, args.output, stages, "download-complete", package)

        # 4. Open Torrent Detail and walk ALL 6 tabs + Pause/Resume
        tap_label(adb, MEDIA_ROOT_NAME, package=package, exact=False)
        wait_for_ui(
            adb,
            "torrent detail screen",
            lambda r: (
                contains_text(r, "Details", package=package, exact=True)
                and contains_text(r, "Status", package=package, exact=True)
            ),
        )
        for tab in DETAIL_TABS:
            tap_detail_tab(adb, tab, package=package)
            time.sleep(0.35)
            capture_stage(adb, args.output, stages, f"detail-tab-{tab.lower()}", package)
        tap_detail_tab(adb, "Status", package=package)

        wait_for_ui(
            adb,
            "Pause action on completed torrent",
            lambda r: find_clickable(r, "Pause", package=package, exact=True) is not None,
        )
        tap_label(adb, "Pause", package=package)
        wait_for_ui(
            adb,
            "Paused state",
            lambda r: contains_text(r, "Paused", package=package),
        )
        tap_label(adb, "Resume", package=package)
        wait_for_ui(
            adb,
            "Seeding state",
            lambda r: contains_text(r, "Seeding", package=package),
        )
        tap_label(adb, "Back", package=package)

        # 5. Exercise Library (browse show & open episodes), Speed, DHT Info, Settings, Logs
        for _ in range(2):
            tap_label(adb, "Library", package=package)
            wait_for_ui(
                adb,
                f"Library showing {SHOW_TITLE}",
                lambda r: contains_text(r, SHOW_TITLE, package=package),
            )
            tap_label(adb, "Torrents", package=package)
            wait_for_ui(
                adb,
                "Torrents list",
                lambda r: contains_text(r, MEDIA_ROOT_NAME, package=package),
            )

        tap_label(adb, "Library", package=package)
        wait_for_ui(
            adb,
            f"Library showing {SHOW_TITLE} S01E01",
            lambda r: contains_text(r, f"{SHOW_TITLE} S01E01", package=package),
        )
        capture_stage(adb, args.output, stages, "library-list", package)
        tap_label(adb, "TV shows", package=package)
        wait_for_ui(
            adb,
            "TV shows grouping",
            lambda r: contains_text(r, "5 episodes", package=package),
        )
        tap_label(adb, "5 episodes", package=package, exact=False)
        wait_for_ui(
            adb,
            "opened show episodes",
            lambda r: (
                contains_text(r, f"{SHOW_TITLE} S02E01", package=package)
                and not contains_text(r, "TV shows", package=package, exact=True)
            ),
        )
        capture_stage(adb, args.output, stages, "library-show-open", package)
        adb.shell("input", "keyevent", "KEYCODE_BACK")
        wait_for_ui(
            adb,
            "TV shows after Back",
            lambda r: contains_text(r, "TV shows", package=package, exact=True),
        )
        tap_label(adb, "All media", package=package)
        wait_for_ui(
            adb,
            "Library Play button",
            lambda r: find_clickable(r, "Play", package=package, exact=True) is not None,
        )
        tap_label(adb, "Play", package=package)
        player_deadline = time.monotonic() + UI_TIMEOUT_SECONDS
        while "PlayerActivity" not in resumed_activity(adb):
            if time.monotonic() > player_deadline:
                raise ScenarioFailure(f"Play did not launch PlayerActivity: {resumed_activity(adb)}")
            time.sleep(0.25)
        time.sleep(1.2)
        capture_stage(adb, args.output, stages, "library-player", package)
        adb.shell("input", "keyevent", "KEYCODE_BACK")
        wait_for_ui(
            adb,
            "returned to Library from PlayerActivity",
            lambda r: contains_text(r, "All media", package=package) and find_clickable(r, "Torrents", package=package) is not None,
        )
        tap_label(adb, "Torrents", package=package)

        # 5b. In-app Add magnet paste dialog (Download all)
        in_app_uri = magnet_uri(in_app_hash, f"127.0.0.1:{port}")
        tap_label(adb, "Add torrent", package=package)
        wait_for_ui(
            adb,
            "in-app Add torrent dialog",
            lambda r: contains_text(r, "Magnet link", package=package) and find_clickable(r, "Browse .torrent files", package=package) is not None,
        )
        # Focus the Magnet link EditText and enter the local magnet URI.
        add_root = fresh_ui(adb)
        edit_box = next(
            (n for n in add_root.iter() if n.attrib.get("package") == package and n.attrib.get("class") == "android.widget.EditText"),
            None,
        )
        if edit_box is None:
            raise ScenarioFailure("Add torrent dialog has no EditText for Magnet link")
        tap_bounds(adb, edit_box.attrib["bounds"])
        time.sleep(0.25)
        adb.shell("input", "text", shlex.quote(in_app_uri))
        time.sleep(0.4)
        # Only hide the IME if it covers the dialog button; never send KEYCODE_ESCAPE,
        # which dismisses AlertDialog on Android 17+.
        if find_clickable(fresh_ui(adb), "Download all", package=package, exact=True) is None:
            adb.shell("input", "keyevent", "KEYCODE_BACK")
        wait_for_ui(
            adb,
            "enabled Download all button",
            lambda r: find_clickable(r, "Download all", package=package, exact=True) is not None,
        )
        capture_stage(adb, args.output, stages, "in-app-add-magnet", package)
        tap_label(adb, "Download all", package=package)
        wait_for_file_sha256(adb, f"{GRANT_PATH}/{IN_APP_MAGNET_FILE}", in_app_sha256)
        report["inAppMagnetVerified"] = True

        # 5c. In-app .torrent file picker via DocumentsUI + local HTTP tracker
        tap_label(adb, "Add torrent", package=package)
        tap_label(adb, "Browse .torrent files", package=package)
        pick_torrent_file_from_documentsui(adb, GRANT_FOLDER, PICKED_TORRENT_META)
        # With default showFileSelection=true, confirm Download if the sheet opens.
        pick_deadline = time.monotonic() + 12
        while time.monotonic() < pick_deadline:
            root = fresh_ui(adb)
            dl_btn = find_clickable(root, "Download", package=package, exact=True)
            if dl_btn is not None:
                capture_stage(adb, args.output, stages, "picked-torrent-selection", package)
                tap_bounds(adb, dl_btn.attrib["bounds"])
                break
            if contains_text(root, PICKED_TORRENT_FILE, package=package):
                break
            time.sleep(0.3)
        wait_for_file_sha256(adb, f"{GRANT_PATH}/{PICKED_TORRENT_FILE}", picked_sha256)
        report["pickedTorrentVerified"] = True
        report["trackerRequests"] = len(tracker.requests)
        capture_stage(adb, args.output, stages, "three-torrents-complete", package)

        # 5d. Multi-torrent selection -> batch Archive -> Archived tab -> batch Restore
        long_press_label(adb, IN_APP_MAGNET_FILE, package=package, exact=False)
        wait_for_ui(
            adb,
            "selection bar with Archive",
            lambda r: find_clickable(r, "Archive", package=package, exact=True) is not None,
        )
        tap_label(adb, PICKED_TORRENT_FILE, package=package, exact=False)
        capture_stage(adb, args.output, stages, "multi-select-active", package)
        tap_label(adb, "Archive", package=package)
        wait_for_ui(
            adb,
            "archived torrents hidden from All",
            lambda r: (
                not contains_text(r, IN_APP_MAGNET_FILE, package=package)
                and not contains_text(r, PICKED_TORRENT_FILE, package=package)
            ),
        )
        tap_label(adb, "Archived", package=package)
        wait_for_ui(
            adb,
            "archived torrents visible in Archived tab",
            lambda r: (
                contains_text(r, IN_APP_MAGNET_FILE, package=package)
                and contains_text(r, PICKED_TORRENT_FILE, package=package)
            ),
        )
        capture_stage(adb, args.output, stages, "archived-tab", package)
        long_press_label(adb, IN_APP_MAGNET_FILE, package=package, exact=False)
        wait_for_ui(
            adb,
            "Archived selection bar with Select all and Restore",
            lambda r: find_clickable(r, "Select all", package=package, exact=True) is not None,
        )
        tap_label(adb, "Select all", package=package)
        tap_label(adb, "Restore", package=package)
        tap_label(adb, "All", package=package)
        wait_for_ui(
            adb,
            "restored torrents back in All tab",
            lambda r: (
                contains_text(r, IN_APP_MAGNET_FILE, package=package)
                and contains_text(r, PICKED_TORRENT_FILE, package=package)
            ),
        )
        report["multiSelectArchiveRestore"] = True

        # Speed screen + range switching
        tap_label(adb, "More options", package=package)
        tap_label(adb, "Speed", package=package)
        wait_for_ui(
            adb,
            "Speed screen",
            lambda r: contains_text(r, "Download", package=package) and find_clickable(r, "30s", package=package) is not None,
        )
        tap_label(adb, "30s", package=package)
        tap_label(adb, "2m", package=package)
        capture_stage(adb, args.output, stages, "speed-screen", package)
        tap_label(adb, "Back", package=package)

        # DHT Info screen
        tap_label(adb, "More options", package=package)
        tap_label(adb, "DHT Info", package=package)
        wait_for_ui(
            adb,
            "DHT Info screen",
            lambda r: contains_text(r, "DHT Info", package=package),
        )
        capture_stage(adb, args.output, stages, "dht-screen", package)
        tap_label(adb, "Back", package=package)

        # Settings subpages (Storage, Speed & Limits, Network & Privacy)
        tap_label(adb, "More options", package=package)
        tap_label(adb, "Settings", package=package)
        wait_for_ui(
            adb,
            "Settings screen",
            lambda r: find_clickable(r, "Storage", package=package, exact=False) is not None,
        )
        tap_label(adb, "Storage", package=package, exact=False)
        wait_for_ui(
            adb,
            f"Storage healthy folder {GRANT_FOLDER}",
            lambda r: (
                contains_text(r, GRANT_FOLDER, package=package)
                and not contains_text(r, "Unavailable", package=package)
            ),
        )
        capture_stage(adb, args.output, stages, "settings-storage", package)
        tap_label(adb, "Back", package=package)

        for section in ("Speed & Limits", "Network & Privacy"):
            tap_label(adb, section, package=package, exact=False)
            wait_for_ui(
                adb,
                f"Settings {section}",
                lambda r: find_clickable(r, "Back", package=package) is not None,
            )
            tap_label(adb, "Back", package=package)
        tap_label(adb, "Back", package=package)

        # Logs screen
        tap_label(adb, "More options", package=package)
        tap_label(adb, "Logs", package=package)
        wait_for_ui(
            adb,
            "Logs screen",
            lambda r: contains_text(r, "Logs", package=package),
        )
        capture_stage(adb, args.output, stages, "logs-screen", package)
        tap_label(adb, "Back", package=package)

        if args.profile_capture_mode:
            report["mode"] = "profile-capture"
            return

        # 6. Close host seeder & tracker, force-stop app, relaunch & verify durable resume + SHA-256
        for handle in seeds:
            session.remove_torrent(handle)
        seeds.clear()
        session = None
        gc.collect()
        if tracker is not None:
            report.setdefault("trackerRequests", len(tracker.requests))
            tracker.close()
            tracker = None
        adb.run("reverse", "--remove", f"tcp:{port}", check=False)
        port = None
        if tracker_port is not None:
            adb.run("reverse", "--remove", f"tcp:{tracker_port}", check=False)
            tracker_port = None

        adb.shell("am", "force-stop", package)
        restarted = adb.shell("am", "start", "-W", "-n", activity, timeout=30)
        if "Status: ok" not in restarted.stdout:
            raise ScenarioFailure(f"Cold relaunch failed:\n{restarted.stdout}")
        wait_for_ui(
            adb,
            "restored torrent after force-stop",
            lambda r: contains_text(r, MEDIA_ROOT_NAME, package=package),
        )
        verify_files_sha256(adb, device_content_root, seed_content_root)
        capture_stage(adb, args.output, stages, "cold-reopen-restored", package)

        # 7. Remove torrent with data via detail overflow menu and verify files removed
        tap_label(adb, MEDIA_ROOT_NAME, package=package, exact=False)
        wait_for_ui(
            adb,
            "torrent detail for removal",
            lambda r: find_clickable(r, "More options", package=package) is not None,
        )
        tap_label(adb, "More options", package=package)
        tap_label(adb, "Remove", package=package)
        wait_for_ui(
            adb,
            "Remove torrent dialog",
            lambda r: find_clickable(r, "Delete data", package=package) is not None,
        )
        tap_label(adb, "Delete data", package=package)
        wait_for_ui(
            adb,
            "torrent removed from list",
            lambda r: not contains_text(r, MEDIA_ROOT_NAME, package=package),
        )
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            exists = adb.shell("test", "-e", shlex.quote(device_content_root), check=False)
            if exists.returncode != 0:
                break
            time.sleep(0.3)
        else:
            raise ScenarioFailure(f"Delete data left downloaded directory behind: {device_content_root}")
        capture_stage(adb, args.output, stages, "torrent-deleted", package)

        # 8. Clear all data via Settings -> Advanced -> Clear all data ("Clear" button)
        tap_label(adb, "More options", package=package)
        tap_label(adb, "Settings", package=package)
        scroll_and_tap(adb, "Advanced", package=package, exact=False)
        scroll_and_tap(adb, "Clear", package=package, exact=True)
        wait_for_ui(
            adb,
            "Clear all data confirmation dialog",
            lambda r: contains_text(r, "Clear all data?", package=package),
        )
        tap_label(adb, "Clear all data", package=package)
        root = wait_for_ui(
            adb,
            "Data cleared completion or fresh onboarding",
            lambda r: (
                contains_text(r, "Data cleared", package=package)
                or contains_text(r, "Save and continue", package=package, exact=True)
            ),
            timeout=60,
        )
        capture_stage(adb, args.output, stages, "data-cleared", package)
        if contains_text(root, "Data cleared", package=package):
            tap_label(adb, "Done", package=package)
        report["mode"] = "full-e2e"
    finally:
        if session is not None:
            for handle in seeds:
                session.remove_torrent(handle)
            seeds.clear()
            session = None
            gc.collect()
        if tracker is not None:
            report.setdefault("trackerRequests", len(tracker.requests))
            tracker.close()
            tracker = None
        if port is not None:
            adb.run("reverse", "--remove", f"tcp:{port}", check=False)
        if tracker_port is not None:
            adb.run("reverse", "--remove", f"tcp:{tracker_port}", check=False)
        if not args.profile_capture_mode:
            adb.shell("rm", "-rf", GRANT_PATH, check=False)


def main() -> int:
    args = parse_arguments()
    report: dict = {
        "result": "fail",
        "package": args.package,
        "profileCaptureMode": args.profile_capture_mode,
        "stages": [],
    }
    owned: OwnedHeadlessAvd | None = None
    adb: Adb | None = None
    prior_avd_home = os.environ.get("ANDROID_AVD_HOME")

    try:
        with tempfile.TemporaryDirectory(prefix="jstorrent-core-e2e-") as temp_dir:
            work = Path(temp_dir)
            if args.fresh_avd:
                sdk = android_sdk_root()
                abi = {"arm64": "arm64-v8a", "aarch64": "arm64-v8a", "x86_64": "x86_64"}[platform.machine()]
                avd_home = work / "avds"
                avd_home.mkdir()
                os.environ["ANDROID_AVD_HOME"] = str(avd_home)
                avd_name = "jstorrent-core-" + uuid.uuid4().hex
                subprocess.run(
                    [
                        str(sdk / "cmdline-tools/latest/bin/avdmanager"),
                        "create",
                        "avd",
                        "--name",
                        avd_name,
                        "--package",
                        f"system-images;android-35;google_apis;{abi}",
                        "--path",
                        str(work / "image"),
                        "--device",
                        "pixel_2",
                    ],
                    input="no\n",
                    text=True,
                    capture_output=True,
                    check=True,
                    timeout=60,
                )
                owned = OwnedHeadlessAvd.start(
                    avd_name,
                    sdk / "platform-tools/adb",
                    sdk / "emulator/emulator",
                    work,
                )
                adb = Adb(owned.adb, owned.serial)
            elif args.avd:
                owned = OwnedHeadlessAvd.start(args.avd, args.adb, args.emulator, work)
                adb = Adb(owned.adb, owned.serial)
            else:
                adb = Adb(args.adb, args.serial)

            try:
                run_journey(adb, args, work, report)
                logcat = adb.run("logcat", "-d", timeout=30).stdout
                if args.output is not None:
                    args.output.mkdir(parents=True, exist_ok=True)
                    (args.output / "logcat.txt").write_text(logcat, encoding="utf-8")
                crash_findings = audit_logcat(logcat, args.package)
                report["crashFindings"] = crash_findings
                if crash_findings:
                    raise ScenarioFailure(
                        "Crash/ANR/runtime error detected in logcat:\n" + "\n".join(crash_findings)
                    )
                report["result"] = "pass"
            finally:
                if adb is not None and report["result"] != "pass" and args.output is not None:
                    try:
                        args.output.mkdir(parents=True, exist_ok=True)
                        (args.output / "failure-ui.xml").write_text(
                            ET.tostring(fresh_ui(adb), encoding="unicode"),
                            encoding="utf-8",
                        )
                        adb.capture_screenshot(args.output / "failure.png")
                        (args.output / "logcat.txt").write_text(
                            adb.run("logcat", "-d", timeout=30).stdout,
                            encoding="utf-8",
                        )
                    except Exception as capture_error:
                        report["failureCaptureError"] = str(capture_error)
                if owned is not None:
                    owned.close()
                    owned = None
                    report["ownedEmulatorReaped"] = True
    except Exception as error:
        report["error"] = str(error)
    finally:
        if prior_avd_home is None:
            os.environ.pop("ANDROID_AVD_HOME", None)
        else:
            os.environ["ANDROID_AVD_HOME"] = prior_avd_home
        if args.output is not None:
            args.output.mkdir(parents=True, exist_ok=True)
            (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(json.dumps(report), flush=True)

    return 0 if report["result"] == "pass" else 1


if __name__ == "__main__":
    raise SystemExit(main())
