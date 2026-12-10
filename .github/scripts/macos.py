"""Native macOS .app/DMG packaging, including relocatable FFmpeg libraries."""
import os
from pathlib import Path
import plistlib
import shutil
import struct
import subprocess


def run(*args, **kwargs):
    return subprocess.run([str(a) for a in args], check=True, **kwargs)


def copy_tools(destination, frameworks=None, notices=None):
    """Copy Homebrew tools plus non-system Mach-O dependencies; rewrite load paths."""
    frameworks = frameworks or destination.parent / "Frameworks"
    frameworks.mkdir(parents=True, exist_ok=True)
    copied = {}
    origins = {}

    def install(source, target):
        source = source.resolve()
        if source in copied:
            return copied[source]
        if target.name in origins and origins[target.name] != source:
            raise ValueError(f"Conflicting bundled library: {target.name}")
        origins[target.name] = source
        copied[source] = target
        shutil.copy2(source, target)
        target.chmod(0o755)
        # Keep the original signature allocation while editing load commands.
        # Removing it first can leave __LINKEDIT padding that install_name_tool
        # rejects on ARM64. Replace the invalidated signature after all edits.
        load = run("otool", "-l", source, capture_output=True, text=True).stdout
        rpaths = []
        lines = load.splitlines()
        for i, line in enumerate(lines):
            if "cmd LC_RPATH" in line:
                rpaths.append(lines[i + 2].strip().removeprefix("path ").split(" (offset", 1)[0])
        dependencies = run("otool", "-L", source, capture_output=True, text=True).stdout.splitlines()[1:]
        edits = []
        for line in dependencies:
            name = line.strip().split(" (", 1)[0]
            if name.startswith(("/System/", "/usr/lib/")):
                continue
            candidates = [Path(name.replace("@loader_path", str(source.parent)))]
            if name.startswith("@rpath/"):
                tail = name.removeprefix("@rpath/")
                candidates = [Path(p.replace("@loader_path", str(source.parent)).replace("@executable_path", str(source.parent))) / tail for p in rpaths]
                candidates += [source.parent / tail, Path("/opt/homebrew/lib") / tail, Path("/usr/local/lib") / tail]
            dependency = next((p.resolve() for p in candidates if p.is_file()), None)
            if dependency is None:
                raise ValueError(f"Cannot resolve {name} needed by {source}")
            if dependency == source:
                edits.extend(("-id", f"@rpath/{target.name}"))
                continue
            bundled = install(dependency, frameworks / dependency.name)
            relative = Path(os.path.relpath(bundled, target.parent)).as_posix()
            edits.extend(("-change", name, f"@loader_path/{relative}"))
        if edits:
            run("install_name_tool", *edits, target)
        run("codesign", "--force", "--sign", os.environ.get("MACOS_SIGNING_IDENTITY", "-"), target)
        run("codesign", "--verify", "--strict", target)
        return target

    notices = notices or destination.parent / "Resources/licenses/ffmpeg"
    if bundle := os.environ.get("LVX_FFMPEG_DIR"):
        # Pinned static build from fetch_ffmpeg.py (Intel, without Homebrew bottles).
        bundle = Path(bundle)
        for tool in ("ffmpeg", "ffprobe"):
            install(bundle / tool, destination / tool)
        shutil.copytree(bundle / "licenses/ffmpeg", notices, dirs_exist_ok=True)
        return
    for tool in ("ffmpeg", "ffprobe"):
        found = shutil.which(tool)
        if not found:
            raise ValueError(f"Install native {tool} before packaging macOS")
        install(Path(found), destination / tool)
    prefix = Path(run("brew", "--prefix", "ffmpeg", capture_output=True, text=True).stdout.strip())
    notices.mkdir(parents=True, exist_ok=True)
    docs = prefix / "share/doc/ffmpeg"
    if docs.is_dir():
        shutil.copytree(docs, notices, dirs_exist_ok=True)
    for name in ("LICENSE", "COPYING.GPLv2", "COPYING.GPLv3"):
        if (prefix / name).is_file():
            shutil.copy2(prefix / name, notices / name)
    (notices / "BUILD.txt").write_text(run("ffmpeg", "-buildconf", capture_output=True, text=True).stderr, encoding="utf-8")


