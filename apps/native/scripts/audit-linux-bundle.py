#!/usr/bin/env python3
"""Audit a Powermove Linux AppDir (apps/native/packaging/linux/package-linux.sh).

  audit-linux-bundle.py <AppDir> [--dev] [--no-ffmpeg] [--no-rpath] [--json]

The Linux counterpart of audit-native-bundle.py's layout checks. It fails when
the bundle would not start, or would start differently on another machine:

- the executables the app starts by path are missing or not executable
- an ELF file has a runpath outside the bundle (a build-machine path), or
  (unless --no-rpath) none that reaches usr/lib
- a shared library does not resolve with LD_LIBRARY_PATH unset, or an FFmpeg
  library resolves outside the bundle
- WebKitGTK, GTK or GLib is bundled instead of left to the system
- the resources, licences, desktop entry, icons, project type or build-info
  are missing or inconsistent, or the --dev marker does not match

It prints the system libraries the bundle expects from the host.
"""
import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path

APP_ID = "com.trypowermove.Powermove"
REQUIRED = ("powermove-native", "pm-store-helper", "pm-glsl-compiler")
FFMPEG_TOOLS = ("ffmpeg", "ffprobe")
FFMPEG_LIBS = ("libavcodec", "libavformat", "libavutil", "libswscale", "libswresample")
RESOURCES = ("little-victory-deep.wav", "Credits.rtf", "Distortion Waves License.txt",
             "Pierre Icons License.txt")
MIME = "application/vnd.powermove.project"
TOOLS = ("desktop-integration", "doctor")
# The system's, never bundled: WebKitGTK starts its page processes by absolute
# path and GTK loads modules and schemas from the host; a copy in usr/lib
# would be mixed with the host's at run time.
HOST_ONLY = ("libwebkit2gtk-", "libjavascriptcoregtk-", "libgtk-3", "libgdk-3", "libglib-2.0",
             "libgobject-2.0", "libgio-2.0", "libsoup-")


def is_elf(path):
    try:
        with open(path, "rb") as file:
            return file.read(4) == b"\x7fELF"
    except OSError:
        return False


def runpaths(path):
    """RPATH and RUNPATH entries of an ELF file."""
    out = subprocess.run(["readelf", "-d", str(path)], capture_output=True, text=True).stdout
    found = []
    for line in out.splitlines():
        match = re.search(r"\((?:RPATH|RUNPATH)\).*\[(.*)\]", line)
        if match:
            found.extend(entry for entry in match.group(1).split(":") if entry)
    return found


def resolved(path):
    """{soname: path or None} as the loader resolves it with no LD_LIBRARY_PATH."""
    env = {k: v for k, v in os.environ.items() if k != "LD_LIBRARY_PATH"}
    return parse_ldd(subprocess.run(["ldd", str(path)], capture_output=True, text=True, env=env).stdout)


def parse_ldd(out):
    found = {}
    for line in out.splitlines():
        # The path may hold spaces; the load address ends the line.
        match = re.match(r"\s*(\S+) => (not found|.+?)(?: \(0x[0-9a-f]+\))?$", line)
        if match:
            found[match.group(1)] = None if match.group(2) == "not found" else match.group(2)
    return found


def desktop_entry(path):
    values = {}
    for line in path.read_text().splitlines():
        if "=" in line and not line.startswith("#"):
            key, value = line.split("=", 1)
            values[key.strip()] = value.strip()
    return values


