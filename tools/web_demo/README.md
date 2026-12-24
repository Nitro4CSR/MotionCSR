# Web demo (GitHub Pages)

Builds the public, visual-only demo of the web interface:
https://nitro4csr.github.io/MotionCSR-demo/ (repository `Nitro4CSR/MotionCSR-demo`).

The demo is the app's own `engine/csr2-core/web/index.html` with a stand-in for the server inside
the page (`mock.js`). It never simulates: each **Optimize** replays a recorded sample optimization
of the chosen car for a few seconds and scales its times and speeds by a random factor of up to
±2.5 % (plus small random tune, launch and shift RPM changes), so every result is made up. A
notice under the top bar says so. Runs are kept in the visitor's browser.

| File | Purpose |
|---|---|
| `demo_cars.py` | the eight demo cars (one per tier, a super-rare car with E.C. levels, an EV) and the one shown first |
| `capture.py` | records the sample data from a running Motion CSR server into `cap/` |
| `cap/` | the recorded data: car list and info, one quarter-mile optimization per car with every progress poll, one Tweakers Paradise simulation per car |
| `mock.js` | the stand-in server: answers the UI's `/api` calls from the recorded data |
| `build_demo.py` | writes the site: `index.html` (UI + `mock.js` + notice), `demo-data.json`, `sims/` |

The rarity stars and fusion slots are the app's own graphics. The demo does not copy them: the page
loads `engine/csr2-core/web/stars/` and `fusion/` from the main repository
(`https://raw.githubusercontent.com/Nitro4CSR/MotionCSR/main/engine/csr2-core/web/`, `--assets`),
so a change pushed there shows in the demo without rebuilding it. Keep those two folders in the
main repository at that path.

## Rebuild

```
python build_demo.py --out site
```

Then copy `site/` into the `MotionCSR-demo` repository and push; GitHub Pages serves it
from `main`.

`build_demo.py` changes a few exact strings of `index.html` (asset paths, the connection chip,
the documentation button and pages (`site/docs/`), the notice) and stops with an error if one is missing, so a UI change that
moves them shows up at build time.

## Record new sample data

After a UI or API change that the recorded data no longer fits, record it again with the current
build (a few minutes per car; `--no-cache` so every run has progress to replay):

```
MotionCSR --port 4490 --no-browser --headless --no-update
python capture.py --server http://127.0.0.1:4490 --out cap --no-cache
```

Delete a car's `cap/sim_<car>.json` to record only that car again; existing cars are skipped.
The car names (short, medium, long) are the game's own, from the server's
`data/assets/car_names.json`: record with a server that has it. After a game-data update,
`python capture.py --server ... --info-only` records the car list and car info again and keeps
the recorded runs.
