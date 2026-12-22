"""The CSR2 version on Google Play, for Motion CSR's game data (2026-12-21).

    python tools/game_versions/check.py OUT.json

Two steps, so the hourly run stays light on Google Play (2026-12-22):

1. Quick check: the store listing alone (one web request, no Play API login).  When its "Updated
   on" date is the one OUT.json was published with, nothing has been released since: done.
2. Full scrape, only when the listing date changed (or OUT.json has none): the Play API's build and,
   when the listing was updated after the build the scraper's account is offered, up to
   ROLLOUT_SAMPLES (environment, default 20) fresh anonymous accounts until one gets the newer build
   (mobile-store-scraper, https://pypi.org/project/mobile-store-scraper/).  A staged rollout counts
   as released from its start.  When the quick check cannot read the listing, the full scrape runs.

3. Car count (2026-12-22, the README's badge): the cars of the Google Play release's car database
   (CarMetadata of the asset database `asset_database_X_Y_Z_Release` names; a car is an object with
   `BaseEngineData` and a key, as Motion CSR counts them, read with UnityPy).  One small request per
   run; the bundle is downloaded and counted again only when that asset database changes.

OUT.json (read by Motion CSR, engine/csr2-core/src/game_assets.rs):

    {"schema": 1, "app": "com.naturalmotion.customstreetracer2",
     "play": {"version": "6.9.2", "version_code": 6902xxx, "rollout_in_progress": false,
              "previous_version": null, "last_updated": "2026-...Z", "seen": "2026-...Z"},
     "cars": {"count": 1311, "branch": "6_9_2_Release", "database": "36254"}}

`last_updated` is the listing's "Updated on" (what the quick check compares); `seen` is when this
version was first published here.  The file is rewritten when the version or the listing date
changes (the workflow commits it only then), and never to an older version than it holds: a lookup
that misses a rollout must not move Motion CSR back.  Exits non-zero, leaving OUT.json as it is,
when Play cannot be read.
"""
import asyncio
import datetime
import json
import os
import re
import sys
import urllib.request

from mobile_store_scraper.play import GooglePlay

APP = "com.naturalmotion.customstreetracer2"
CDN = "https://csr2.cdn.zynga.com"


def key(v):
    return tuple(int(p) for p in re.findall(r"\d+", v or "0"))


async def listing_date():
    """The listing's "Updated on" (one web request); None when it cannot be read."""
    gp = GooglePlay(version_mode="web", resolve_rollouts=False, session_dir=False)
    try:
        return (await gp.app(APP, "US", version_mode="web")).last_updated
    except Exception as e:  # noqa: BLE001 - any failure means: do the full scrape
        print(f"quick check failed ({e}): full scrape")
        return None
    finally:
        await gp.aclose()


async def full(samples, session_dir):
    gp = GooglePlay(rollout_samples=samples, session_dir=session_dir)
    try:
        return await gp.app(APP, "US")
    finally:
        await gp.aclose()


def get(url, timeout=60):
    req = urllib.request.Request(url, headers={"User-Agent": "MotionCSR-game-versions"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.read()


def cars(version, old):
    """{"count", "branch", "database"} of the release's car database; `old` when the asset database
    is unchanged; None when it cannot be read (the published count stays)."""
    branch = version.replace(".", "_") + "_Release"
    try:
        db = str(json.loads(get(f"{CDN}/asset_database_{branch}.version"))["version"])
        if old and old.get("branch") == branch and old.get("database") == db and old.get("count"):
            return old
        catalogue = json.loads(get(f"{CDN}/asset_database.{db}.json", 180))
        entry = next(e for e in catalogue[1] if str(e.get("code", "")).lower() == "carmetadata")
        bundle = get(f"{CDN}/ANDROID/ASTC/{entry['code']}.ASTC.{entry['version']}", 300)
        import UnityPy  # only needed when the car database changed

        keys = set()
        for obj in UnityPy.load(bundle).objects:
            if obj.type.name != "MonoBehaviour":
                continue
            try:
                tree = obj.read_typetree()
            except Exception:  # noqa: BLE001 - objects without a type tree are not cars
                continue
            if "BaseEngineData" in tree:
                key = tree.get("Key") or tree.get("m_Name")
                if key:
                    keys.add(key)
        if len(keys) < 100:
            raise ValueError(f"only {len(keys)} cars in CarMetadata {entry['version']}")
        print(f"cars: {len(keys)} in {branch} (asset database {db}, CarMetadata {entry['version']})")
        return {"count": len(keys), "branch": branch, "database": db}
    except Exception as e:  # noqa: BLE001 - the count is optional; keep the published one
        print(f"::warning::car count failed ({e}): kept the published one")
        return old


def main():
    out = sys.argv[1]
    samples = int(os.environ.get("ROLLOUT_SAMPLES", "20"))
    session_dir = os.environ.get("PLAY_SESSION_DIR") or None
    old = {}
    if os.path.exists(out):
        with open(out, encoding="utf-8") as f:
            old = json.load(f)
    old_play = old.get("play") or {}

    listed = asyncio.run(listing_date())
    if listed and old_play.get("version") and listed == old_play.get("last_updated"):
        print(f"listing unchanged since {listed}: Google Play {old_play['version']} is current")
        count = cars(old_play["version"], old.get("cars"))
        if count != old.get("cars"):
            write(out, old_play, count)
        return
    print(f"listing updated {listed} (published: {old_play.get('last_updated')}): full scrape")

    app = asyncio.run(full(samples, session_dir))
    if not app.version or not re.fullmatch(r"\d+\.\d+\.\d+", app.version):
        sys.exit(f"Google Play gave no usable version for {APP}: {app.version!r}")
    print(f"Google Play: {app.version} (code {app.version_code}, rollout {app.rollout_in_progress}, "
          f"previous {app.previous_version}); published: {old_play.get('version')}")
    if old_play.get("version") and key(app.version) < key(old_play["version"]):
        # keep the newer version, but take the listing date, so the next runs are quick again
        print(f"::warning::Google Play answered {app.version}, older than the published "
              f"{old_play['version']}: kept")
        if app.last_updated and app.last_updated != old_play.get("last_updated"):
            old_play["last_updated"] = app.last_updated
            write(out, old_play, cars(old_play["version"], old.get("cars")))
        return
    same = old_play.get("version") == app.version and old_play.get("version_code") == app.version_code
    count = cars(app.version, old.get("cars") if old_play.get("version") == app.version else None)
    if same and old_play.get("last_updated") == app.last_updated:
        if count != old.get("cars"):
            write(out, old_play, count)
        return
    now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    write(out, {
        "version": app.version, "version_code": app.version_code,
        "rollout_in_progress": bool(app.rollout_in_progress), "previous_version": app.previous_version,
        "last_updated": app.last_updated, "seen": old_play.get("seen") if same else now}, count)
    print(f"published {app.version} (listing {app.last_updated})")


def write(out, play, count=None):
    doc = {"schema": 1, "app": APP, "play": play}
    if count:
        doc["cars"] = count
    with open(out, "w", encoding="utf-8") as f:
        json.dump(doc, f, indent=2)
        f.write("\n")


if __name__ == "__main__":
    main()