def audit(appdir, dev=False, ffmpeg=True, rpath=True):
    """(problems, system libraries) for the AppDir."""
    appdir = Path(appdir).resolve()
    problems = []
    usr, bindir, libdir = appdir / "usr", appdir / "usr/bin", appdir / "usr/lib"

    def need(path, what, executable=False):
        if not path.is_file():
            problems.append(f"{what} is missing: {path.relative_to(appdir)}")
            return False
        if executable and not os.access(path, os.X_OK):
            problems.append(f"{what} is not executable: {path.relative_to(appdir)}")
            return False
        return True

    need(appdir / "AppRun", "entry point", executable=True)
    for name in REQUIRED + (FFMPEG_TOOLS if ffmpeg else ()):
        need(bindir / name, "executable", executable=True)
    for name in TOOLS:
        need(usr / "libexec/powermove" / name, "tool", executable=True)
    for name in RESOURCES:
        need(usr / "Resources" / name, "resource")
    if ffmpeg:
        for name in ("NOTICE.txt", "manifest.json"):
            need(usr / "share/licenses/ffmpeg" / name, "FFmpeg licence file")
        for stem in FFMPEG_LIBS:
            if not list(libdir.glob(f"{stem}.so.*")):
                problems.append(f"FFmpeg library is missing: usr/lib/{stem}.so.N")

    # Development marker: present exactly in a --dev bundle.
    plist = usr / "Info.plist"
    marked = plist.is_file() and "<key>PMRequireProfile</key>" in plist.read_text()
    if dev and not marked:
        problems.append("a development bundle needs usr/Info.plist with PMRequireProfile")
    if not dev and marked:
        problems.append("usr/Info.plist marks this bundle a development build")

    # Loader: runpaths stay inside the bundle, every library resolves.
    system = set()
    elves = sorted(p for d in (bindir, libdir) if d.is_dir() for p in d.iterdir()
                   if p.is_file() and not p.is_symlink() and is_elf(p))
    for elf in elves:
        rel = elf.relative_to(appdir)
        paths = runpaths(elf)
        for entry in paths:
            if not entry.startswith("$ORIGIN"):
                problems.append(f"{rel}: runpath {entry} points outside the bundle")
        libs = resolved(elf)
        bundled = {name for name in libs if (libdir / name).exists()}
        if rpath and bundled and not any(e.startswith("$ORIGIN") for e in paths):
            problems.append(f"{rel}: needs bundled libraries but has no $ORIGIN runpath")
        for name, target in sorted(libs.items()):
            if target is None:
                if rpath or name not in bundled:
                    problems.append(f"{rel}: {name} does not resolve")
                continue
            inside = Path(target).resolve().is_relative_to(appdir)
            if not inside:
                if name in bundled and rpath:
                    problems.append(f"{rel}: {name} is bundled but loads from {target}")
                elif ffmpeg and name.startswith(FFMPEG_LIBS):
                    problems.append(f"{rel}: FFmpeg's {name} loads from {target}, not the bundle")
                elif name not in bundled:
                    system.add(name)

    if libdir.is_dir():
        for lib in sorted(libdir.iterdir()):
            if lib.name.startswith(HOST_ONLY):
                problems.append(f"usr/lib/{lib.name} must come from the system, not the bundle")

    # Desktop integration.
    entries = [appdir / f"{APP_ID}.desktop", usr / "share/applications" / f"{APP_ID}.desktop"]
    for entry in entries:
        if not need(entry, "desktop entry"):
            continue
        values = desktop_entry(entry)
        rel = entry.relative_to(appdir)
        if values.get("Type") != "Application" or not values.get("Name"):
            problems.append(f"{rel}: needs Type=Application and a Name")
        command = values.get("Exec", "").split(" ")[0]
        if not (bindir / command).is_file():
            problems.append(f"{rel}: Exec={command} is not in usr/bin")
        if values.get("Icon") != APP_ID:
            problems.append(f"{rel}: Icon must be {APP_ID}")
        if MIME not in values.get("MimeType", "").split(";"):
            problems.append(f"{rel}: MimeType must include {MIME}")
    if entries[0].is_file() and entries[1].is_file() and entries[0].read_bytes() != entries[1].read_bytes():
        problems.append("the root desktop entry differs from usr/share/applications")
    need(appdir / f"{APP_ID}.png", "AppDir icon")
    if not (appdir / ".DirIcon").exists():
        problems.append(".DirIcon is missing")
    hicolor = usr / "share/icons/hicolor"
    for context, name in (("apps", APP_ID), ("mimetypes", MIME.replace("/", "-"))):
        if not list(hicolor.glob(f"*x*/{context}/{name}.png")):
            problems.append(f"no {context} icon named {name} under usr/share/icons/hicolor")
    for size in ("48x48", "256x256"):
        if not (hicolor / size / "apps" / f"{APP_ID}.png").is_file():
            problems.append(f"app icon size {size} is missing (48 px needs Pillow at packaging time)")
    mime = usr / "share/mime/packages" / f"{APP_ID}.xml"
    if need(mime, "project type") and (MIME not in mime.read_text() or "*.pmv" not in mime.read_text()):
        problems.append("the project type must declare *.pmv as " + MIME)
    metainfo = usr / "share/metainfo" / f"{APP_ID}.metainfo.xml"
    if need(metainfo, "AppStream metainfo") and f"{APP_ID}.desktop" not in metainfo.read_text():
        problems.append("metainfo must launch " + APP_ID + ".desktop")

    info = usr / "share/powermove/build-info"
    if need(info, "build-info"):
        values = dict(line.split("=", 1) for line in info.read_text().splitlines() if "=" in line)
        for key in ("version", "arch", "channel", "glibc_min", "signed"):
            if not values.get(key):
                problems.append(f"build-info has no {key}")
        if values.get("channel") != ("dev" if dev else "local"):
            problems.append("build-info channel does not match the bundle kind")
    return problems, sorted(system)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("appdir")
    parser.add_argument("--dev", action="store_true")
    parser.add_argument("--no-ffmpeg", action="store_true")
    parser.add_argument("--no-rpath", action="store_true")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    if not Path(args.appdir).is_dir():
        sys.exit(f"audit-linux-bundle: {args.appdir} is not a directory")
    problems, system = audit(args.appdir, args.dev, not args.no_ffmpeg, not args.no_rpath)
    if args.json:
        print(json.dumps({"problems": problems, "system_libraries": system}, indent=2))
    else:
        for problem in problems:
            print(f"audit: FAIL {problem}")
        print(f"audit: {len(system)} system libraries expected from the host: {' '.join(system)}")
        print("audit: " + ("failed" if problems else "ok"))
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
