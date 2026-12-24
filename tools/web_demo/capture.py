"""Record the web demo's sample data from a running Motion CSR server.

usage: python capture.py [--server http://127.0.0.1:4444] [--out cap]

For each demo car (demo_cars.py): its car info (every 5th E.C. level for super-rare cars), one
quarter-mile optimization with every progress poll, and one Tweakers Paradise simulation of its
result. A car that already has its simulation in --out is skipped, so an interrupted capture
resumes. --info-only records only the car list and car info again (after a game-data update, or
to pick up the localized car names: the server needs data/assets/car_names.json). Use --no-cache when the server already has results for these cars. Runs use the server's settings (threads, FPS default 30); expect a few minutes per car.
"""
import argparse
import json
import os
import time
import urllib.request

from demo_cars import CARS

ap = argparse.ArgumentParser()
ap.add_argument('--server', default='http://127.0.0.1:4444')
ap.add_argument('--out', default=os.path.join(os.path.dirname(os.path.abspath(__file__)), 'cap'))
ap.add_argument('--info-only', action='store_true', help='record only the car list and car info (names, stars, E.C. levels): the recorded runs stay')
ap.add_argument('--no-cache', action='store_true', help='optimize even when the server has a cached result (a cached run has no progress to replay)')
args = ap.parse_args()
B = args.server.rstrip('/')
OUT = args.out
os.makedirs(OUT, exist_ok=True)


def call(path, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(B + path, data=data, headers={'Content-Type': 'application/json'})
    with urllib.request.urlopen(req, timeout=600) as r:
        return json.loads(r.read())


def save(name, obj):
    with open(os.path.join(OUT, name + '.json'), 'w') as f:
        json.dump(obj, f, separators=(',', ':'))


for p in ['/api/status', '/api/theme', '/api/cars', '/api/assets']:
    save(p.strip('/').replace('/', '_'), call(p))


def record_info(car):
    state = {'car': car, 'ec_level': 0, 'acquisition': 'gacha', 'restoration': 'restored'}
    info = call('/api/car-info', state)
    infos = {'0': info}
    for ec in range(5, (info.get('max_ec') or 0) + 1, 5):
        infos[str(ec)] = call('/api/car-info', dict(state, ec_level=ec))
    save(f'info_{car}', infos)
    return state, info


if args.info_only:
    for car in CARS:
        record_info(car)
    print('car list and car info recorded', flush=True)
    raise SystemExit
for car in CARS:
    if os.path.exists(os.path.join(OUT, f'sim_{car}.json')):
        continue
    t0 = time.time()
    state, info = record_info(car)

    # one optimization, every poll kept (time since start, events, best so far, final result)
    req = dict(state, goal='quarter_mile', fps=30, race_type='casual')
    job = call('/api/jobs', {'request': req, 'no_cache': args.no_cache})
    seq, since = [], 0
    while True:
        d = call(f"/api/jobs/{job['id']}?since={since}")
        d['_t'] = round(time.time() - t0, 2)
        seq.append(d)
        since = d['next']
        if d['state'] not in ('queued', 'running'):
            break
        time.sleep(0.6)
    save(f'job_{car}', seq)

    # Tweakers Paradise on that result, set up as the web UI's "Use optimizer result" does
    res = seq[-1]['result']
    setup = {'car': car, 'goal': 'quarter_mile', 'ec_level': 0, 'acquisition': 'gacha', 'restoration': 'restored',
             'fps': res.get('fps', 30)}
    if setup['fps'] == 30:
        setup['input_phase'] = res.get('input_phase', 1)
    setup.update(stages=res['stages'], tune=res['tune'], launch=res['launch'], launch_mode=res.get('launch_mode', 'auto'),
                 shift_frames=sorted(f - 1 for f in res['controls'][:-1]),
                 nitrous_frame=None if res['controls'][-1] is None else res['controls'][-1] - 1, fusions=[])
    for cat in info['categories']:
        for g in cat['fusion_slots']:
            count = next((p[2] for p in res.get('fusion_prefix', []) if p[0] == cat['name'] and p[1] == g['stage']),
                         len(g['grades']))
            if g['stage'] <= res['stages'][cat['name']]:
                setup['fusions'] += [[cat['name'], g['stage'], i] for i in range(min(count, len(g['grades'])))]
    save(f'sim_{car}', call('/api/simulate', dict(setup, clamp_gear_frames=True)))
    print(car, seq[-1]['state'], res.get('display'), f'{time.time() - t0:.0f}s', len(seq), 'polls', flush=True)
print('ALL DONE', flush=True)
