"""Build the public web demo (GitHub Pages) from the app's own web UI.

site/index.html   = engine/csr2-core/web/index.html + mock.js (the in-browser stand-in server)
                    + a demo notice, with asset paths made relative for a Pages sub-path
site/demo-data.json = the recorded sample runs (capture.py), trimmed; site/sims/<car>.json their Tweakers Paradise runs
The star and fusion-slot graphics are not copied: the page loads the originals from the main
repository (--assets), so the demo always shows the app's current design.

usage: python build_demo.py [--web ../../engine/csr2-core/web/index.html] [--cap cap] [--out site]
                            [--assets https://raw.githubusercontent.com/Nitro4CSR/MotionCSR/main/engine/csr2-core/web/]
"""
import argparse, json, os, re
from demo_cars import CARS, FIRST

HERE = os.path.dirname(os.path.abspath(__file__))
ap = argparse.ArgumentParser()
ap.add_argument('--web', default=os.path.join(HERE, '..', '..', 'engine', 'csr2-core', 'web', 'index.html'))
ap.add_argument('--cap', default=os.path.join(HERE, 'cap'))
ap.add_argument('--out', default=os.path.join(HERE, 'site'))
ap.add_argument('--assets', default='https://raw.githubusercontent.com/Nitro4CSR/MotionCSR/main/engine/csr2-core/web/',
                help='where the page loads stars/ and fusion/ from (the web folder of the main repository)')
args = ap.parse_args()
WEB, CAP, SITE = args.web, args.cap, args.out
ASSETS = args.assets.rstrip('/') + '/'
REPO = 'https://github.com/Nitro4CSR/MotionCSR'

s = open(WEB, encoding='utf-8').read()

def rep(a, b, count=1):
    global s
    n = s.count(a)
    assert n == count, f'expected {count}x, found {n}x: {a[:80]}'
    s = s.replace(a, b)

# 1. the stand-in server runs before the UI's own script
mock = open(os.path.join(HERE, 'mock.js'), encoding='utf-8').read()
i = s.index('<script>')
s = s[:i] + '<script>\n' + mock + '\n</script>\n' + s[i:]

# 2. the original star and fusion-slot graphics, from the main repository
rep('url(/fusion/', f'url({ASSETS}fusion/', 2)
rep('i.src=`/stars/${f}.png`', 'i.crossOrigin="anonymous";i.src=`' + ASSETS + 'stars/${f}.png`')

# 3. title, connection chip and the documentation button
s = re.sub(r'<title>[^<]*</title>', '<title>Motion CSR · Web demo</title>', s, count=1)
rep('$("#scopeTxt").textContent=(st.scope==="network"?"Network · ":"Local · ")+shown;',
    '$("#scopeTxt").textContent="Demo · no server";')
rep('$("#scopeChip").title="Connection settings · "+(st.scope==="network"?"reachable from devices on your network":"only reachable on this computer");',
    '$("#scopeChip").title="This demo runs in your browser: there is no Motion CSR server behind it";')
rep('$("#connNote").textContent=(st.scope==="network"?`Reachable from devices on your network at ${shown}.`:`Only reachable on this computer (${shown}).`)\n'
    '    +(st.local_client?" Stopping the server closes this page; start it again in the Motion CSR window.":" Access and server controls are only available on the host computer.");',
    '$("#connNote").textContent="This is a visual demo in your browser. There is no Motion CSR server behind it: nothing is simulated, and the results are recorded sample runs with made-up variations.";')
rep('id="docsBtn" href="/docs"', 'id="docsBtn" href="docs/"')
rep('id="welcomeGo" autofocus href="/docs/guide"', 'id="welcomeGo" autofocus href="docs/?p=guide"')

# 4. the demo notice under the top bar
rep('<div class="banner" id="banner"></div>',
    '<div class="demonote" role="note"><b>Visual demo.</b> This page does not run the optimizer and does not simulate anything in real time. '
    'It replays recorded sample runs of 8 cars with random variations, so every result is made up. '
    f'<a href="{REPO}" target="_blank" rel="noopener">Motion CSR on GitHub</a></div>\n'
    '<div class="banner" id="banner"></div>')
rep('</style>',
    '.demonote{padding:8px 24px;font-size:13px;line-height:18px;text-align:center;color:var(--text);background:var(--accent-soft,var(--panel2));border-bottom:1px solid var(--line)}\n'
    '.demonote a{color:inherit;text-decoration:underline;text-underline-offset:2px;margin-left:4px;white-space:nowrap}\n'
    '@media (max-width:640px){.demonote{padding:8px 16px;text-align:left}}\n</style>', 1)

