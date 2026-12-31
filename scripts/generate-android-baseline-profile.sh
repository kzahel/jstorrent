#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
usage() {
    echo "Usage: ${0##*/} [--serial <adb-serial>]"
    echo "Build with :app:assembleBenchmark first. Use an unlocked device with the app in English and shell access to ART profile dumps."
}

serial=""
case "${1:-}" in
    -h|--help) usage; exit 0 ;;
    --serial)
        if [[ $# != 2 || -z "${2:-}" || "$2" == -* ]]; then
            usage >&2
            exit 2
        fi
        serial="$2"
        ;;
    "")
        if (( $# != 0 )); then usage >&2; exit 2; fi
        ;;
    *) usage >&2; exit 2 ;;
esac

source "$repo_root/scripts/dev-env.sh"

python3 - "$repo_root" "$serial" <<'PY'
from collections import defaultdict
import json
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET
import zipfile

root, serial = Path(sys.argv[1]), sys.argv[2]
app = root / "clients/android/app"
apk = app / "build/outputs/apk/benchmark/app-benchmark.apk"
mapping = app / "build/outputs/mapping/benchmark/mapping.txt"
output = app / "src/main/baseline-prof.txt"
package = "org.rstorrent.benchmark"
installer = f"{package}/androidx.profileinstaller.ProfileInstallReceiver"

if not apk.is_file() or not mapping.is_file():
    sys.exit("Build the benchmark APK and its R8 mapping with :app:assembleBenchmark first.")
with mapping.open(encoding="utf-8") as source:
    map_id = next((row.split()[-1] for row in source if row.startswith("# pg_map_id: ")), None)
with zipfile.ZipFile(apk) as archive:
    markers = (json.loads(marker) for marker in re.findall(rb"~~R8(\{[^\x00]+\})", archive.read("classes.dex")))
    if not map_id or not any(marker.get("backend") == "dex" and marker.get("pg-map-id") == map_id
                             for marker in markers):
        sys.exit("The benchmark APK and R8 mapping do not match. Rebuild :app:assembleBenchmark.")
if not serial:
    devices = subprocess.check_output(["adb", "devices"], text=True)
    online = re.findall(r"^([^\s]+)\tdevice$", devices, re.M)
    if len(online) != 1:
        sys.exit("Connect one online adb device or pass --serial.")
    serial, = online


def adb(*args):
    return subprocess.check_output(["adb", "-s", serial, *args], text=True, timeout=120).strip()


def profile_broadcast(action, result_code, *args):
    response = adb("shell", "am", "broadcast", "--include-stopped-packages", "-n", installer,
                   "-a", f"androidx.profileinstaller.action.{action}", *args)
    if f"result={result_code}" not in response:
        raise RuntimeError(f"ProfileInstaller {action} failed: {response}")


def ui_nodes():
    dump = adb("exec-out", "uiautomator", "dump", "/dev/tty")
    _, start, rest = dump.partition("<hierarchy")
    xml, end, _ = rest.partition("</hierarchy>")
    if not start or not end:
        return ET.Element("hierarchy")
    return ET.fromstring(start + xml + end)


def find_node(nodes, label, attribute=None):
    for node in nodes.iter("node"):
        if node.get("package") != package:
            continue
        if attribute is not None and node.get(attribute) != "true":
            continue
        for child in node.iter("node") if attribute else (node,):
            if (child.get("package") == package and child.get("enabled") == "true"
                    and label in (child.get("text"), child.get("content-desc"))):
                return child
    return None


def wait_for(label, attribute=None):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        node = find_node(ui_nodes(), label, attribute)
        if node is not None:
            return node
        time.sleep(0.5)
    raise RuntimeError(f"Could not find {label!r}. Keep the device unlocked and the app in English.")


def tap(node):
    x1, y1, x2, y2 = map(int, re.findall(r"-?\d+", node.attrib["bounds"]))
    adb("shell", "input", "tap", str((x1 + x2) // 2), str((y1 + y2) // 2))


def exercise():
    start = adb("shell", "am", "start", "-W", "-n", f"{package}/org.rstorrent.bootstrap.MainActivity")
    if "Status: ok" not in start:
        raise RuntimeError(f"Benchmark launch failed: {start}")

    # On a fresh install the disclosure defaults to enabling optional statistics.
    # Leave it disabled before saving the first-use choice.
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        nodes = ui_nodes()
        disclosure = find_node(nodes, "Usage statistics")
        confirm = find_node(nodes, "Save and continue")
        if disclosure is not None and confirm is not None:
            def checkbox(nodes):
                boxes = [node for node in nodes.iter("node") if node.get("package") == package
                         and node.get("checkable") == "true"]
                if len(boxes) != 1:
                    raise RuntimeError("Could not identify the usage statistics checkbox.")
                return boxes[0]

            option = checkbox(nodes)
            if option.get("checked") == "true":
                tap(option)
                nodes = ui_nodes()
                if checkbox(nodes).get("checked") != "false":
                    raise RuntimeError("Could not turn off usage statistics.")
            tap(wait_for("Save and continue"))
            break
        if disclosure is None and find_node(nodes, "More options") is not None:
            break
        time.sleep(0.5)
    else:
        raise RuntimeError("Benchmark startup did not reach the primary navigation.")

    for _ in range(3):
        for tab in ("Library", "Torrents"):
            tap(wait_for(tab))
            wait_for(tab, "selected")
        for page in ("Settings", "Logs"):
            tap(wait_for("More options"))
            tap(wait_for(page))
            wait_for("Back")
            wait_for(page)
            adb("shell", "input", "keyevent", "KEYCODE_BACK")
            wait_for("Torrents", "selected")


def source_rules(profile):
    # ART dumps optimized dex descriptors. Translate them with the matching R8
    # mapping before applying the package filter. A residual signature records
    # argument and return type changes made by the optimizer.
    class_row = re.compile(r"^(\S+) -> (\S+):$")
    method_row = re.compile(r"^\s+(?:(\d+:\d+):)?(\S+) ([^ (]+)\(([^)]*)\)(?::\d+(?::\d+)?)? -> (\S+)$")
    signatures = re.compile(r'"id"\s*:\s*"com\.android\.tools\.r8\.residualsignature".*?"signature"\s*:\s*"([^"]+)"')
    prefixes = (
        "Lorg/rstorrent/bootstrap/", "Lorg/rstorrent/session/uniffi/", "Luniffi/rstorrent",
        "Landroidx/compose/", "Landroidx/navigation/",
    )
    primitives = dict(zip(
        ("void", "boolean", "byte", "char", "short", "int", "long", "float", "double"), "VZBCSIJFD"
    ))
    samples = re.findall(r"^([HSP]*)(L[^;\s]+;)(->[^+\s]+)?(?:\+[^\r\n]*)?$", profile, re.M)
    sampled_methods = {dex_class + method for flags, dex_class, method in samples if flags and method}

    def descriptor(name, renamed):
        if name.endswith("[]"):
            return "[" + descriptor(name[:-2], renamed)
        if name in primitives:
            return primitives[name]
        return "L" + renamed.get(name, name).replace(".", "/") + ";"

    rows = mapping.read_text(encoding="utf-8").splitlines()
    renamed = dict(match.groups() for row in rows if (match := class_row.match(row)))
    original = {descriptor(dst, {}): descriptor(src, {}) for src, dst in renamed.items()}
    methods = defaultdict(set)
    signature_by_method = {}
    owner = residual_owner = None
    frames = []
    residual_signature = None

    def record_method():
        if not frames:
            return
        # The outermost frame is last among entries for the same dex line range.
        _, return_type, qualified_name, parameters, residual_name = frames[-1]
        params = parameters.split(",") if parameters else []
        source_method = (residual_owner, residual_name, return_type, qualified_name, parameters)
        if residual_signature:
            signature_by_method[source_method] = residual_signature
        signature = signature_by_method.get(source_method) or (
            "(" + "".join(descriptor(param, renamed) for param in params) + ")"
            + descriptor(return_type, renamed)
        )
        key = f"{residual_owner}->{residual_name}{signature}"
        if key not in sampled_methods:
            return
        for _, return_type, qualified_name, parameters, _ in frames:
            holder, separator, name = qualified_name.rpartition(".")
            source_owner = descriptor(holder, {}) if separator else owner
            params = parameters.split(",") if parameters else []
            signature = "(" + "".join(descriptor(param, {}) for param in params) + ")"
            methods[key].add(f"{source_owner}->{name}{signature}{descriptor(return_type, {})}")

    for row in rows:
        if (match := class_row.match(row)) is not None:
            record_method()
            frames.clear()
            residual_signature = None
            owner, residual_owner = (descriptor(name, {}) for name in match.groups())
        elif (match := method_row.match(row)) is not None:
            line_range, _, _, _, name = match.groups()
            if frames and (line_range is None or (line_range, name) != (frames[-1][0], frames[-1][-1])):
                record_method()
                frames.clear()
                residual_signature = None
            frames.append(match.groups())
        elif frames and (match := signatures.search(row)) is not None and match[1].startswith("("):
            residual_signature = match[1]
    record_method()

    rules = defaultdict(set)
    for flags, dex_class, method in samples:
        if method and flags:
            key = dex_class + method
            candidates = methods.get(key, {key})
        elif not method and not flags:
            candidates = {original.get(dex_class, dex_class)}
        else:
            continue
        for candidate in candidates:
            if candidate.startswith(prefixes):
                rules[candidate].update(flags)

    if not any(rule.startswith("Lorg/rstorrent/bootstrap/") and "->" in rule for rule in rules):
        raise RuntimeError("The ART dump has no app method rules. Check the device and APK/mapping pair.")
    return sorted("".join(flag for flag in "HSP" if flag in flags) + rule for rule, flags in rules.items())


try:
    print(adb("install", "-r", str(apk)), flush=True)
    profile_broadcast("SKIP_FILE", 10, "--es", "EXTRA_SKIP_FILE_OPERATION", "WRITE_SKIP_FILE")
    try:
        adb("shell", "am", "force-stop", package)
        if adb("shell", "cmd", "package", "compile", "--reset", package) != "Success":
            raise RuntimeError("Could not reset the benchmark ART profile.")
        exercise()
        try:
            adb("shell", "killall", "-s", "SIGUSR1", package)
        except subprocess.CalledProcessError:
            # Shell cannot signal the app UID on production devices.
            profile_broadcast("SAVE_PROFILE", 12)
        time.sleep(3)
        dump_path = f"/data/misc/profman/{package}-primary.prof.txt"
        result = adb("shell", "cmd", "package", "dump-profiles", "--dump-classes-and-methods", package)
        if f"Profile saved to '{dump_path}'" not in result:
            raise RuntimeError(f"ART profile dump failed: {result}")
        with tempfile.TemporaryDirectory(prefix="jstorrent-profile-") as temp:
            dump_file = Path(temp) / "profile.txt"
            adb("pull", dump_path, str(dump_file))
            rules = source_rules(dump_file.read_text(encoding="utf-8"))
    finally:
        profile_broadcast("SKIP_FILE", 11, "--es", "EXTRA_SKIP_FILE_OPERATION", "DELETE_SKIP_FILE")

    output.write_text("\n".join(rules) + "\n", encoding="utf-8")
    print(f"Wrote {len(rules)} rules to {output.relative_to(root)}")
except (RuntimeError, subprocess.SubprocessError, OSError) as error:
    sys.exit(str(error))
PY
