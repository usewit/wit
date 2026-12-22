#!/usr/bin/env python3
"""Write latest.json, the manifest Wit's updater reads (see desktop/src/updates.rs).

    python3 desktop/updater-manifest.py DIST VERSION BASE_URL > latest.json

DIST holds the release files with their .sig files beside them (any folder
depth); BASE_URL is where they are downloaded from, e.g.
https://github.com/usewit/wit/releases/download/v0.2.4. Every platform must
be there: a release that leaves one out would leave those copies of Wit
without updates, so it stops instead.
"""
import json
import sys
from datetime import datetime, timezone
from pathlib import Path

dist, version, base = Path(sys.argv[1]), sys.argv[2], sys.argv[3].rstrip("/")

# Updater target keys are "{os}-{arch}-{installer}" (tauri-plugin-updater's
# Installer::name). One universal Mac app serves both Mac architectures.
targets = {
    "windows-x86_64-nsis": f"Wit_{version}_x64-setup.exe",
    "linux-x86_64-appimage": f"Wit_{version}_amd64.AppImage",
    "linux-x86_64-deb": f"Wit_{version}_amd64.deb",
    "linux-x86_64-rpm": f"Wit-{version}-1.x86_64.rpm",
    "darwin-aarch64-app": f"Wit_{version}_universal.app.tar.gz",
    "darwin-x86_64-app": f"Wit_{version}_universal.app.tar.gz",
}

platforms, missing = {}, []
for key, name in targets.items():
    sigs = list(dist.rglob(name + ".sig"))
    if len(sigs) != 1 or not sigs[0].with_suffix("").is_file():
        missing.append(name)
        continue
    platforms[key] = {"signature": sigs[0].read_text().strip(), "url": f"{base}/{name}"}
if missing:
    sys.exit("missing (or duplicated) update files: " + ", ".join(sorted(set(missing))))

json.dump(
    {
        "version": version,
        "pub_date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    },
    sys.stdout,
    indent=2,
)
print()
