# Online result cache tools

A tool for the administrator of the online result cache relay (`relay/`). It is not part of the
application, and the relay does not need it: results are confirmed, withdrawn and deleted
automatically (`relay/README.md`).

## audit: recompute untrusted results (optional)

```
set CSR2_ONLINE_TOKEN=<ADMIN_TOKEN>
cargo run --release --manifest-path tools/online_cache/audit/Cargo.toml -- RELAY_URL [--limit N] [--dry-run]
```

Every result of this build's engine that is not yet trusted, confirmed by other senders or not, is
recomputed here from scratch, in an empty scratch cache, exactly as the application computes it
(the build-search policy of its key included). Identical, bit for bit: it becomes trusted (served,
and immune to reports). Its key not the hash of its payload, or the car's game data here the
submission's and the computation giving another key or another value: it is withdrawn. Made with
other game data (another car performance fingerprint): left alone.

The game data defaults to the checkout's `data/` (`--out`, `--meta` choose others); `--threads N`
limits the threads. `--stats` prints the counts per engine; `--purge-other-engines` removes the
results of every other engine than this build's at once (the daily clean-up removes them anyway
once nobody asks for them).

The token is read from `CSR2_ONLINE_TOKEN` and passed to curl on its standard input, never on a
command line.
