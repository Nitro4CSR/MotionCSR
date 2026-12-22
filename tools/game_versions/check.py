"""The CSR2 version on Google Play, for Motion CSR's game data (2026-12-21).

    python tools/game_versions/check.py OUT.json

Asks Google Play for CSR2's newest build with mobile-store-scraper
(https://pypi.org/project/mobile-store-scraper/), including a staged rollout: when the listing was
updated after the build the scraper's account is offered, up to ROLLOUT_SAMPLES (environment,
default 20) fresh anonymous accounts are asked until one gets the newer build.  A rollout counts as
released from its start.

OUT.json (read by Motion CSR, engine/csr2-core/src/game_assets.rs):

    {"schema": 1, "app": "com.naturalmotion.customstreetracer2",
     "play": {"version": "6.9.2", "version_code": 6902xxx, "rollout_in_progress": false,
              "previous_version": null, "last_updated": "2026-...Z", "seen": "2026-...Z"}}

`seen` is when this version was first published here.  The file is only rewritten when the version
changes (the workflow commits it only then), and never to an older version than it holds: a
lookup that misses a rollout must not move Motion CSR back.  Exits non-zero, leaving OUT.json as
it is, when Play cannot be read.
"""
import asyncio
import datetime
import json
import os
import re
import sys

from mobile_store_scraper.play import GooglePlay

APP = "com.naturalmotion.customstreetracer2"


def key(v):
    return tuple(int(p) for p in re.findall(r"\d+", v or "0"))


async def lookup(samples, session_dir):
    gp = GooglePlay(rollout_samples=samples, session_dir=session_dir)
    try:
        return await gp.app(APP, "US")
    finally:
        await gp.aclose()


def main():
    out = sys.argv[1]
    samples = int(os.environ.get("ROLLOUT_SAMPLES", "20"))
    session_dir = os.environ.get("PLAY_SESSION_DIR") or None
    app = asyncio.run(lookup(samples, session_dir))
    if not app.version or not re.fullmatch(r"\d+\.\d+\.\d+", app.version):
        sys.exit(f"Google Play gave no usable version for {APP}: {app.version!r}")
    old = {}
    if os.path.exists(out):
        with open(out, encoding="utf-8") as f:
            old = json.load(f)
    old_play = old.get("play") or {}
    print(f"Google Play: {app.version} (code {app.version_code}, rollout {app.rollout_in_progress}, "
          f"previous {app.previous_version}); published: {old_play.get('version')}")
    if old_play.get("version") and key(app.version) < key(old_play["version"]):
        print(f"::warning::Google Play answered {app.version}, older than the published "
              f"{old_play['version']}: kept")
        return
    if old_play.get("version") == app.version and old_play.get("version_code") == app.version_code:
        return
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    doc = {"schema": 1, "app": APP, "play": {
        "version": app.version, "version_code": app.version_code,
        "rollout_in_progress": bool(app.rollout_in_progress), "previous_version": app.previous_version,
        "last_updated": app.last_updated, "seen": now}}
    with open(out, "w", encoding="utf-8") as f:
        json.dump(doc, f, indent=2)
        f.write("\n")
    print(f"published {app.version}")


if __name__ == "__main__":
    main()
