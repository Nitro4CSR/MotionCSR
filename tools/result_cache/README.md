# Result cache tools

Development tools for the result cache (`engine/csr2-core/src/result_cache.rs`). Neither is part
of the application.

## convert: first format to the pack file (one-time)

The first cache format kept one JSON file per entry (`cache/native-v1/<kind>/<key>.json`, with the
whole key), under an engine fingerprint over every source file and the package version. The
application reads only the pack file (`cache/results-v2-<engine>.pack`) and has no conversion code.
`convert` moves the entries of the builds since the last simulation change (2026-12-08) into the
pack file of the current engine; entries of older simulation code are dropped (they would never
hit).

```
cargo run --release --manifest-path tools/result_cache/convert/Cargo.toml -- OLD_CACHE_DIR NEW_CACHE_DIR [--upload RELAY_URL]
```

Those builds were reconstructed from `archive/backups` and reproduce their first-format
fingerprints exactly; they differ from the current code only in files outside the new fingerprint
(`engine/csr2-core/engine_scope.rs`). The tool refuses to run when it is built with any other
simulation code, reads every converted entry back, and checks each old file's name against the hash
of its key. Its run on 2026-12-19: 1024 entries, 379 converted, 645 dropped; 4.0 MB (1024 files)
became one 45 KB file.

`--upload RELAY_URL` (administrator token in `CSR2_ONLINE_TOKEN`) also sends the converted build
searches to the online result cache relay (`relay/`), where they are served at once: the
developer's own results of the current simulation code.

## train_dictionary.py: how the preset dictionary was made

The record of how `result_cache_dictionary.txt` was chosen (whole stored values, sampled from the
entries the conversion drops). The dictionary is part of the pack format: changing it needs a new
pack-file name.
