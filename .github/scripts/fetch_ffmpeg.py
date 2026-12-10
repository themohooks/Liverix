"""Download checked native static FFmpeg tools and retain upstream notices."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request
import zipfile

REPOSITORY = "BtbN/FFmpeg-Builds"
TARGETS = {
    "x86_64-pc-windows-msvc": "win64",
    "aarch64-pc-windows-msvc": "winarm64",
    "x86_64-unknown-linux-gnu": "linux64",
    "aarch64-unknown-linux-gnu": "linuxarm64",
}
# Homebrew no longer publishes Intel macOS bottles, so `brew install ffmpeg`
# compiles the whole dependency tree there. Use a pinned static GPL build
# instead; the hashes are fixed here so a replaced upstream file is rejected.
MACOS_TARGETS = {
    "x86_64-apple-darwin": {
        "version": "8.1.2",
        "base": "https://ffmpeg.martin-riedl.de/download/macos/amd64/1783018342_8.1.2",
        "sha256": {
            "ffmpeg": "a52ef43883f44c219766d4b3bdde4e635b35465d0b704c01c3a0566b59775df9",
            "ffprobe": "5408ca588c8c72b0dde3afe676d0a7acf25ef97e55ae6eba5c7bede1cda42695",
        },
    },
}
FFMPEG_SOURCE = "https://raw.githubusercontent.com/FFmpeg/FFmpeg"
FFMPEG_NOTICES = ("LICENSE.md", "COPYING.GPLv3", "COPYING.GPLv2", "COPYING.LGPLv3", "COPYING.LGPLv2.1")


def request(url, authenticated=False):
    headers = {"User-Agent": "Liverix-build"}
    if authenticated and (token := os.environ.get("GH_TOKEN")):
        headers["Authorization"] = f"Bearer {token}"
    return urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=120)


def download(url, path, expected):
    with request(url) as response, path.open("wb") as output:
        shutil.copyfileobj(response, output)
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if digest != expected:
        raise ValueError(f"FFmpeg checksum mismatch for {path.name}: {digest} != {expected}")
    print(f"Verified SHA256 of {path.name}: {digest}", flush=True)
    return digest


def fetch_btbn(platform, bundle, temp):
    windows = platform.startswith("win")
    extension = ".zip" if windows else ".tar.xz"
    name = f"ffmpeg-n8.1-latest-{platform}-gpl-8.1{extension}"
    with request(f"https://api.github.com/repos/{REPOSITORY}/releases/tags/latest", True) as response:
        release = json.load(response)
    assets = {asset["name"]: asset for asset in release["assets"]}
    asset = assets[name]
    print(f"Preparing {name}", flush=True)
    with request(assets["checksums.sha256"]["browser_download_url"]) as response:
        checksums = response.read().decode()
    expected = next(line.split()[0] for line in checksums.splitlines()
                    if line.split()[-1].lstrip("*") == name)
    archive = temp / name
    digest = download(asset["browser_download_url"], archive, expected)
    unpacked = temp / "unpacked"
    if windows:
        with zipfile.ZipFile(archive) as source:
            source.extractall(unpacked)
    else:
        with tarfile.open(archive) as source:
            source.extractall(unpacked, filter="data")
    source, = unpacked.iterdir()
    for tool in ("ffmpeg", "ffprobe"):
        binary = f"{tool}.exe" if windows else tool
        destination = bundle / binary
        shutil.copy2(source / "bin" / binary, destination)
        destination.chmod(0o755)
        subprocess.run([str(destination), "-version"], check=True)
    notices = bundle / "licenses/ffmpeg"
    shutil.copytree(source, notices, ignore=shutil.ignore_patterns("bin"))
    return {"repository": REPOSITORY, "release": release["html_url"],
            "asset": asset["browser_download_url"], "sha256": digest}


def fetch_macos(spec, bundle, temp):
    print(f"Preparing static FFmpeg {spec['version']} from {spec['base']}", flush=True)
    assets = {}
    for tool, expected in spec["sha256"].items():
        archive = temp / f"{tool}.zip"
        url = f"{spec['base']}/{tool}.zip"
        assets[tool] = {"asset": url, "sha256": download(url, archive, expected)}
        with zipfile.ZipFile(archive) as source:
            member, = (m for m in source.namelist() if Path(m).name == tool and not m.endswith("/"))
            destination = bundle / tool
            with source.open(member) as data, destination.open("wb") as output:
                shutil.copyfileobj(data, output)
        destination.chmod(0o755)
        subprocess.run([str(destination), "-version"], check=True)
    notices = bundle / "licenses/ffmpeg"
    notices.mkdir(parents=True)
    with request(f"{spec['base']}/versions.txt") as response:
        (notices / "BUILD.txt").write_bytes(response.read())
    for name in FFMPEG_NOTICES:
        with request(f"{FFMPEG_SOURCE}/n{spec['version']}/{name}") as response:
            (notices / name).write_bytes(response.read())
    return {"source": spec["base"], "version": spec["version"], "assets": assets}


def fetch():
    target = os.environ["RELEASE_TARGET"]
    # Keep tools outside Cargo's cache, which can restore partial directories.
    bundle = Path(tempfile.mkdtemp(prefix="liverix-ffmpeg-bundle-", dir=os.environ.get("RUNNER_TEMP")))
    with tempfile.TemporaryDirectory(prefix="liverix-ffmpeg-") as temp:
        if spec := MACOS_TARGETS.get(target):
            provenance = fetch_macos(spec, bundle, Path(temp))
        else:
            provenance = fetch_btbn(TARGETS[target], bundle, Path(temp))
    notices = bundle / "licenses/ffmpeg"
    (notices / "provenance.json").write_text(json.dumps(provenance, indent=2) + "\n", encoding="utf-8")
    with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as output:
        output.write(f"LVX_FFMPEG_DIR={bundle}\n")
    if target in MACOS_TARGETS and (path := os.environ.get("GITHUB_PATH")):
        # Native tests and packaging find the tools on PATH, as with Homebrew.
        with open(path, "a", encoding="utf-8") as output:
            output.write(f"{bundle}\n")
    print(f"Bundled FFmpeg tools: {bundle}", flush=True)


if __name__ == "__main__":
    fetch()
