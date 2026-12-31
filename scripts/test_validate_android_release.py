import importlib.util
import io
from pathlib import Path
import struct
import unittest
import zipfile

spec = importlib.util.spec_from_file_location('validate_android', Path(__file__).with_name('validate-android-release.py'))
validator = importlib.util.module_from_spec(spec)
spec.loader.exec_module(validator)


class ArtifactTests(unittest.TestCase):
    manifest = '''<manifest xmlns:android="http://schemas.android.com/apk/res/android"
        package="com.jstorrent.app" android:versionName="0.1.0" android:versionCode="1">
        <uses-sdk android:minSdkVersion="28" android:targetSdkVersion="36"/>
        <application android:debuggable="false">
          <activity-alias android:name="com.jstorrent.app.MainActivity"
              android:targetActivity="org.rstorrent.bootstrap.MainActivity" android:exported="true">
            <intent-filter><action android:name="android.intent.action.MAIN"/>
              <category android:name="android.intent.category.LAUNCHER"/></intent-filter>
          </activity-alias>
        </application></manifest>'''

    def test_rejects_bootstrap_debug_profileable_or_diagnostic_release(self):
        validator.check_manifest(self.manifest, '0.1.0', 1)
        for text in (self.manifest.replace('com.jstorrent.app', 'org.rstorrent.bootstrap'),
                     self.manifest.replace('debuggable="false"', 'debuggable="true"'),
                     self.manifest.replace('</application>', '<profileable android:shell="true"/></application>'),
                     self.manifest.replace('</application>',
                         '<receiver android:name="org.rstorrent.bootstrap.CommandReceiver"/></application>'),
                     self.manifest.replace('versionCode="1"', 'versionCode="2"')):
            with self.assertRaises(AssertionError):
                validator.check_manifest(text, '0.1.0', 1)

    def test_rejects_lost_or_duplicate_launcher(self):
        for text in (self.manifest.replace('com.jstorrent.app.MainActivity', 'org.rstorrent.bootstrap.MainActivity'),
                     self.manifest.replace('android.intent.category.LAUNCHER', 'android.intent.category.DEFAULT'),
                     self.manifest.replace('android:exported="true"', 'android:exported="false"'),
                     self.manifest.replace('</intent-filter>', '</intent-filter><intent-filter><action android:name="android.intent.action.MAIN"/><category android:name="android.intent.category.LAUNCHER"/></intent-filter>')):
            with self.assertRaises(AssertionError):
                validator.check_manifest(text, '0.1.0', 1)

    def test_native_alignment(self):
        elf = bytearray(120)
        elf[:6] = b'\x7fELF\x02\x01'
        struct.pack_into('<Q', elf, 32, 64)
        struct.pack_into('<HH', elf, 54, 56, 1)
        struct.pack_into('<I', elf, 64, 1)
        for alignment in (16384, 65536):
            struct.pack_into('<Q', elf, 112, alignment)
            validator.check_elf(elf, 'fixture')
        for alignment in (0, 4096, 20000):
            struct.pack_into('<Q', elf, 112, alignment)
            with self.assertRaises(AssertionError):
                validator.check_elf(elf, 'fixture')

    @staticmethod
    def native_image(identity=None, symbols=False):
        """ELF64 with one note segment and one section header."""
        note = b'' if identity is None else struct.pack('<III', 4, len(identity), 3) + b'GNU\0' + identity
        elf = bytearray(64 + 56 + 64) + note
        elf[:6] = b'\x7fELF\x02\x01'
        struct.pack_into('<QQ', elf, 32, 64, 120)           # program and section header offsets
        struct.pack_into('<HHHH', elf, 54, 56, 1, 64, 1)    # one of each
        struct.pack_into('<I', elf, 64, 4)                  # PT_NOTE
        struct.pack_into('<Q', elf, 72, 184)
        struct.pack_into('<Q', elf, 96, len(note))
        struct.pack_into('<I', elf, 124, 2 if symbols else 1)
        return elf

    def test_native_symbols_must_belong_to_the_shipped_library(self):
        identity = bytes(range(20))
        library = self.native_image(identity)
        self.assertEqual(validator.build_id(library), identity.hex())
        self.assertIsNone(validator.build_id(self.native_image()))
        validator.check_native_symbols(library, self.native_image(identity, symbols=True), 'fixture')
        for candidate, symbols in ((self.native_image(), self.native_image(symbols=True)),
                                   (library, None),
                                   (library, self.native_image(bytes(20), symbols=True)),
                                   (library, self.native_image(identity))):
            with self.assertRaises(AssertionError):
                validator.check_native_symbols(candidate, symbols, 'fixture')

    def test_resolved_application_labels(self):
        manifest = self.manifest.replace('<application ', '<application android:label="@string/app_name" ')
        badging = "application-label:'JSTorrent'\napplication-label-de:'JSTorrent'\n"
        resources = 'Package \'com.jstorrent.app\':\n0x7f0c003d - string/app_name\n\t(default) - [STR] "JSTorrent"\n'
        validator.check_application_labels(badging, manifest, resources)
        for apk, bundle, names in (
            (badging.replace('JSTorrent', 'RSTorrent Canary'), manifest, resources),
            (badging.replace("application-label-de:'JSTorrent'", "application-label-de:'Canary'"), manifest, resources),
            ('', manifest, resources),
            (badging, manifest.replace('@string/app_name', '@string/canary_name'), resources),
            (badging, manifest, resources.replace('JSTorrent', 'RSTorrent Canary')),
            (badging, manifest, ''),
            (badging, manifest, resources + '\t(de) - [STR] "Canary"\n'),
        ):
            with self.subTest(apk=apk, manifest=bundle, resources=names):
                with self.assertRaises(AssertionError):
                    validator.check_application_labels(apk, bundle, names)

    def test_shipping_languages_stay_in_base_apks_for_offline_picker(self):
        validator.check_language_packaging({'optimizations': {'splitsConfig': {'splitDimension': [
            {'value': 'ABI', 'negate': False}, {'value': 'LANGUAGE', 'negate': True},
        ]}}})
        for dimensions in ([], [{'value': 'LANGUAGE'}], [{'value': 'LANGUAGE', 'negate': False}]):
            with self.subTest(dimensions=dimensions), self.assertRaises(AssertionError):
                validator.check_language_packaging({'optimizations': {'splitsConfig': {'splitDimension': dimensions}}})


