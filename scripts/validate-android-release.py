#!/usr/bin/env python3
"""Check signed Android outputs before making them downloadable."""
import argparse
import base64
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import struct
import subprocess
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('release_android', ROOT / 'scripts/release-android.py')
release = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release)
NOTICE_SPEC = importlib.util.spec_from_file_location('android_notices', ROOT / 'scripts/inspect-android-notices.py')
notices = importlib.util.module_from_spec(NOTICE_SPEC)
NOTICE_SPEC.loader.exec_module(notices)
ANDROID = '{http://schemas.android.com/apk/res/android}'


def run(*args):
    return subprocess.check_output(list(map(str, args)), text=True, stderr=subprocess.STDOUT)


def check_manifest(text, version, code):
    root = ET.fromstring(text)
    assert root.get('package') == 'com.jstorrent.app', 'Wrong package'
    assert root.get(ANDROID + 'versionName') == version, 'Wrong versionName'
    assert root.get(ANDROID + 'versionCode') == str(code), 'Wrong versionCode'
    sdk = root.find('uses-sdk')
    assert sdk.get(ANDROID + 'targetSdkVersion') == '36', 'Wrong target SDK'
    assert sdk.get(ANDROID + 'minSdkVersion') == '28', 'Wrong minimum SDK'
    app = root.find('application')
    assert app.get(ANDROID + 'debuggable', 'false') == 'false', 'Debuggable release'
    assert app.find('profileable') is None, 'Profileable release'
    launchers = []
    for component in app:
        for intent in component.findall('intent-filter'):
            actions = {item.get(ANDROID + 'name') for item in intent.findall('action')}
            categories = {item.get(ANDROID + 'name') for item in intent.findall('category')}
            if 'android.intent.action.MAIN' in actions and 'android.intent.category.LAUNCHER' in categories:
                launchers.append(component)
    assert len(launchers) == 1, 'Release must have exactly one launcher'
    launcher = launchers[0]
    assert launcher.tag == 'activity-alias', 'Legacy launcher must be an alias'
    assert launcher.get(ANDROID + 'name') == 'com.jstorrent.app.MainActivity', 'Lost legacy launcher component'
    assert launcher.get(ANDROID + 'targetActivity') == 'org.rstorrent.bootstrap.MainActivity', 'Wrong launcher owner'
    assert launcher.get(ANDROID + 'exported') == 'true', 'Launcher must be exported'
    for item in app.iter():
        name = item.get(ANDROID + 'name', '')
        assert not name.endswith(('CommandReceiver', 'ProductTestReceiver')), 'Diagnostic receiver in release'


def check_baseline_profile(archive, prefix):
    """Validate the ART headers in an open APK or AAB ZIP archive."""
    for name, magic in (('baseline.prof', b'pro\0'), ('baseline.profm', b'prm\0')):
        path = prefix + name
        assert path in archive.namelist(), f'{path}: missing baseline profile asset'
        with archive.open(path) as profile:
            assert profile.read(len(magic)) == magic, f'{path}: invalid ART profile header'
            assert profile.read(1), f'{path}: empty ART profile payload'


def check_application_labels(apk_badging, bundle_manifest, bundle_resources):
    labels = re.findall(r"^application-label(?:-[^:]+)?:'(.*)'$", apk_badging, re.M)
    assert labels and all(label == 'JSTorrent' for label in labels), 'Wrong resolved APK application label'
    app = ET.fromstring(bundle_manifest).find('application')
    assert app.get(ANDROID + 'label') == '@string/app_name', 'Wrong AAB application label resource'
    assert re.search(r'^0x[0-9a-fA-F]+ - string/app_name$', bundle_resources, re.M), 'Missing AAB app_name resource'
    values = re.findall(r'^\s*\([^\n]*\) - \[STR\] "(.*)"$', bundle_resources, re.M)
    assert values and all(value == 'JSTorrent' for value in values), 'Wrong resolved AAB application label'


def check_elf(data, name):
    assert data[:6] == b'\x7fELF\x02\x01', f'{name}: expected little-endian ELF64'
    offset = struct.unpack_from('<Q', data, 32)[0]
    size, count = struct.unpack_from('<HH', data, 54)
    loads = 0
    for index in range(count):
        header = offset + index * size
        if struct.unpack_from('<I', data, header)[0] == 1:
            loads += 1
            alignment = struct.unpack_from('<Q', data, header + 48)[0]
            assert alignment >= 16384 and alignment & (alignment - 1) == 0, f'{name}: not 16 KiB aligned'
    assert loads, f'{name}: missing load segments'


SYMBOLS = 'BUNDLE-METADATA/com.android.tools.build.debugsymbols/{abi}/librstorrent_android.so.sym'


def build_id(data):
    """The GNU build ID of an ELF64 image as hex, or None."""
    offset = struct.unpack_from('<Q', data, 32)[0]
    size, count = struct.unpack_from('<HH', data, 54)
    for index in range(count):
        header = offset + index * size
        if struct.unpack_from('<I', data, header)[0] != 4:  # PT_NOTE
            continue
        note, length = struct.unpack_from('<QQ', data, header + 8)[0], struct.unpack_from('<Q', data, header + 32)[0]
        end = min(note + length, len(data))
        while note + 12 <= end:
            name_size, value_size, kind = struct.unpack_from('<III', data, note)
            name = note + 12
            value = name + (name_size + 3 & ~3)
            if kind == 3 and bytes(data[name:name + name_size]) == b'GNU\0':  # NT_GNU_BUILD_ID
                return bytes(data[value:value + value_size]).hex() or None
            note = value + (value_size + 3 & ~3)
    return None


