"""Stage pinned upstream Windows archives for the isolated portable test build."""
import hashlib
import shutil
import subprocess
import sys
import urllib.request
import zipfile
from pathlib import Path

TAG = "b13710"
REVISION = "5090ef2882aa8c665218b633b840ef48afd186c0"
PROJECT = "https://github.com/ggml-org/llama.cpp"
PINS = {
    "cpu": "bcb60afc6f5d6ef4bb534fc150429d91862a2d1596aa6a7994a03464664593b8",
    "vulkan": "0fc304dd213c509effb10065311497023d1e708f69e0a7aee3a666812d4fd0e4",
}
PACKAGER = Path(__file__).with_name("package-llama-runtime.py")


def url(backend):
    return f"{PROJECT}/releases/download/{TAG}/llama-{TAG}-bin-win-{backend}-x64.zip"


def prepare(root, backend, archive, pin):
    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != pin:
            raise ValueError(f"{backend} archive does not match reviewed release digest")
    source = root / backend
    source.mkdir()
    notices = []
    with zipfile.ZipFile(archive) as release:
        for member in release.infolist():
            if member.is_dir():
                continue
            name = member.filename.rsplit("/", 1)[-1]
            lower = name.lower()
            notice = lower.startswith(("license", "licence", "notice", "copying", "third_party"))
            if not (lower == "llama-server.exe" or lower.endswith(".dll") or notice):
                continue
            if any(c in name for c in ":/\\") or name.endswith((" ", ".")):
                raise ValueError("invalid Windows filename")
            target = source / name
            with release.open(member) as src, target.open("xb") as dst:
                shutil.copyfileobj(src, dst)
            if notice:
                notices.extend(["--notice", target])
    if not any(source.glob("*.dll")):
        raise ValueError("shared libraries missing")
    subprocess.run([
        sys.executable, PACKAGER, "--source", source,
        "--license-file", root / "LICENSE", *notices,
        "--version", TAG, "--backend", backend, "--spdx", "MIT",
        "--target-os", "windows", "--target-arch", "x86_64",
        "--upstream-url", PROJECT, "--source-url", url(backend),
        "--source-revision", REVISION, "--out", root / "stage",
        "--bundle-root", root / "bundle/runtimes/llama.cpp",
        "--catalog", root / "catalog.json",
    ], check=True, stdout=subprocess.DEVNULL)


def fetch(url, dest):
    with urllib.request.urlopen(url, timeout=90) as src, dest.open("xb") as dst:
        shutil.copyfileobj(src, dst)


if __name__ == "__main__":
    root = Path(sys.argv[1]).resolve()
    root.mkdir()
    fetch(f"https://raw.githubusercontent.com/ggml-org/llama.cpp/{REVISION}/LICENSE",
          root / "LICENSE")
    for backend, pin in PINS.items():
        archive = root / f"{backend}.zip"
        fetch(url(backend), archive)
        prepare(root, backend, archive, pin)