os.makedirs(SITE, exist_ok=True)
with open(os.path.join(SITE, 'index.html'), 'w', encoding='utf-8') as f:
    f.write(s)

# 4b. the documentation, as static files (.txt: GitHub Pages would turn .md files into pages)
WEBDIR = os.path.dirname(os.path.abspath(WEB))
os.makedirs(os.path.join(SITE, 'docs'), exist_ok=True)
with open(os.path.join(WEBDIR, 'docs.html'), encoding='utf-8') as f:
    d = f.read()
at = [l for l in d.split('\n') if l.startswith('const AT={')]
assert len(at) == 1
for a, b in [(at[0], 'const AT={page:id=>"?p="+id,md:id=>id+".txt",theme:async()=>(await (await fetch("../demo-data.json")).json()).theme,now:()=>new URLSearchParams(location.search).get("p")};'),
             ('href="/" title="Back to Motion CSR"', 'href="../" title="Back to the demo"'),
             ('href="/favicon.svg"', 'href="data:,"'), ('href="/docs/guide.md"', 'href="guide.txt"')]:
    assert d.count(a) == 1, a
    d = d.replace(a, b)
with open(os.path.join(SITE, 'docs', 'index.html'), 'w', encoding='utf-8') as f:
    f.write(d)
for name in ['guide', 'results', 'performance', 'help', 'api']:
    src = os.path.join(WEBDIR, 'API.md') if name == 'api' else os.path.join(WEBDIR, 'docs', name + '.md')
    with open(src, encoding='utf-8') as f, open(os.path.join(SITE, 'docs', name + '.txt'), 'w', encoding='utf-8') as g:
        g.write(f.read())

# 5. data (only the cars that were recorded; a partial capture builds a smaller demo)
def L(name):
    with open(os.path.join(CAP, name + '.json')) as f:
        return json.load(f)

cars_done = [c for c in CARS if os.path.exists(os.path.join(CAP, f'sim_{c}.json'))]
assert cars_done, 'no recorded cars in ' + CAP
first = FIRST if FIRST in cars_done else cars_done[0]
status = L('api_status')
status.update(local_client=False, scope='local', firewall_error=None, notice=None, refreshing=False, running=True,
              url=None, lan_url=None, local_url=None, port=None, threads=None)
# the game-data stages (2026-12-21: checkboxes Upcoming / Current / Fallback; the releases shown
# are the live ones when the demo was built)
status.update(data_mode='current+fallback', data_stages=['current', 'fallback'],
              data_available={'current': '6.9.2', 'fallback': '6.9.81'},
              data_labels={'current': '6.9.2', 'fallback': '6.9.0 OTA1'})
cars = L('api_cars')
cars['cars'] = [c for c in cars['cars'] if c['id'] in cars_done]
# the "New cars" filter (2026-12-23; the recording is older): the one recorded car that a game version
# lists as new, in the list of the 6.9.0 APK
cars['new_cars_versions'] = ['6.9.2', '6.9.0']
for c in cars['cars']:
    c.setdefault('tuner', False)
    c.setdefault('new_in', ['6.9.0'] if c['id'] == 'Chevrolet_CorvetteC2StingrayLPClassic_1965' else [])
runs, info = {}, {}
os.makedirs(os.path.join(SITE, 'sims'), exist_ok=True)
for c in cars_done:
    seq = L(f'job_{c}')
    keep, last = [], object()
    for n, p in enumerate(seq):   # the polls that bring new events or a new best so far, the first and the last
        ev, best = p.get('events', []), p.get('best')
        if ev or best != last or n in (0, len(seq) - 1):
            keep.append({'_t': p['_t'], 'events': ev, 'best': best, 'request': p.get('request')})
        last = best
    runs[c] = {'seq': keep, 'result': seq[-1]['result']}
    info[c] = L(f'info_{c}')
    with open(os.path.join(SITE, 'sims', c + '.json'), 'w') as f:
        json.dump(L(f'sim_{c}'), f, separators=(',', ':'))
data = {'status': status, 'theme': L('api_theme'), 'cars': cars, 'info': info, 'runs': runs, 'first': first}
with open(os.path.join(SITE, 'demo-data.json'), 'w') as f:
    f.write(json.dumps(data, separators=(',', ':')))
print(f'{SITE}: {len(cars_done)} cars, index.html {len(s)} bytes, demo-data.json {os.path.getsize(os.path.join(SITE, "demo-data.json"))} bytes')
