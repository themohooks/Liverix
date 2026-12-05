"""Package already smoke-tested release binaries without recompiling Rust."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

import release

INPUT = release.ROOT / "target/build-input"
DEB_ARCH = {"x86_64": "amd64", "x86": "i386", "aarch64": "arm64"}
RPM_ARCH = {"x86_64": "x86_64", "x86": "i686", "aarch64": "aarch64"}
APPIMAGE_ARCH = {"x86_64": "x86_64", "x86": "i386", "aarch64": "aarch64"}
MULTIARCH = {"x86_64": "x86_64-linux-gnu", "x86": "i386-linux-gnu", "aarch64": "aarch64-linux-gnu"}
# Slint/winit loads these at runtime, so an ELF dependency scan alone misses them.
RUNTIME_LIBRARIES = ("libfontconfig.so.1", "libxkbcommon.so.0", "libxkbcommon-x11.so.0",
                     "libwayland-client.so.0", "libwayland-cursor.so.0", "libwayland-egl.so.1")
DESKTOP = """[Desktop Entry]
Type=Application
Name=Liverix
Comment=TV playout and broadcast automation
Exec=liverix
Icon=liverix
Terminal=false
Categories=AudioVideo;Video;
"""


def write(path, contents, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(contents, encoding="utf-8", newline="\n")
    path.chmod(mode)


def run(*args, **kwargs):
    try:
        return subprocess.run([str(arg) for arg in args], check=True, **kwargs)
    except subprocess.CalledProcessError as error:
        # Commands such as dpkg-shlibdeps capture output for parsing. Keep
        # their diagnostics visible in CI when dependency discovery fails.
        for output in (error.stdout, error.stderr):
            if output:
                print(output.decode(errors="replace") if isinstance(output, bytes) else output, file=sys.stderr)
        raise


def unpack(archive, destination):
    with tarfile.open(archive) as package:
        package.extractall(destination, filter="data")
    stage, = destination.iterdir()
    # OS package managers own removal; do not ship the per-user uninstaller.
    (stage / "uninstall").unlink(missing_ok=True)
    return stage


def installed_tree(stage, root):
    shutil.copytree(stage, root / "opt/liverix")
    write(root / "usr/bin/liverix", '#!/bin/sh\nexec /opt/liverix/liverix "$@"\n', 0o755)
    write(root / "usr/share/applications/liverix.desktop", DESKTOP)
    icon = root / "usr/share/icons/hicolor/scalable/apps/liverix.svg"
    icon.parent.mkdir(parents=True)
    shutil.copy2(stage / "liverix.svg", icon)


def deb(stage, destination, version, arch, temporary):
    root = temporary / "deb"
    installed_tree(stage, root)
    # Let dpkg derive versioned ELF dependencies, then include dlopen libraries.
    write(temporary / "debian/control", "Source: liverix\n\nPackage: liverix\nArchitecture: any\nDescription: TV playout\n")
    binaries = [stage / "liverix", *(stage / tool for tool in ("ffmpeg", "ffprobe", "liverix-webview") if (stage / tool).exists())]
    dependencies = run("dpkg-shlibdeps", "-O", *(f"-e{binary}" for binary in binaries),
                       cwd=temporary, capture_output=True, text=True).stdout.strip().removeprefix("shlibs:Depends=")
    dependencies += ", libfontconfig1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-cursor0, libwayland-egl1, libgl1, libgtk-3-0, libwebkit2gtk-4.1-0"
    write(root / "DEBIAN/control", f"""Package: liverix
Version: {version.replace('-', '~', 1)}
Section: video
Priority: optional
Architecture: {DEB_ARCH[arch]}
Maintainer: Liverix contributors
Depends: {dependencies}
Description: TV playout and broadcast automation
""")
    run("dpkg-deb", "--root-owner-group", "--build", root, destination)
    run("dpkg-deb", "--info", destination)
    extracted = temporary / "deb-check"
    run("dpkg-deb", "--extract", destination, extracted)
    release.smoke(extracted / "opt/liverix/liverix", version)


def rpm(stage, destination, version, arch, temporary):
    root = temporary / "rpm-root"
    installed_tree(stage, root)
    top = temporary / "rpmbuild"
    top.mkdir()
    spec = temporary / "liverix.spec"
    library_suffix = "" if arch == "x86" else "()(64bit)"
    dependencies = ", ".join(library + library_suffix for library in (*RUNTIME_LIBRARIES, "libGL.so.1", "libgtk-3.so.0", "libwebkit2gtk-4.1.so.0"))
    write(spec, f"""%global __os_install_post %{{nil}}
