# Usage guide

Motion CSR finds the fastest way to race a car in CSR2: which upgrades and fusions to fit, how to tune it, how to launch it and when to shift. You pick a car, press one button and copy the result into the game.

## Your first run

1. **Pick a car.** Type part of its name into the search box on the left and click the car.
2. **Pick a goal.** For most cars that is the **1/2 mile time** (tiers 4 and 5) or the **1/4 mile time** (tiers 1 to 3).
3. **Press Optimize.** The best time found so far shows up while it is still searching.
4. **Copy the result into the game.** Fit the build, set the tune, then follow the launch and shift tables.

Everything else on the page is optional. If you leave it alone, Motion CSR assumes that you can fit every upgrade and every fusion part, and chooses the rest for you.

> **Good to know:** how long a run takes depends on your computer or phone. See [Speed and performance](performance.md).

## Finding a car

The search looks for car names, makers and tiers. `supra`, `ferrari` and `t5` all work, and so do combinations such as `ferrari t5`.

### Tags

Next to each car you see short tags:

| Tag | Meaning |
|---|---|
| `T1` to `T5` | The tier |
| `EV` | Electric car |
| `LND` | Legends car |
| `ET` | Elite Tuner car |
| `EC` | The car has Elite Customs (E.C.) levels |
| `PS from EC` | The car gets purple stars from a certain E.C. level on. Hover over the tag to see which |
| `6.9.0 OTA1` | A new car, and the game version that brought it |

### Filtering by tag

Type a minus sign and a tag to see only cars with that tag:

| You type | You get |
|---|---|
| `-ET` | All Elite Tuner cars |
| `-ET supra` or `supra -ET` | Elite Tuner cars with "supra" in the name |
| `-EC -T5` | Tier 5 cars that have E.C. levels |
| `-PS from EC` | Cars that get purple stars from E.C. |

Upper and lower case do not matter. If no tag has that name, the text is searched for like any other word.

### New cars and names

**All cars / New cars** switches between every car and only those the game lists as new. The menu beside it changes how names are written: short, medium (as in your garage) or long.

## Goal and car state

Set these to match the car in your garage.

- **Goal:** what should be as good as possible. A race time, a sprint such as 0–60 mph, or a trap speed.
- **Grant source:** how you got the car. **Crate / Event** for cars from crates, events and rewards, **Shop** for cars bought in the shop. It can change which fusion slots the car has.
- **E.C. level:** the car's Elite Customs level. Cars without E.C. show 0.
- **Restoration:** only shown for cars that can be restored.
- **Launch:** choose **Manual** only if the race has the launch button. Otherwise leave it on **Auto**.
- **Race type:** **Casual** for test runs, **Competitive** for leaderboard runs, online races and showdowns.

## Upgrades and fusions

You only need this part if you cannot, or do not want to, fit everything.

### Choosing stages

Every upgrade has a **Min** and a **Max**. The optimizer only uses stages between the two.

- You own nothing above stage 5: set Max to **S5**.
- You have already fitted stage 6 and want to keep it: set Min to **S6**.

The **All upgrades** slider at the top sets all seven upgrades at once.

### Fusion slots

Click a slot to change what may happen with it:

| Look | Meaning |
|---|---|
| Empty slot | The optimizer decides |
| Padlock | Locked: it stays empty |
| Filled slot | Must be fused |

Fusion parts always fill a stage from left to right, as in the game. So if you mark the third slot as fused, the two before it are fused as well.

**All fusion slots** sets every slot at once, and **Reset** puts the whole section back to the start.

## More options

### Tune search range

Limits which tunes may be used. Put both ends of a slider on the same value to fix that setting. The small note below a name, for example `Nos S2+`, is the upgrade the game needs before you can tune it.

### Track condition

Simulates rain and the hypermods that reduce its effect. Leave it on **Dry** unless you want to know how a wet track would change the time.

### Rating limits

For races with a PP or EVO limit. Enter the highest value allowed and the optimizer looks for the fastest car within it.

### Shift margin

The fastest shifts often sit right at the redline, where a tiny delay costs you the run. A margin of 2 or 3 frames keeps each shift a little earlier. That is easier to drive and costs only a little time.

## While it runs

- **Finish now** stops the search and gives you the best result so far.
- **Cancel** stops it without a result.
- **Queue** replaces the Optimize button during a run. Press it to line up the next one.
- **Recent runs** keeps your earlier results. Click one to open it again.

## Tweakers Paradise

A place to try your own ideas. Choose the upgrades, tune, launch and shifts yourself and see at once what time they give. It never changes your choices.

Open it from a result to start with that exact setup. That is a good way to see what happens if you shift a little late.

## Settings

- **Simulation settings** (top right): the frame rate, how many processor threads to use, and the game data. Leave the frame rate on **Default (30)**: that is how the game runs.
- **Game data:** updates by itself when Motion CSR starts. **Update** in Simulation settings checks again right away. **Current** is the version on Google Play, **Fallback** the one before it.
- **Theme:** the colours, and light or dark mode.
- **Connection** (the address at the top left): choose **Network** to open Motion CSR on other devices in your home network, such as your phone.

## Next

- [Reading a result](results.md): how to drive what Motion CSR found.
- [Speed and performance](performance.md): why some runs take longer, and how to make them faster.
- [Help and common questions](help.md)
