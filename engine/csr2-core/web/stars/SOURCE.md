# Rarity star textures

Used by the web UI's animated rarity stars (`RStars` in `../index.html`), served at `/stars/*.png`
and embedded in the launcher at build time.

Source: "CSR2 6.8.0 animated rarity stars, shape-locked outline v9" (research prototype), built from
the CSR2 6.8.0 Unity bundle `assets_csr2ui_events_common_resources.ASTC.417`. These are the 4x
reconstructed textures (`assets/upscaled/` of that prototype), byte-identical to the ones embedded
in its v9 offline HTML:

| File | Prototype file | Size |
|---|---|---|
| `gold.png` | `gold-star.png` | 256x256 |
| `purple.png` | `purple-star.png` | 268x256 |
| `empty.png` | `empty-star.png` (unfilled place, drawn at alpha 0.18) | 216x200 |
| `glint.png` | `lensflare-spark.png` (idle glints) | 512x512 |
| `outline-motion.png` | `purple-outline-motion-96frames.png` (16 columns = game frames, 6 rows = in-between tiles) | 2048x768 |

The UI shows the prototype's idle state without its reveal (the pop-in on first appearance), drawn
the same way: gold stars still, purple stars with the travelling outline (16 frames at 10 FPS,
start frames 0, 11, 6, 15, 8, additive at 0.352941, smooth through the 96-frame atlas), and a
lens-flare glint on a random star of either colour every 4-8 s (first after 4-9 s). The only
differences: it keeps animating when the system asks for reduced motion, unfilled places are
tinted with the text colour on light themes, and a row gets its canvas only while it is on screen.
