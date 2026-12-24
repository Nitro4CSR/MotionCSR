# Reading a result

A result has everything you need to repeat the run in the game. Work through it from top to bottom.

## The time

The large number is the time the game will show, rounded to three decimals. The exact value is below it.

The small labels tell you more about the run:

| Label | Meaning |
|---|---|
| `30 FPS · phase 1` | The timing the run was calculated for. See [Phases](#phases) |
| `casual` or `competitive` | The race type you chose |
| `tune proven` | No other tune is faster with this build, launch and shift pattern |
| `tune best found` | The best tune found, but without that proof |
| `stopped early` | You pressed **Finish now**, so there may be a better result |

If the community has a world record for the car, it is shown beside your result.

## Build

The stage of each upgrade, and the fusion parts in each stage. `S5 3/5` means: in stage 5, three of the five slots are fused. "Fully fused" at the bottom means every slot is filled.

## Tune

Set these three values in the game's tuning screen, exactly as shown:

- **Nitrous:** power and duration.
- **Final drive**
- **Tyre pressure:** acceleration and grip.

## Launch

The table shows when to press and release the throttle **before** the green light. Times are given in frames: **60 frames are one second**, and frame 0 is the green light. So frame -96 is 1.6 seconds before green.

An example:

| Frame | Action | What you do |
|---|---|---|
| -128 | Throttle on | Press about 2.1 seconds before green |
| -96 | Throttle off | Let go 1.6 seconds before green |
| -12 | Throttle on | Press again 0.2 seconds before green |
| 0 | Green | The car starts |

The RPM column shows where the needle is at that moment, which makes the timing easier to check.

## Shift pattern

When to shift and when to use the nitrous after green. You can go by the time, the RPM or the speed; they all describe the same moment. Many players find the RPM easiest to follow.

The nitrous row is highlighted. "Nitrous in 3rd" means: press it while you are in third gear.

> **Too hard to hit?** Set a **Shift margin** of 2 or 3 frames on the left and optimize again. The new pattern leaves you more time before the redline.

## Dyno data

Compares this run with the game's own dyno. The dyno column should match what you see in the game after setting the build and tune. If it does not, check that the car's upgrades, fusions, E.C. level and tune are the same.

## Phases

The game draws 30 pictures per second but calculates the race 60 times per second. Because of that, your button presses only count on every second frame. Which ones, the odd or the even frames, is called the **phase**.

- In **casual** races, such as test runs, it is always phase 1.
- In **competitive** races the game sets it randomly, and you cannot choose it.

For competitive races Motion CSR calculates both and shows the faster one. The time of the other phase is written below the result.

## If your time in the game is slower

1. **Compare the dyno.** If the game's dyno numbers differ from the ones shown, the car is not set up the same.
2. **Check the launch.** Starting at a different RPM is the most common reason.
3. **Check the shifts.** Compare one gear after the other, or rebuild your run in **Tweakers Paradise** to see what a late shift costs.
4. **Check the race type.** A competitive result can be for a phase that a test run never has.
