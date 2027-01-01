"""Read the signed Quick artifacts and the uncompressed Windows payload in place."""

import gzip
import os
from pathlib import Path
import re
import sys
from zipfile import ZipFile


def markers():
    workspace = os.environ["GITHUB_WORKSPACE"]
    if not Path(workspace).is_absolute():
        raise SystemExit("Expected an absolute GitHub workspace")
    native = workspace.replace("/", "\\")
    groups = {
        "repository": ("oem-oss",),
        "attribution": ("purslane tech",),
        "notice": ("notice.txt", "agpl-3.0.txt"),
        "workspace": (native, native.replace("\\", "/"), native.replace("\\", "\\\\")),
    }
    return [(label, word.lower().encode(encoding))
            for label, words in groups.items() for word in words
            for encoding in ("utf-8", "utf-16le")]


def contents(platform, artifact):
    if not artifact.stat().st_size:
        raise SystemExit("Empty package")
    if platform == "windows":
        yield artifact.name, artifact.read_bytes()
        root = Path("rustdesk")
        for path in root.rglob("*"):
            if path.is_file():
                yield path.relative_to(root).as_posix(), path.read_bytes()
    else:
        with ZipFile(artifact) as apk:
            for entry in apk.infolist():
                if not entry.is_dir():
                    yield entry.filename, apk.read(entry)


def report_workspace_matches(data, body, needles):
    pattern = b"|".join(re.escape(value) for label, value in needles if label == "workspace")
    count = 0
    first = []
    for hit in re.finditer(pattern, body):
        count += 1
        # The sixth match bounds the fifth sample if two paths are adjacent.
        if count <= 6:
            first.append(hit)
    print(f"Workspace matches: {count}")
    for i, hit in enumerate(first[:5]):
        wide = b"\0" in hit[0]
        end = hit.end() + (192 if wide else 96)
        if i + 1 < len(first):
            end = min(end, first[i + 1].start())
        tail = data[hit.end():end].decode("utf-16le" if wide else "ascii", errors="replace")
        print("<workspace>" + re.match(r"[ -~]*", tail)[0])


def check(platform, artifact):
    # Rust path remapping cannot rewrite Dart AOT or the third-party GPU plugin.
    workspace_exceptions = {
        "windows": {"data/app.so", "flutter_gpu_texture_renderer_plugin.dll"},
        "android": {"lib/arm64-v8a/libapp.so"},
    }[platform]
    required = {
        "windows": {"idesk.exe", "libidesk.dll", "idesk_privacy_window.dll", "data/app.so",
                    "data/flutter_assets/AssetManifest.bin"},
        "android": {"lib/arm64-v8a/libidesk.so", "lib/arm64-v8a/libapp.so",
                    "assets/flutter_assets/AssetManifest.bin"},
    }[platform]
    needles = markers()
    failed = False
    for name, data in contents(platform, artifact):
        if data:
            required.discard(name)
        filename = name.lower().encode()
        if name.endswith("/NOTICES.Z"):
            data += b"\0" + gzip.decompress(data)
        body = data.lower()
        for label, needle in needles:
            if label == "workspace" and name in workspace_exceptions:
                continue
            if needle in filename or needle in body:
                target = "package filename" if needle in filename else Path(name).name
                print(f"::error::Forbidden {label} marker in {target}")
                if label == "workspace" and needle in body:
                    report_workspace_matches(data, body, needles)
                failed = True
                break
    if required:
        raise SystemExit(f"Missing or empty payload files: {sorted(required)}")
    if failed:
        raise SystemExit("Package privacy check failed")
    print(f"{platform} package privacy check passed")


if __name__ == "__main__":
    check(sys.argv[1], Path(sys.argv[2]))