def has_symbol_table(data):
    offset = struct.unpack_from('<Q', data, 40)[0]
    size, count = struct.unpack_from('<HH', data, 58)
    return any(struct.unpack_from('<I', data, offset + index * size + 4)[0] == 2  # SHT_SYMTAB
               for index in range(count))


def check_native_symbols(library, symbols, name):
    """Play can name the frames of a native crash only from a symbol file
    that belongs to exactly this library."""
    identity = build_id(library)
    assert identity, f'{name}: Rust library has no GNU build ID'
    assert symbols is not None, f'{name}: bundle carries no native symbol file'
    assert build_id(symbols) == identity, f'{name}: symbol file is for a different build'
    assert has_symbol_table(symbols), f'{name}: symbol file has no symbol table'


def check_language_packaging(config):
    dimensions = config.get('optimizations', {}).get('splitsConfig', {}).get('splitDimension', [])
    languages = [item for item in dimensions if item.get('value') == 'LANGUAGE']
    assert len(languages) == 1 and languages[0].get('negate') is True, \
        'In-app language selection requires shipping catalogs in every base APK'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bundletool', type=Path, required=True)
    args = parser.parse_args()
    assert hashlib.sha256(args.bundletool.read_bytes()).hexdigest() == 'a099cfa1543f55593bc2ed16a70a7c67fe54b1747bb7301f37fdfd6d91028e29', 'Unexpected bundletool checksum'
    sdk = Path(os.environ.get('ANDROID_HOME') or os.environ['ANDROID_SDK_ROOT'])
    tools = sdk / 'build-tools/35.0.0'
    apk = ROOT / 'clients/android/app/build/outputs/apk/release/app-release.apk'
    aab = ROOT / 'clients/android/app/build/outputs/bundle/release/app-release.aab'
    version, code = release.read_version((ROOT / release.GRADLE).read_text())
    cert = (ROOT / 'clients/android/upload-certificate.pem').read_text()
    cert = base64.b64decode(''.join(cert.splitlines()[1:-1]))
    fingerprint = hashlib.sha256(cert).hexdigest()
    signatures = run(tools / 'apksigner', 'verify', '--verbose', '--print-certs', apk)
    assert f'Signer #1 certificate SHA-256 digest: {fingerprint}' in signatures, 'Unexpected APK signer'
    result = run('jarsigner', '-verify', aab)
    assert 'jar verified.' in result, 'AAB signature verification failed'
    result = run('keytool', '-printcert', '-jarfile', aab)
    assert fingerprint.upper() in result.replace(':', ''), 'Unexpected AAB signer'
    run(tools / 'zipalign', '-c', '-P', '16', '4', apk)
    apk_manifest = run(sdk / 'cmdline-tools/latest/bin/apkanalyzer', 'manifest', 'print', apk)
    aab_manifest = run('java', '-jar', args.bundletool, 'dump', 'manifest', f'--bundle={aab}')
    check_manifest(apk_manifest, version, code)
    check_manifest(aab_manifest, version, code)
    badging = run(tools / 'aapt2', 'dump', 'badging', apk)
    app_name = run('java', '-jar', args.bundletool, 'dump', 'resources', f'--bundle={aab}', '--resource=string/app_name', '--values')
    check_application_labels(badging, aab_manifest, app_name)
    config = run('java', '-jar', args.bundletool, 'dump', 'config', f'--bundle={aab}')
    check_language_packaging(json.loads(config))
    assert 'PAGE_ALIGNMENT_16K' in config, 'AAB must request 16 KiB ZIP alignment'
    run('java', '-jar', args.bundletool, 'validate', f'--bundle={aab}')
    native = []
    for archive, prefix, profile_prefix in (
        (apk, 'lib/', 'assets/dexopt/'),
        # AGP writes the AAB profiles as metadata for bundletool and Play.
        (aab, 'base/lib/', 'BUNDLE-METADATA/com.android.tools.build.profiles/'),
    ):
        notices.inspect(archive, 'release')
        with zipfile.ZipFile(archive) as z:
            check_baseline_profile(z, profile_prefix)
            libs = {n[len(prefix):]: z.read(n) for n in z.namelist() if n.startswith(prefix) and n.endswith('.so')}
            assert {n.split('/')[0] for n in libs} == {'arm64-v8a', 'x86_64'}, 'Unexpected packaged ABIs'
            for abi in ('arm64-v8a', 'x86_64'):
                assert f'{abi}/librstorrent_android.so' in libs, 'Missing Rust library'
            for name, data in libs.items():
                check_elf(data, name)
            native.append(libs)
    assert native[0] == native[1], 'APK and AAB native libraries differ'
    with zipfile.ZipFile(aab) as z:
        names = set(z.namelist())
        for abi in ('arm64-v8a', 'x86_64'):
            path = SYMBOLS.format(abi=abi)
            check_native_symbols(native[1][f'{abi}/librstorrent_android.so'],
                                 z.read(path) if path in names else None, abi)
    print(f'Validated {version} ({code}): signed APK/AAB, JSTorrent manifest, ART baseline profiles, both ABIs, 16 KiB ELF/ZIP alignment, matching native symbols')


if __name__ == '__main__':
    main()
