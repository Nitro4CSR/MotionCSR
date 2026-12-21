<div align="center">

<img src="docs/app-icon.svg" alt="Motion CSR app icon" width="180" height="180">

# Motion CSR

**A fast, exact CSR2 drag race optimizer with a browser interface.**

Pick a car and a goal, and Motion CSR finds the build, the tune, the launch and the full shift pattern for the best time the game's own physics allow.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/nitro-pink-dark.webp">
  <img alt="Motion CSR showing an optimized quarter mile for the Koenigsegg CC850" src="docs/screenshots/nitro-pink-light.webp">
</picture>

<sub>The screenshots follow your GitHub theme: switch GitHub between light and dark to see both.</sub>

</div>

> [!NOTE]
> The source code is not published yet. This repository will hold it; star or watch it to hear when it lands.

## What it does

- **Exact race simulation.** A native Rust reimplementation of the game's race physics, bit-identical to the game, at the game's real 30 FPS input timing (60 FPS legacy model too).
- **Full optimization.** Upgrade stages and fusion parts, final drive, nitrous and tyre tune, launch RPM and timing, every gear change and the nitrous moment, searched together instead of one at a time.
- **Proven results.** Each result says how it was found; where the search is exhaustive, the tune is marked proven optimal.
- **Your car as it is.** Crate or shop cars, Elite Custom (E.C.) levels, rarity and super rarity, fusion slots you have already filled or locked, auto or manual launch, casual or competitive races, and track conditions.
- **Always current.** Game data (cars, names, pricing, tuning and fusion data) updates itself from the game's own sources, with the previous release kept as a fallback. Cars whose data is still incomplete are marked as such.
- **Instant repeats.** Results are cached, and cars that race identically share them.
- **Use it anywhere.** Windows, Linux, macOS (Intel and Apple Silicon) and Android, all from the same Rust engine. Open the interface on your phone over your home network, or script it through the built-in HTTP API.

## Themes

Twelve built-in themes, each with a light and a dark version (Auto follows your system). Try them in the web demo: the real interface with eight sample cars, where the theme and the light/dark mode sit at the top right. The demo is only a visual showcase; it does not run the optimizer, and its results are made up.

<p align="center">
  <a href="https://nitro4csr.github.io/MotionCSR-demo/"><img src="docs/web-demo.svg" alt="Try the web demo" height="52"></a>
</p>

## Donate

Motion CSR is free. If it saves you time on the strip, you can support its development here or with the **Donate** button in the app.

<p align="center">
  <a href="https://github.com/sponsors/Nitro4CSR"><img src="docs/donate/github-sponsors.svg" alt="Donate with GitHub Sponsors" height="52"></a>&nbsp;
  <a href="https://buymeacoffee.com/nitro4csr"><img src="docs/donate/buy-me-a-coffee.svg" alt="Donate with Buy Me a Coffee" height="52"></a>&nbsp;
  <a href="https://ko-fi.com/nitro4csr"><img src="docs/donate/ko-fi.svg" alt="Donate with Ko-fi" height="52"></a>&nbsp;
  <a href="https://www.paypal.com/donate/?hosted_button_id=DBV6888FKQQJ8"><img src="docs/donate/paypal.svg" alt="Donate with PayPal" height="52"></a>
</p>

## Disclaimer

Motion CSR is an independent fan project. It is not affiliated with, endorsed by or connected to NaturalMotion, Zynga or CSR Racing 2. All game names and data belong to their respective owners.