class BaselineProfileTests(unittest.TestCase):
    def check_profiles(self, prefix, profile=b'pro\x00010\0data', metadata=b'prm\x00002\0data'):
        contents = io.BytesIO()
        with zipfile.ZipFile(contents, 'w') as archive:
            if profile is not None:
                archive.writestr(prefix + 'baseline.prof', profile)
            if metadata is not None:
                archive.writestr(prefix + 'baseline.profm', metadata)
        with zipfile.ZipFile(contents) as archive:
            validator.check_baseline_profile(archive, prefix)

    def test_profiles_in_apk_and_aab(self):
        for prefix in ('assets/dexopt/', 'BUNDLE-METADATA/com.android.tools.build.profiles/'):
            with self.subTest(prefix=prefix):
                self.check_profiles(prefix)

    def test_missing_profile(self):
        for file in ('profile', 'metadata'):
            with self.subTest(file=file), self.assertRaisesRegex(AssertionError, 'missing baseline profile'):
                self.check_profiles('assets/dexopt/', **{file: None})

    def test_bad_magic(self):
        for file, magic in (('profile', b'prm\0'), ('metadata', b'pro\0')):
            with self.subTest(file=file), self.assertRaisesRegex(AssertionError, 'invalid ART profile header'):
                self.check_profiles('assets/dexopt/', **{file: magic + b'data'})

    def test_empty_profile(self):
        for file, magic in (('profile', b'pro\0'), ('metadata', b'prm\0')):
            for contents, error in ((b'', 'invalid ART profile header'), (magic, 'empty ART profile payload')):
                with self.subTest(file=file, contents=contents), self.assertRaisesRegex(AssertionError, error):
                    self.check_profiles('assets/dexopt/', **{file: contents})


if __name__ == '__main__':
    unittest.main()
