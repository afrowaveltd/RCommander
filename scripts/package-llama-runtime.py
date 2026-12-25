#!/usr/bin/env python3
"""Package a built llama.cpp runtime and emit a trusted-catalog entry.

The package directory contains the executable, its shared libraries, the
upstream licence/notice files and a manifest. The manifest is untrusted input to
RCommander; trust comes from the separate catalog entry emitted here (and
reviewed/committed to crates/rc-runtime/trusted-runtimes.json by release
packaging).

Example:
  python3 scripts/package-llama-runtime.py \
    --source ~/.unsloth/llama.cpp/build/bin \
    --license-file ~/.unsloth/llama.cpp/LICENSE \
    --version ba360ef --backend cpu --spdx MIT \
    --source-url https://github.com/ggml-org/llama.cpp \
    --source-revision ba360ef \
    --out /tmp/llama-runtime-package \
    --catalog crates/rc-runtime/trusted-runtimes.json

No package binaries or catalog entries are fabricated here: every digest is
computed from the actual files supplied by the release build.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import platform
import shutil
import sys
from pathlib import Path

PACKAGE_VERSION = 1
CATALOG_VERSION = 1


def target_os() -> str:
    name = platform.system().lower()
    return {"darwin": "macos"}.get(name, name)


def target_arch() -> str:
    machine = platform.machine().lower()
    return {
        "amd64": "x86_64",
        "x64": "x86_64",
        "arm64": "aarch64",
        "armv8l": "aarch64",
    }.get(machine, machine)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def default_library_files(directory: Path, executable: str) -> list[str]:
    names: list[str] = []
    for entry in sorted(directory.iterdir()):
        name = entry.name
        if not entry.is_file() or name == executable:
            continue
        if (
            name.startswith("lib") and (".so" in name or name.endswith(".dylib"))
        ) or name.lower().endswith(".dll"):
            names.append(name)
    return names


def canonical_manifest_bytes(package: dict) -> bytes:
    # Must match Rust serde_json::to_vec(&RuntimePackage): struct field order,
    # compact separators, UTF-8 without ASCII escaping.
    ordered = {
        "version": package["version"],
        "name": package["name"],
        "runtime_version": package["runtime_version"],
        "target_os": package["target_os"],
        "target_arch": package["target_arch"],
        "backend": package["backend"],
        "executable": package["executable"],
        "files": [
            {
                "path": item["path"],
                "size": item["size"],
                "sha256": item["sha256"],
            }
            for item in package["files"]
        ],
        "license_spdx": package["license_spdx"],
        "upstream_url": package["upstream_url"],
        "notices": package["notices"],
    }
    return json.dumps(
        ordered, separators=(",", ":"), ensure_ascii=False
    ).encode("utf-8")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--source", required=True, type=Path)
    parser.add_argument("--license-file", required=True, type=Path)
    parser.add_argument("--notice", action="append", default=[], type=Path)
    parser.add_argument(
        "--extra-file",
        action="append",
        default=[],
        help="additional file name inside --source to include",
    )
    parser.add_argument("--executable", default=None)
    parser.add_argument("--version", required=True)
    parser.add_argument("--backend", required=True)
    parser.add_argument("--spdx", required=True)
    parser.add_argument("--upstream-url", required=True)
    parser.add_argument("--source-url", required=True)
    parser.add_argument("--source-revision", required=True)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--bundle-root", default=None, type=Path)
    parser.add_argument("--catalog", default=None, type=Path)
    parser.add_argument("--target-os", default=target_os())
    parser.add_argument("--target-arch", default=target_arch())
    args = parser.parse_args()

    source = args.source.resolve()
    if not source.is_dir():
        print(f"source directory not found: {source}", file=sys.stderr)
        return 2
    executable = args.executable or (
        "llama-server.exe" if args.target_os == "windows" else "llama-server"
    )
    if not (source / executable).is_file():
        print(f"executable not found: {source / executable}", file=sys.stderr)
        return 2
    license_file = args.license_file.resolve()
    if not license_file.is_file() or license_file.stat().st_size == 0:
        print(f"licence file is missing or empty: {license_file}", file=sys.stderr)
        return 2

    file_names = [executable] + default_library_files(source, executable)
    for name in args.extra_file:
        if name not in file_names:
            file_names.append(name)
    for name in file_names:
        if not (source / name).is_file():
            print(f"missing package file: {source / name}", file=sys.stderr)
            return 2

    package_id = f"{args.version}-{args.backend}-{args.target_os}-{args.target_arch}"
    stage = args.out / package_id
    if stage.exists():
        print(f"refusing to overwrite existing package directory: {stage}", file=sys.stderr)
        return 2
    stage.mkdir(parents=True)
    notices: list[str] = []
    for name in file_names:
        shutil.copy2(source / name, stage / name)
    licence_name = license_file.name
    shutil.copy2(license_file, stage / licence_name)
    notices.append(licence_name)
    for notice in args.notice:
        notice = notice.resolve()
        if not notice.is_file() or notice.stat().st_size == 0:
            print(f"notice file is missing or empty: {notice}", file=sys.stderr)
            return 2
        if notice.name not in notices:
            shutil.copy2(notice, stage / notice.name)
            notices.append(notice.name)
    if "THIRD_PARTY_NOTICES.md" not in notices:
        # Keep provenance explicit even for a single-licence build.
        notice_path = stage / "THIRD_PARTY_NOTICES.md"
        notice_path.write_text(
            f"llama.cpp runtime {args.version} ({args.backend})\n"
            f"Upstream: {args.upstream_url}\n"
            f"Source revision: {args.source_revision}\n"
            f"Licence: {args.spdx} (see {licence_name})\n",
            encoding="utf-8",
        )
        notices.append("THIRD_PARTY_NOTICES.md")

    files = [
        {
            "path": name,
            "size": (stage / name).stat().st_size,
            "sha256": sha256_file(stage / name),
        }
        for name in dict.fromkeys(file_names + notices)
    ]
    package = {
        "version": PACKAGE_VERSION,
        "name": "llama.cpp",
        "runtime_version": args.version,
        "target_os": args.target_os,
        "target_arch": args.target_arch,
        "backend": args.backend,
        "executable": executable,
        "files": files,
        "license_spdx": args.spdx,
        "upstream_url": args.upstream_url,
        "notices": notices,
    }
    manifest_bytes = json.dumps(
        package, indent=2, ensure_ascii=False
    ).encode("utf-8") + b"\n"
    (stage / ".rc-runtime-package.json").write_bytes(manifest_bytes)
    package_sha = hashlib.sha256(canonical_manifest_bytes(package)).hexdigest()

    if args.bundle_root is not None:
        bundle_target = args.bundle_root / package_id
        bundle_target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(stage, bundle_target)

    entry = {
        "package": package,
        "package_sha256": package_sha,
        "source_url": args.source_url,
        "source_revision": args.source_revision,
    }
    if args.catalog is not None:
        if args.catalog.exists():
            catalog = json.loads(args.catalog.read_text(encoding="utf-8"))
        else:
            catalog = {"version": CATALOG_VERSION, "entries": []}
        if catalog.get("version") != CATALOG_VERSION:
            print("unsupported catalog version", file=sys.stderr)
            return 2
        entries = catalog.setdefault("entries", [])
        for existing in entries:
            if (
                existing.get("package") == package
                and existing.get("package_sha256") == package_sha
            ):
                print(f"catalog already has {package_sha}", file=sys.stderr)
                break
        else:
            entries.append(entry)
            entries.sort(
                key=lambda item: (
                    item["package"]["target_os"],
                    item["package"]["target_arch"],
                    item["package"]["backend"],
                    item["package"]["runtime_version"],
                )
            )
            args.catalog.write_text(
                json.dumps(catalog, indent=2, ensure_ascii=False) + "\n",
                encoding="utf-8",
            )

    print(f"PACKAGE_DIR={stage}")
    print(f"PACKAGE_ID={package_id}")
    print(f"PACKAGE_SHA256={package_sha}")
    print(json.dumps(entry, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