def info(version):
    return {"CFBundleName": "Liverix", "CFBundleDisplayName": "Liverix", "CFBundleIdentifier": "org.liverix.desktop",
            "CFBundleExecutable": "liverix", "CFBundlePackageType": "APPL", "CFBundleShortVersionString": version.split("-")[0],
            "CFBundleVersion": version.split("-")[0], "LSMinimumSystemVersion": "15.0", "CFBundleIconFile": "liverix.icns", "NSHighResolutionCapable": True,
            "NSLocalNetworkUsageDescription": "Вещание выбранного канала и управление Liverix в локальной сети."}


def desktop(root, assets, version, target):
    run("cargo", "build", "--release", "--locked", "-p", "liverix", "-p", "lvx-webview")
    stage = root / "target/macos-desktop"
    if stage.exists():
        shutil.rmtree(stage)
    app = stage / "Liverix.app"
    binary_dir = app / "Contents/MacOS"
    binary_dir.mkdir(parents=True)
    shutil.copy2(root / "target/release/liverix", binary_dir / "liverix")
    shutil.copy2(root / "target/release/liverix-webview", binary_dir / "liverix-webview")
    with (app / "Contents/Info.plist").open("wb") as output:
        plistlib.dump(info(version), output)
    (app / "Contents/PkgInfo").write_bytes(b"APPL????")
    resources = app / "Contents/Resources"
    resources.mkdir()
    ico = (root / "crates/lvx-gui/assets/app/liverix.ico").read_bytes()
    count = struct.unpack_from("<H", ico, 4)[0]
    for i in range(count):
        entry = 6 + i * 16
        if ico[entry] == 0:
            size, offset = struct.unpack_from("<II", ico, entry + 8)
            png = ico[offset:offset+size]
            chunk = b"ic08" + struct.pack(">I", size + 8) + png
            (resources / "liverix.icns").write_bytes(b"icns" + struct.pack(">I", len(chunk)+8) + chunk)
            break
    import fetch_web_runtime
    runtime = root / "target/debug/runtime"
    fetch_web_runtime.prepare(runtime, "macos", "aarch64" if target.startswith("aarch64") else "x86_64")
    shutil.copytree(runtime / "ruffle", resources / "ruffle")
    licenses = resources / "licenses"
    licenses.mkdir(exist_ok=True)
    gui_assets = root / "crates/lvx-gui/assets"
    for source, name in ((gui_assets / "fonts/OFL-Roboto.txt", "OFL-Roboto.txt"), (gui_assets / "fonts/OFL-RobotoMono.txt", "OFL-RobotoMono.txt"), (gui_assets / "icons/LICENSE", "MaterialSymbols-Apache-2.0.txt")):
        shutil.copy2(source, licenses / name)
    copy_tools(binary_dir)
    # Sign the helper before its outer app bundle.
    identity = os.environ.get("MACOS_SIGNING_IDENTITY", "-")
    run("codesign", "--force", "--sign", identity, binary_dir / "liverix-webview")
    run("codesign", "--force", "--sign", identity, app)
    run("codesign", "--verify", "--deep", "--strict", app)
    return stage


def dmg(stage, output):
    image = stage.parent / "macos-dmg"
    if image.exists():
        shutil.rmtree(image)
    image.mkdir()
    shutil.copytree(stage / "Liverix.app", image / "Liverix.app", symlinks=True)
    (image / "Applications").symlink_to("/Applications")
    run("hdiutil", "create", "-volname", "Liverix", "-srcfolder", image, "-format", "UDZO", "-ov", output)