%global _build_id_links none
Name: liverix
Version: {version.replace('-', '~', 1)}
Release: 1
Summary: TV playout and broadcast automation
License: MIT
Requires: {dependencies}

%description
Liverix desktop application and CLI.

%prep
%build
%install
mkdir -p %{{buildroot}}
cp -a "{root}/." %{{buildroot}}/

%files
/opt/liverix
/usr/bin/liverix
/usr/share/applications/liverix.desktop
/usr/share/icons/hicolor/scalable/apps/liverix.svg
""")
    run("rpmbuild", "-bb", "--define", f"_topdir {top}", "--target", RPM_ARCH[arch], spec)
    package, = (top / "RPMS").rglob("*.rpm")
    shutil.copy2(package, destination)
    run("rpm", "-qp", "--info", destination)
    # Inspect the packaged payload and run the packaged binary without installing it.
    extracted = temporary / "rpm-check"
    extracted.mkdir()
    with tempfile.TemporaryFile() as payload:
        run("rpm2cpio", destination, stdout=payload)
        payload.seek(0)
        run("cpio", "-id", "--quiet", cwd=extracted, stdin=payload)
    release.smoke(extracted / "opt/liverix/liverix", version)


def linuxdeploy(arch, temporary):
    # Verify the bytes against GitHub's digest for the selected upstream asset.
    request = urllib.request.Request("https://api.github.com/repos/linuxdeploy/linuxdeploy/releases/tags/continuous",
                                     headers={"User-Agent": "Liverix-build", **(
                                         {"Authorization": f"Bearer {os.environ['GH_TOKEN']}"} if os.environ.get("GH_TOKEN") else {})})
    with urllib.request.urlopen(request, timeout=120) as response:
        metadata = json.load(response)
    name = f"linuxdeploy-{APPIMAGE_ARCH[arch]}.AppImage"
    asset, = (asset for asset in metadata["assets"] if asset["name"] == name)
    digest = asset.get("digest", "")
    if not digest.startswith("sha256:"):
        raise ValueError(f"Missing upstream SHA256 digest for {name}")
    path = temporary / name
    with urllib.request.urlopen(asset["browser_download_url"], timeout=120) as response, path.open("wb") as output:
        shutil.copyfileobj(response, output)
    with path.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != digest.removeprefix("sha256:"):
            raise ValueError(f"linuxdeploy checksum mismatch: {name}")
    path.chmod(0o755)
    return path


def appimage(stage, destination, version, arch, temporary):
    root = temporary / "Liverix.AppDir"
    shutil.copytree(stage, root / "usr/bin")
    desktop = temporary / "liverix.desktop"
    write(desktop, DESKTOP)
    run("desktop-file-validate", desktop)
    tool = linuxdeploy(arch, temporary)
    environment = dict(os.environ, APPIMAGE_EXTRACT_AND_RUN="1", ARCH=APPIMAGE_ARCH[arch],
                       LDAI_OUTPUT=str(destination), LINUXDEPLOY_OUTPUT_VERSION=version)
    libraries = [argument for library in RUNTIME_LIBRARIES for argument in (
        "--library", str(Path("/usr/lib") / MULTIARCH[arch] / library))]
    run(tool, "--appdir", root, "--executable", root / "usr/bin/liverix",
        "--desktop-file", desktop, "--icon-file", stage / "liverix.svg", *libraries, "--output", "appimage",
        cwd=temporary, env=environment)
    # Check CLI inside the actual AppImage, without requiring FUSE on the runner.
    run(destination, "--appimage-extract", cwd=temporary)
    extracted = temporary / "squashfs-root"
    output = run(extracted / "AppRun", "--version", env=environment, capture_output=True, text=True).stdout.strip()
    if output != f"liverix {version}":
        raise ValueError(f"Unexpected AppImage CLI version: {output}")


def aur(stage, destination, version, arch, temporary):
    root = temporary / "aur"
    root.mkdir()
    # A self-contained source package works for manual Actions builds as well as releases.
    payload = root / "liverix-payload.tar.gz"
    release.archive(stage, payload)
    with payload.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    aur_arch = RPM_ARCH[arch]
    pkgver = version.replace("-", "_")
    dependencies = ["glibc", "gcc-libs", "fontconfig", "libxkbcommon", "libxkbcommon-x11", "wayland", "libglvnd", "openssl", "dbus", "gtk3", "webkit2gtk-4.1"]
    write(root / "liverix.desktop", DESKTOP)
    desktop_digest = hashlib.sha256(DESKTOP.encode()).hexdigest()
    write(root / "PKGBUILD", f"""pkgname=liverix-bin
