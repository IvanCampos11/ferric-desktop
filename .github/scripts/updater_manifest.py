#!/usr/bin/env python3
"""Writes latest.json, the manifest Ferric's updater reads, next to the installers.

Usage: updater_manifest.py DIST_DIR vX.Y.Z[-rc.N] OWNER/REPO

Each kind of install gets its own entry, so an install is only ever offered
a file of its own kind (the updater looks for `{os}-{arch}-{bundle}` first):

  windows-x86_64-nsis      the NSIS installer
  linux-x86_64-appimage    the AppImage
  linux-x86_64-deb         the .deb  (installed with dpkg through pkexec)
  linux-x86_64-rpm         the .rpm  (installed with rpm through pkexec)

`windows-x86_64` and `linux-x86_64` stay for copies that don't know their
bundle type; they point at the NSIS installer and the AppImage. The Windows
installer and the AppImage are required. The .deb and .rpm are published
when their signature was produced; otherwise a warning is printed and
package installs just get the download page.
"""
import datetime
import glob
import json
import os
import sys


def entry(dist, base, pattern, required):
    found = [f for f in glob.glob(os.path.join(dist, pattern)) if not f.endswith(".sig")]
    if len(found) != 1 or not os.path.exists(found[0] + ".sig"):
        message = f"expected exactly one signed {pattern}, found {[os.path.basename(f) for f in found]}"
        if required:
            sys.exit(message)
        print(f"::warning::{message}; leaving it out of latest.json")
        return None
    name = os.path.basename(found[0])
    with open(found[0] + ".sig") as sig:
        return {"url": base + name, "signature": sig.read().strip()}


def build(dist, tag, repo, now=None):
    base = f"https://github.com/{repo}/releases/download/{tag}/"
    now = now or datetime.datetime.now(datetime.timezone.utc)
    nsis = entry(dist, base, "*_x64-setup.exe", True)
    appimage = entry(dist, base, "*.AppImage", True)
    platforms = {
        "windows-x86_64": nsis,
        "windows-x86_64-nsis": nsis,
        "linux-x86_64": appimage,
        "linux-x86_64-appimage": appimage,
    }
    for key, pattern in (("linux-x86_64-deb", "*.deb"), ("linux-x86_64-rpm", "*.rpm")):
        package = entry(dist, base, pattern, False)
        if package:
            platforms[key] = package
    return {
        "version": tag.removeprefix("v"),
        "notes": f"See https://github.com/{repo}/releases/tag/{tag}",
        "pub_date": now.strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    }


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    dist, tag, repo = sys.argv[1:]
    manifest = build(dist, tag, repo)
    with open(os.path.join(dist, "latest.json"), "w") as out:
        json.dump(manifest, out, indent=2)
    print(json.dumps(manifest, indent=2)[:3000])
