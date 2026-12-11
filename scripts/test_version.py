"""Tests for scripts/version.py against a temporary copy of the version files."""

import tempfile
import unittest
from pathlib import Path

import version


FILES = {
    "apps/desktop-tauri/src-tauri/tauri.conf.json": (
        "{\n"
        '  "productName": "CaCrRemote",\n'
        '  "version": "1.2.3",\n'
        '  "bundle": {\n'
        '    "identifier": "com.cacr92.cacrremote"\n'
        "  }\n"
        "}\n"
    ),
    "apps/desktop-tauri/src-tauri/Cargo.toml": (
        '[package]\n'
        'name = "cacrremote-desktop"\n'
        'version = "1.2.3"\n'
        'edition = "2021"\n'
    ),
    "apps/android/gradle.properties": (
        "cacrremoteVersionName=1.2.3\n"
        "cacrremoteVersionCode=42\n"
    ),
    "apps/ios/CaCrRemoteMobile.xcodeproj/project.pbxproj": (
        "/* begin */\n"
        "MARKETING_VERSION = 1.2.3;\n"
        "CURRENT_PROJECT_VERSION = 42;\n"
        "/* end */\n"
    ),
    "apps/harmony/AppScope/app.json5": (
        "{\n"
        '  "app": {\n'
        '    "bundleName": "com.cacr92.cacrremote",\n'
        '    "versionName": "1.2.3",\n'
        '    "versionCode": 42\n'
        "  }\n"
        "}\n"
    ),
}


class VersionTest(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        for name, text in FILES.items():
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")

    def tearDown(self):
        self.directory.cleanup()

    def read(self, name):
        return (self.root / name).read_text(encoding="utf-8")

    def run_main(self, *argv):
        return version.main(list(argv), root=self.root)

    # --- validation -------------------------------------------------------

    def test_validate_version_accepts_release_and_rejects_others(self):
        self.assertTrue(version.validate_version("1.2.3"))
        self.assertTrue(version.validate_version("1.2.3-rc.1", prerelease=True))
        for bad in ("1.2", "v1.2.3", "01.2.3", "1.2.3-rc.1", ""):
            with self.assertRaises(ValueError, msg=bad):
                version.validate_version(bad)

    def test_validate_build_bounds(self):
        version.validate_build("android", "2100000000")
        for component, bad in (("android", "2100000001"), ("ios", "10000"),
                               ("harmony", "2147483648"), ("ios", "0"), ("ios", "12a")):
            with self.assertRaises(ValueError, msg=f"{component} {bad}"):
                version.validate_build(component, bad)

    # --- reading ----------------------------------------------------------

    def test_show_json_reports_every_component(self):
        values = {}
        for component in version.COMPONENTS:
            values[component] = version.Snapshot(self.root).state(component)
        self.assertEqual(values["desktop"], {"version": "1.2.3"})
        self.assertEqual(values["android"], {"version": "1.2.3", "build": "42"})
        snapshot = version.Snapshot(self.root)
        self.assertEqual(
            snapshot.state("client"),
            {"version": "1.2.3", "android_build": "42", "ios_build": "42", "harmony_build": "42"},
        )

    def test_inconsistent_desktop_versions_are_reported(self):
        cargo = self.root / "apps/desktop-tauri/src-tauri/Cargo.toml"
        cargo.write_text(cargo.read_text(encoding="utf-8").replace("1.2.3", "1.2.4"), encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "desktop.version is inconsistent"):
            version.Snapshot(self.root).state("desktop")

    def test_duplicate_json_version_field_is_rejected(self):
        configuration = self.root / "apps/desktop-tauri/src-tauri/tauri.conf.json"
        configuration.write_text(
            '{\n  "version": "1.2.3",\n  "version": "1.2.3"\n}\n', encoding="utf-8"
        )
        with self.assertRaisesRegex(ValueError, "Expected one JSON field"):
            version.Snapshot(self.root).state("desktop")

    # --- writing ----------------------------------------------------------

    def test_set_desktop_synchronizes_the_client_versions(self):
        self.run_main("set", "desktop", "2.0.0")
        self.assertIn('"version": "2.0.0"', self.read("apps/desktop-tauri/src-tauri/tauri.conf.json"))
        self.assertIn('"productName": "CaCrRemote"', self.read("apps/desktop-tauri/src-tauri/tauri.conf.json"))
        self.assertIn('version = "2.0.0"', self.read("apps/desktop-tauri/src-tauri/Cargo.toml"))
        self.assertIn('edition = "2021"', self.read("apps/desktop-tauri/src-tauri/Cargo.toml"))
        self.assertIn("cacrremoteVersionName=2.0.0", self.read("apps/android/gradle.properties"))
        self.assertIn("cacrremoteVersionCode=43", self.read("apps/android/gradle.properties"))
        self.assertEqual(version.Snapshot(self.root).state("desktop"), {"version": "2.0.0"})

    def test_set_client_updates_every_platform_and_bumps_builds(self):
        self.run_main("set", "client", "3.0.0")
        self.assertIn("cacrremoteVersionName=3.0.0", self.read("apps/android/gradle.properties"))
        self.assertIn("cacrremoteVersionCode=43", self.read("apps/android/gradle.properties"))
        self.assertIn("MARKETING_VERSION = 3.0.0;", self.read("apps/ios/CaCrRemoteMobile.xcodeproj/project.pbxproj"))
        self.assertIn("CURRENT_PROJECT_VERSION = 43;", self.read("apps/ios/CaCrRemoteMobile.xcodeproj/project.pbxproj"))
        self.assertIn('"versionName": "3.0.0"', self.read("apps/harmony/AppScope/app.json5"))
        self.assertIn('"versionCode": 43', self.read("apps/harmony/AppScope/app.json5"))
        self.assertEqual(version.Snapshot(self.root).state("client")["version"], "3.0.0")

    def test_set_client_keeps_builds_when_only_the_version_changes(self):
        self.run_main("set", "android", "1.2.3", "--build", "50")
        self.run_main("set", "client", "1.2.3")
        android = version.Snapshot(self.root).state("android")
        self.assertEqual(android, {"version": "1.2.3", "build": "50"})
        ios = version.Snapshot(self.root).state("ios")
        self.assertEqual(ios["build"], "42")

    def test_build_cannot_decrease_or_stay_on_a_version_change(self):
        with self.assertRaisesRegex(ValueError, "cannot decrease"):
            self.run_main("set", "ios", "1.2.4", "--build", "41")
        with self.assertRaisesRegex(ValueError, "requires a higher build"):
            self.run_main("set", "ios", "1.2.4", "--build", "42")

    def test_desktop_version_must_fit_windows_resources(self):
        with self.assertRaisesRegex(ValueError, "65535"):
            self.run_main("set", "desktop", "70000.0.0")
        self.assertIn('"version": "1.2.3"', self.read("apps/desktop-tauri/src-tauri/tauri.conf.json"))

    def test_bump_patch_and_build(self):
        self.run_main("bump", "desktop", "patch")
        self.assertEqual(version.Snapshot(self.root).state("desktop")["version"], "1.2.4")
        self.run_main("bump", "android", "build")
        self.assertEqual(version.Snapshot(self.root).state("android"), {"version": "1.2.4", "build": "44"})

    def test_dry_run_writes_nothing(self):
        self.run_main("set", "desktop", "9.9.9", "--dry-run")
        self.assertIn('"version": "1.2.3"', self.read("apps/desktop-tauri/src-tauri/tauri.conf.json"))


if __name__ == "__main__":
    unittest.main()