"""How the result cache's preset dictionary (engine/csr2-core/src/result_cache_dictionary.txt) was made.

usage: python train_dictionary.py OLD_CACHE_DIR OUT_FILE

OLD_CACHE_DIR is a cache in the first format (native-v1/<kind>/<key>.json).  The dictionary is the
tail (32 KiB, the deflate window) of 200 randomly chosen stored values (compact JSON, sorted keys)
of the entries the conversion drops (other simulation code), so the conversion's entries measure it
fairly.  It is part of the file format: a new dictionary needs a new pack-file name
(`results-v3-`), so this is a record, not a step of the build.
"""
import glob, json, os, random, sys, zlib

# first-format engines with the current simulation code (convert/src/main.rs)
SAME_SIMULATION = ('0b86fcf9f670', '7a3ca875f99b', 'a8d039833a03', 'd3ced39cd0a1', 'f140402065ed')


def value_bytes(entry):
    return json.dumps(entry['value'], separators=(',', ':'), sort_keys=True).encode()


def packed_size(dictionary, values):
    total = 0
    for v in values:
        c = zlib.compressobj(9, zlib.DEFLATED, -15, 9, zlib.Z_DEFAULT_STRATEGY, zdict=dictionary)
        total += len(c.compress(v) + c.flush())
    return total


def main(cache, out):
    entries = [json.load(open(f)) for f in sorted(glob.glob(os.path.join(cache, 'native-v1', '*', '*.json')))]
    keep = [value_bytes(e) for e in entries if e['key']['engine'][:12] in SAME_SIMULATION]
    train = [value_bytes(e) for e in entries if e['key']['engine'][:12] not in SAME_SIMULATION]
    random.seed(1)
    d = b''.join(random.sample(train, 200))[-32768:]
    d = d[d.index(b'{"'):]
    open(out, 'wb').write(d)
    print(f'{len(d)} bytes; {len(keep)} kept values: {sum(map(len, keep))} bytes raw, '
          f'{packed_size(b"", keep)} deflated, {packed_size(d, keep)} with the dictionary')


if __name__ == '__main__':
    main(*sys.argv[1:3])
