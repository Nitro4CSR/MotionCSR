# Help and common questions

## Starting

### The page does not open

Check that the Motion CSR window is open and says the server is running. Then press **Open in browser** there. If it says that the address is already in use, enter another port, for example 4445, and press **Apply**.

### Why does it ask for my Player ID?

The game's own service only hands out car data to players, so Motion CSR needs your ID to download it. You find it in the settings of CSR2. It is saved on your device, sent only to the game's own service, and never shown in the web page.

### Can I use it on my phone?

Yes, in two ways:

- Install the Android app. It calculates on the phone.
- Run Motion CSR on your computer, click the address at the top left and choose **Network**. Then open the address shown there on your phone. Both must be in the same home network.

On Windows and Linux, a question about the firewall can appear the first time. Allow it, or your phone cannot connect. On a Mac you may be asked for your password.

## Cars and game data

### A car is missing

New cars appear after a game data update. Open **Simulation settings** and press **Update** there. If the car is still missing, check that no filter is active in the search box and that the switch above it is on **All cars**.

### What does "data incomplete" mean?

The car is already in the game files, but the game has not published all of its values yet. Results for it can still change. It normally goes away with a later update.

### Which game version is used?

You see it under **Simulation settings**. **Current** is the version on Google Play and **Fallback** the one before it. Keep both ticked: the older one only fills in what the newer one does not have.

## Runs and results

### No result was found

Your limits probably rule out every setup. A PP limit that is too low or a minimum stage that is too high are typical reasons. Press **Reset** next to "Upgrades & fusions", clear the rating limits and try again.

### It takes very long

See [Speed and performance](performance.md). **Finish now** gives you the best result so far at any time.

### My time in the game is slower

See [If your time in the game is slower](results.md#if-your-time-in-the-game-is-slower).

### Why does the time not fall any further, although others are faster?

Check the E.C. level, the grant source and the upgrade limits. They must match the car the other time was driven with. Also make sure that the track condition is set to **Dry**.

### Does it change anything in the game?

No. Motion CSR is a calculator that runs beside the game. It does not change the game or your profile, and it does not press anything for you: you drive every race yourself. It only downloads car data from the game's servers.

## Something is broken

Please report it on [GitHub](https://github.com/Nitro4CSR/MotionCSR/issues). Mention the car, the goal and what you expected to happen. A screenshot of the page helps a lot.

If you write your own tools, the [HTTP API](api.md) page describes how to use Motion CSR from a program.
