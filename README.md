<div align="center">

# Motion CSR

**A fast, exact CSR2 drag race optimizer with a browser interface.**

Pick a car and a goal, and Motion CSR finds the build, the tune, the launch and the full shift and nitrous pattern for the best time the game's own physics allow.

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

Twelve built-in themes, each with a light and a dark version (Auto follows your system). Click a picture for the full size.

<table>
<tr>
<td align="center" width="33%">
<a href="docs/screenshots/nitro-pink-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/nitro-pink-dark.webp">
<img alt="Nitro Pink theme" src="docs/screenshots/nitro-pink-light.webp">
</picture></a><br><sub><b>Nitro Pink</b> · <a href="docs/screenshots/nitro-pink-light.webp">light</a> · <a href="docs/screenshots/nitro-pink-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/ambitious-blue-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/ambitious-blue-dark.webp">
<img alt="Ambitious Blue theme" src="docs/screenshots/ambitious-blue-light.webp">
</picture></a><br><sub><b>Ambitious Blue</b> · <a href="docs/screenshots/ambitious-blue-light.webp">light</a> · <a href="docs/screenshots/ambitious-blue-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/bonk-red-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/bonk-red-dark.webp">
<img alt="Bonk Red theme" src="docs/screenshots/bonk-red-light.webp">
</picture></a><br><sub><b>Bonk Red</b> · <a href="docs/screenshots/bonk-red-light.webp">light</a> · <a href="docs/screenshots/bonk-red-dark.webp">dark</a></sub>
</td>
</tr>
<tr>
<td align="center" width="33%">
<a href="docs/screenshots/race-gold-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/race-gold-dark.webp">
<img alt="Race Gold theme" src="docs/screenshots/race-gold-light.webp">
</picture></a><br><sub><b>Race Gold</b> · <a href="docs/screenshots/race-gold-light.webp">light</a> · <a href="docs/screenshots/race-gold-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/monochrome-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/monochrome-dark.webp">
<img alt="Monochrome theme" src="docs/screenshots/monochrome-light.webp">
</picture></a><br><sub><b>Monochrome</b> · <a href="docs/screenshots/monochrome-light.webp">light</a> · <a href="docs/screenshots/monochrome-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/feeps-turquoise-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/feeps-turquoise-dark.webp">
<img alt="Feeps Turquoise theme" src="docs/screenshots/feeps-turquoise-light.webp">
</picture></a><br><sub><b>Feeps Turquoise</b> · <a href="docs/screenshots/feeps-turquoise-light.webp">light</a> · <a href="docs/screenshots/feeps-turquoise-dark.webp">dark</a></sub>
</td>
</tr>
<tr>
<td align="center" width="33%">
<a href="docs/screenshots/crow-black-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/crow-black-dark.webp">
<img alt="Crow Black theme" src="docs/screenshots/crow-black-light.webp">
</picture></a><br><sub><b>Crow Black</b> · <a href="docs/screenshots/crow-black-light.webp">light</a> · <a href="docs/screenshots/crow-black-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/caramel-orange-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/caramel-orange-dark.webp">
<img alt="Caramel Orange theme" src="docs/screenshots/caramel-orange-light.webp">
</picture></a><br><sub><b>Caramel Orange</b> · <a href="docs/screenshots/caramel-orange-light.webp">light</a> · <a href="docs/screenshots/caramel-orange-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/hazard-green-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/hazard-green-dark.webp">
<img alt="Hazard Green theme" src="docs/screenshots/hazard-green-light.webp">
</picture></a><br><sub><b>Hazard Green</b> · <a href="docs/screenshots/hazard-green-light.webp">light</a> · <a href="docs/screenshots/hazard-green-dark.webp">dark</a></sub>
</td>
</tr>
<tr>
<td align="center" width="33%">
<a href="docs/screenshots/slow-brown-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/slow-brown-dark.webp">
<img alt="Slow Brown theme" src="docs/screenshots/slow-brown-light.webp">
</picture></a><br><sub><b>Slow Brown</b> · <a href="docs/screenshots/slow-brown-light.webp">light</a> · <a href="docs/screenshots/slow-brown-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/chrome-violet-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/chrome-violet-dark.webp">
<img alt="Chrome Violet theme" src="docs/screenshots/chrome-violet-light.webp">
</picture></a><br><sub><b>Chrome Violet</b> · <a href="docs/screenshots/chrome-violet-light.webp">light</a> · <a href="docs/screenshots/chrome-violet-dark.webp">dark</a></sub>
</td>
<td align="center" width="33%">
<a href="docs/screenshots/toxic-violet-dark.webp"><picture>
<source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/toxic-violet-dark.webp">
<img alt="Toxic Violet theme" src="docs/screenshots/toxic-violet-light.webp">
</picture></a><br><sub><b>Toxic Violet</b> · <a href="docs/screenshots/toxic-violet-light.webp">light</a> · <a href="docs/screenshots/toxic-violet-dark.webp">dark</a></sub>
</td>
</tr>
</table>

## Donate

Motion CSR is free. If it saves you time on the strip, you can support its development here or with the **Donate** button in the app.

<p align="center">
  <a href="https://github.com/sponsors/Nitro4CSR"><img src="docs/donate/github-sponsors.svg" alt="Donate with GitHub Sponsors" height="52"></a>&nbsp;
  <a href="https://buymeacoffee.com/nitro4csr"><img src="docs/donate/buy-me-a-coffee.svg" alt="Donate with Buy Me a Coffee" height="52"></a>&nbsp;
  <a href="https://www.paypal.com/donate/?hosted_button_id=DBV6888FKQQJ8"><img src="docs/donate/paypal.svg" alt="Donate with PayPal" height="52"></a>
</p>

## Disclaimer

Motion CSR is an independent fan project. It is not affiliated with, endorsed by or connected to NaturalMotion, Zynga or CSR Racing 2. All game names and data belong to their respective owners.
