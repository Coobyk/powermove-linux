"""Linux AppDir contract: package-linux.sh on stand-in binaries, then the
audit, AppRun and desktop-integration. No app build, FFmpeg or display needed."""
import importlib.util
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

NATIVE = pathlib.Path(__file__).resolve().parents[2]
PACKAGE = NATIVE / "packaging/linux/package-linux.sh"
SPEC = importlib.util.spec_from_file_location("linux_audit", NATIVE / "scripts/audit-linux-bundle.py")
audit = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(audit)
APP_ID = "com.trypowermove.Powermove"


@unittest.skipUnless(sys.platform == "linux" and shutil.which("patchelf"), "Linux with patchelf")
class LinuxBundle(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.root = pathlib.Path(cls.temp.name).resolve()
        build = cls.root / "build dir"  # a space: every path must stay quoted
        build.mkdir()
        # The app stand-in prints its arguments; the helpers are real ELF files.
        native = build / "powermove-native"
        native.write_text('#!/bin/sh\nprintf "%s\\n" "native:$*" "llp:${LD_LIBRARY_PATH:-}"\n')
        native.chmod(0o755)
        for helper in ("pm-store-helper", "pm-glsl-compiler"):
            shutil.copy2(shutil.which("true"), build / helper)
        cls.build = build
        cls.appdir = cls.package("--dir", cls.root / "out dir" / "Powermove")

    @classmethod
    def tearDownClass(cls):
        cls.temp.cleanup()

    @classmethod
    def package(cls, *args, check=True):
        result = subprocess.run(
            [PACKAGE, "--native", cls.build / "powermove-native", "--no-ffmpeg", "--version", "9.8.7", *args],
            capture_output=True, text=True)
        if check and result.returncode:
            raise AssertionError(result.stderr)
        return pathlib.Path(args[1]) if check else result

    def copy(self):
        target = pathlib.Path(tempfile.mkdtemp(dir=self.root)) / "Powermove"
        shutil.copytree(self.appdir, target, symlinks=True)
        return target

    def problems(self, appdir, **kwargs):
        return audit.audit(appdir, ffmpeg=False, **kwargs)[0]

    def test_bundle_passes_its_audit(self):
        self.assertEqual(self.problems(self.appdir), [])

    def test_ldd_paths_with_spaces(self):
        libs = audit.parse_ldd(
            "\tlinux-vdso.so.1 (0x00007ffd)\n"
            "\tlibavcodec.so.63 => /tmp/pm reloc/usr/lib/libavcodec.so.63 (0x00007f1e)\n"
            "\tlibgone.so.1 => not found\n"
            "\t/lib64/ld-linux-x86-64.so.2 (0x00007f1f)\n")
        self.assertEqual(libs, {"libavcodec.so.63": "/tmp/pm reloc/usr/lib/libavcodec.so.63", "libgone.so.1": None})

    def test_layout_and_metadata(self):
        a = self.appdir
        for path in ("AppRun", f"{APP_ID}.desktop", f"{APP_ID}.png", ".DirIcon",
                     "usr/bin/pm-store-helper", "usr/Resources/Credits.rtf",
                     "usr/libexec/powermove/doctor",
                     f"usr/share/mime/packages/{APP_ID}.xml",
                     f"usr/share/icons/hicolor/256x256/apps/{APP_ID}.png",
                     "usr/share/icons/hicolor/256x256/mimetypes/application-vnd.powermove.project.png"):
            self.assertTrue((a / path).exists(), path)
        self.assertFalse((a / "usr/Info.plist").exists())
        info = (a / "usr/share/powermove/build-info").read_text()
        self.assertIn("version=9.8.7\n", info)
        self.assertIn("channel=local\n", info)
        self.assertIn("signed=no\n", info)
        self.assertIn("webview=none\n", info)
        self.assertEqual(audit.runpaths(a / "usr/bin/pm-store-helper"), ["$ORIGIN/../lib"])

    def test_apprun_passes_arguments_and_leaves_the_library_path_alone(self):
        link = self.root / "powermove-link"
        if not link.is_symlink():
            link.symlink_to(self.appdir / "AppRun")
        env = {k: v for k, v in os.environ.items() if k != "LD_LIBRARY_PATH"}
        out = subprocess.run([link, "--smoke", "a b"], capture_output=True, text=True, env=env, check=True)
        self.assertEqual(out.stdout.splitlines(), ["native:--smoke a b", "llp:"])
        out = subprocess.run([self.appdir / "AppRun", "--pm-cli"], capture_output=True, text=True)
        self.assertEqual(out.returncode, 1)

    def test_dev_bundle_is_marked_and_audited_as_one(self):
        dev = self.package("--dir", self.root / "dev" / "Powermove", "--dev")
        self.assertIn("PMRequireProfile", (dev / "usr/Info.plist").read_text())
        self.assertEqual(self.problems(dev, dev=True), [])
        self.assertTrue(any("development" in p for p in self.problems(dev)))
        self.assertTrue(any("development" in p for p in self.problems(self.appdir, dev=True)))

    def test_missing_helper_refuses_to_package(self):
        hidden = self.build / "pm-glsl-compiler.away"
        (self.build / "pm-glsl-compiler").rename(hidden)
        try:
            result = self.package("--dir", self.root / "none" / "Powermove", check=False)
        finally:
            hidden.rename(self.build / "pm-glsl-compiler")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("pm-glsl-compiler is missing", result.stderr)

    def test_audit_catches_a_broken_bundle(self):
        a = self.copy()
        (a / "usr/bin/pm-store-helper").unlink()
        subprocess.run(["patchelf", "--set-rpath", "/home/builder/lib", a / "usr/bin/pm-glsl-compiler"], check=True)
        (a / f"{APP_ID}.desktop").write_text("[Desktop Entry]\nType=Application\nName=P\nExec=other %f\nIcon=x\n")
        (a / "usr/Resources/Credits.rtf").unlink()
        (a / "usr/lib").mkdir(exist_ok=True)
        (a / "usr/lib/libwebkit2gtk-4.1.so.0").write_bytes(b"")
        text = "\n".join(self.problems(a))
        for expected in ("usr/bin/pm-store-helper", "runpath /home/builder/lib points outside",
                         "Exec=other is not in usr/bin", f"Icon must be {APP_ID}",
                         "MimeType must include", "libwebkit2gtk-4.1.so.0 must come from the system", "Credits.rtf", "root desktop entry differs"):
            self.assertIn(expected, text)

    def test_archive_and_checksums(self):
        out = self.root / "dist"
        name = "powermove-9.8.7-linux-x86_64.tar.gz"
        env = dict(os.environ, SOURCE_DATE_EPOCH="1700000000")
        digests = []
        for _ in range(2):  # reproducible for a fixed SOURCE_DATE_EPOCH
            result = subprocess.run(
                [PACKAGE, "--native", self.build / "powermove-native", "--no-ffmpeg", "--version", "9.8.7",
                 "--arch", "x86_64", "--out", out], capture_output=True, text=True, env=env)
            self.assertEqual(result.returncode, 0, result.stderr)
            digests.append((out / name).read_bytes())
        self.assertEqual(digests[0], digests[1])
        sums = (out / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(sums), 1)
        self.assertTrue(sums[0].endswith("  " + name))
        subprocess.run(["sha256sum", "-c", "SHA256SUMS"], cwd=out, check=True, capture_output=True)
        listing = subprocess.run(["tar", "-tzf", out / name], capture_output=True, text=True, check=True).stdout
        self.assertIn("powermove-9.8.7-linux-x86_64/AppRun\n", listing)

    def test_appimage_needs_its_tool_and_a_release_bundle(self):
        env_path = os.environ["PATH"]
        os.environ["PATH"] = "/usr/bin:/bin"
        os.environ.pop("APPIMAGETOOL", None)
        try:
            if shutil.which("appimagetool"):
                self.skipTest("appimagetool is installed system-wide")
            result = self.package("--out", self.root / "ai", "--appimage", check=False)
        finally:
            os.environ["PATH"] = env_path
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("needs appimagetool", result.stderr)

    def test_desktop_integration_installs_and_removes(self):
        data, bindir = self.root / "data home", self.root / "bin home"
        tool = self.appdir / "usr/libexec/powermove/desktop-integration"
        env = {k: v for k, v in os.environ.items() if k != "APPIMAGE"}
        args = ["--data-dir", data, "--bin-dir", bindir]
        subprocess.run([tool, "install", *args], check=True, capture_output=True, env=env)
        entry = (data / "applications" / f"{APP_ID}.desktop").read_text()
        launcher = str(self.appdir / "AppRun")
        self.assertIn(f'Exec="{launcher}" %f\n', entry)
        self.assertIn(f"TryExec={launcher}\n", entry)
        self.assertTrue((data / "mime/packages" / f"{APP_ID}.xml").is_file())
        self.assertTrue((data / "icons/hicolor/128x128/apps" / f"{APP_ID}.png").is_file())
        self.assertEqual(os.readlink(bindir / "powermove"), launcher)
        subprocess.run([tool, "uninstall", *args], check=True, capture_output=True, env=env)
        self.assertFalse((data / "applications" / f"{APP_ID}.desktop").exists())
        self.assertFalse((data / "icons/hicolor/128x128/apps" / f"{APP_ID}.png").exists())
        self.assertFalse((bindir / "powermove").is_symlink())
        # Someone else's `powermove` command is never replaced or removed.
        bindir.mkdir(exist_ok=True)
        (bindir / "powermove").write_text("mine")
        subprocess.run([tool, "install", *args], check=True, capture_output=True, env=env)
        subprocess.run([tool, "uninstall", *args], check=True, capture_output=True, env=env)
        self.assertEqual((bindir / "powermove").read_text(), "mine")


if __name__ == "__main__":
    unittest.main()
