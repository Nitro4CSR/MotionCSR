# Fusion slot sprites

Used by the web UI's fusion slot buttons (`.slot` in `../index.html`), served at `/fusion/*.png`
and embedded in the launcher at build time.

Source: "CSR2 Fusion Parts, game idle matched" (standalone sprite gallery built from the CSR2
6.8.0 assets: aftermarket and UpgradingAtlas atlases, `FusingSlotButton` prefab and its
`ParticleLoop_default` idle effect).  Rendered with that gallery's own `renderFusion` and
`renderFlare` (steady state, 100 % intensity) at the native 164 x 188 slot size, then
scaled with Lanczos and quantized (pngquant, quality 80-98) on 2026-11-27:

| File | Content | Size |
|---|---|---|
| `slots.png` | 3 columns (grade 1 uncommon / green, 2 rare / blue, 3 epic / pink) x 9 rows: the filled slot of engine, turbo, intake, nitrous, body, tyres, transmission, then the empty slot (plus) and the locked slot (padlock), each with the grade's outline; 56 x 64 per cell (2x the 28 x 32 px button) | 168 x 576 |
| `glow.png` | the grade-coloured idle particle loop behind a slot: 32 frames (`ParticleLoop_default`, 30 fps, 1.07 s loop; `renderFlare` at time n/30) x 3 rows (grade 1, 2, 3), each the central 376 x 376 of the 450 x 450 effect (twice the slot height) at 128 x 128 (2x the 64 px shown); played with CSS `steps(32)` | 4096 x 384 |

In the UI: fused = filled slot, locked = locked slot, optimizer decides = empty slot; fused and
optimizer-decides slots have the animated glow behind them (none with reduced motion: frame 0).  All art belongs to its respective rights holders.