pkgver={pkgver}
pkgrel=1
pkgdesc='TV playout and broadcast automation'
arch=('{aur_arch}')
license=('MIT')
depends=({' '.join(repr(name) for name in dependencies)})
provides=('liverix')
conflicts=('liverix')
options=('!strip')
source=('liverix-payload.tar.gz' 'liverix.desktop')
sha256sums=('{digest}' '{desktop_digest}')

package() {{
    install -dm755 "$pkgdir/opt/liverix" "$pkgdir/usr/bin"
    cp -a "$srcdir/liverix-payload/." "$pkgdir/opt/liverix/"
    printf '#!/bin/sh\\nexec /opt/liverix/liverix "$@"\\n' > "$pkgdir/usr/bin/liverix"
    chmod 755 "$pkgdir/usr/bin/liverix"
    install -Dm644 "$srcdir/liverix.desktop" "$pkgdir/usr/share/applications/liverix.desktop"
    install -Dm644 "$pkgdir/opt/liverix/liverix.svg" "$pkgdir/usr/share/icons/hicolor/scalable/apps/liverix.svg"
}}
""")
    write(root / ".SRCINFO", f"""pkgbase = liverix-bin
\tpkgdesc = TV playout and broadcast automation
\tpkgver = {pkgver}
\tpkgrel = 1
\tarch = {aur_arch}
\tlicense = MIT
""" + "".join(f"\tdepends = {name}\n" for name in dependencies) + f"""\tprovides = liverix
\tconflicts = liverix
\toptions = !strip
\tsource = liverix-payload.tar.gz
\tsource = liverix.desktop
\tsha256sums = {digest}
\tsha256sums = {desktop_digest}

pkgname = liverix-bin
""")
    release.archive(root, destination)


def package(input_directory=None, output_directory=None):
    input_directory = Path(input_directory) if input_directory is not None else INPUT
    output_directory = Path(output_directory) if output_directory is not None else release.ASSETS
    target = os.environ["RELEASE_TARGET"]
    fmt = os.environ["PACKAGE_FORMAT"]
    system, arch = release.TARGETS[target]
    version = release.version()
    prefix = f"liverix-{version}"
    output_directory.mkdir(parents=True, exist_ok=True)
    if any(output_directory.iterdir()):
        raise ValueError("Package output must be empty")
    extension = ".zip" if system == "windows" else ".tar.gz"
    if fmt in ("setup", "portable", "server"):
        name = (f"{prefix}-{system}-{arch}-setup" + (".exe" if system == "windows" else "")) if fmt == "setup" else (
            f"{prefix}-{target}-{'desktop' if fmt == 'portable' else 'server'}{extension}")
        shutil.copy2(input_directory / name, output_directory / name)
        return
    if system != "linux":
        raise ValueError(f"{fmt} requires Linux")
    extensions = {"appimage": "AppImage", "debpackage": "deb", "rpmpackage": "rpm", "aur": "aur.tar.gz"}
    destination = output_directory / f"{prefix}-{target}.{extensions[fmt]}"
    with tempfile.TemporaryDirectory(prefix="liverix-package-") as temporary:
        temporary = Path(temporary)
        stage = unpack(input_directory / f"{prefix}-{target}-desktop.tar.gz", temporary / "unpacked")
        {"appimage": appimage, "debpackage": deb, "rpmpackage": rpm, "aur": aur}[fmt](
            stage, destination, version, arch, temporary)
    if not destination.is_file() or not destination.stat().st_size:
        raise ValueError(f"Missing package: {destination}")


def package_selected(formats):
    if not isinstance(formats, list) or not formats or not all(isinstance(fmt, str) for fmt in formats):
        raise ValueError("PACKAGE_FORMATS must contain distinct selected formats")
    if len(set(formats)) != len(formats):
        raise ValueError("PACKAGE_FORMATS must contain distinct selected formats")
    for fmt in formats:
        if fmt not in ("setup", "portable", "server", "appimage", "debpackage", "rpmpackage", "aur"):
            raise ValueError(f"Unknown format: {fmt}")
    previous = os.environ.get("PACKAGE_FORMAT")
    try:
        for fmt in formats:
            os.environ["PACKAGE_FORMAT"] = fmt
            package(release.ASSETS, release.ROOT / "target/packages" / fmt)
    finally:
        if previous is None:
            os.environ.pop("PACKAGE_FORMAT", None)
        else:
            os.environ["PACKAGE_FORMAT"] = previous


if __name__ == "__main__":
    if "PACKAGE_FORMATS" in os.environ:
        package_selected(json.loads(os.environ["PACKAGE_FORMATS"]))
    else:
        package()
