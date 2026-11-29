# Pilot for #577: Hard on the current rules (option B)

Measurement only. This pilot does not change how Hard plays, the rules or the pinned games.

- Commit: `fc197c2b` (`RULES_VERSION` 70), 2026-11-29.
- Machine: an 18-core Apple laptop, 16 threads.
- Each run is deterministic. The same commit and the same command give the same results (`run.sh`).
- Score of Hard in a 1-against-1 game: win 1, draw 1/2, loss 0. Brackets give the 95% interval.
- "Held out" means the seeds 9100001 and up. The main seeds are 7100001 and up.

## Results

| Test | Games | Result for Hard | Older number (older rules) |
|---|---|---|---|
| Proxy v6, 1 against 1, Small map | 2,420 + 2,420 held out | **72.7%** [70.9, 74.4]; held out **74.0%** [72.3, 75.8] | 24.9% (2026-10-06); 44.1% (2026-10-07) |
| Proxy v7 (the conqueror), 1 against 1 | 2,420 + 2,420 | **42.3%** [40.3, 44.2]; held out **43.6%** [41.7, 45.6] | 30.8% (2026-10-07) |
| Full-game Rush opening, 1 against 1 | 2,420 + 2,420 | **91.1%** [89.9, 92.2]; held out **92.0%** [90.9, 93.1] | 83.8% (2026-10-06) |
| Proxy v7 in 8-empire games (the Proxy's win rate; lower is better for Hard) | 1,024 + 1,024 | Proxy wins **1.5%** [0.9, 2.4]; held out **1.7%** [1.0, 2.6]. An equal share is 12.5%. | none |
| Scripted rusher, 6 empires, to turn 100: Hard loses its capital | 600 + 600 | **72.3%** [68.6, 75.8]; held out **76.7%** [73.1, 79.9] | 66.0% (2026-11-26, other seeds) |
| Same, without the rusher | 600 | Hard loses its capital in **14.3%** [11.8, 17.4] | none |

The 1-against-1 runs play all 121 ordered pairs of the 11 factions, 10 times, from both seats. The older numbers come from older rules and other faction lists, so they are not paired comparisons.

The Proxy code was refactored on the same day (#555). On the commit before #555 (`79e23ece`), the first 242 games against Proxy v6 and against Proxy v7 are identical to this run (seed, turns, outcome, winners, captures). The refactor did not change the proxies.

Army of the measured Hard seat at turn 20 (6-empire games, all seats Hard):

| Game | Mean units | Seats with 1 unit or fewer |
|---|---|---|
| Ordinary game | 2.10 | 14.5% |
| Rusher from turn 12 | 2.09 to 2.12 | 10.2% to 10.8% |

These are games between computer players. The 58% number in #576 came from public games with a human. The two numbers do not measure the same games.

## What the results show

1. **Proxy v6 no longer stands in for the designer.** Hard now beats Proxy v6 in about 3 of 4 games. The designer won 20 of 20 finished games against Hard from 2026-10-27 to 2026-11-21. A test opponent must first give the result that it stands in for (`docs/learnings.md`).
2. **Proxy v7 is the most useful of the three test players.** It still wins 57% to 58% of its 1-against-1 games against Hard. Its median win is at turn 114 to 116.
3. **The 8-empire Proxy v7 test cannot show a gain.** With 7 Hard rivals, Proxy v7 wins 1.5% to 1.7% of games.
4. **An early rush still takes most capitals.** Against the scripted rusher, Hard loses its capital by turn 100 in 72% to 77% of games. Without the rusher, Hard loses it in 14%.
5. **Egypt and Rome are the weakest Hard factions against the test players.**
   - Rome scores 38% to 43% against Proxy v6, and 53% to 63% against the Rush opening.
   - Egypt scores 29% to 31% against Proxy v7.
   - The last all-Hard census (rules 67, `docs/sim-results/2026-11-28-census-eleven-factions-rules67.md`) is from before #475 cut Egypt's Nile Food bonus to +50% (rules 69). It does not compare with this run.

Per-faction scores for each run are in `summary.json`.

## What the results do not show

- They do not measure Hard against humans. The test positions from the designer's games need private data. Only the maintainer can run them (see below).
- The older numbers come from older rules. A change from an older number is not a measured gain.

## For the maintainer: the test positions

Run the current Hard on the private test positions (`tools/hill-climb/README.md`):

```sh
tools/sim/build-slot.sh -- cargo build --release -p legatum-sim --example hill_suite
python3 tools/hill-climb/suite.py --engine master=target/release/examples/hill_suite \
    --cells /path/to/private/cells.json --out /path/to/private/runs/rebaseline-fc197c2b \
    --salts 96 --threads 16 --set all
```

Then:

1. Mark the positions where the current Hard stops the human plan in 15% to 85% of runs. Do this before you test any change.
2. Keep the other positions as warning checks.
3. Show the held-out positions only as totals.

## A bug found during the pilot

The simulator's own order recordings do not replay when an occupation-locked ranged unit fires automatically.

- `rules/occupation.rs::hold_locked_units` gives a locked ranged unit `StandingOrder::AutoFire`.
- `Session::step` (`crates/wasm/src/session.rs`) adds a ranged attack for that unit, resolves the turn, and records the orders that it resolved.
- `crates/sim/src/runner.rs` records the orders of the brains in its own tape. These orders do not include the automatic shot.
- A tape from `--tape-out`, `--analyze` or the Proxy benchmark then diverges on replay. In the 8-empire Proxy v7 runs, 57 of 1,024 games (main seeds) and 52 of 1,024 games (held out) did not replay. The analysis of these games was skipped.
- With the missing shot added, game 14 of the main 8-empire run (seed 7100015) replays exactly from its divergent turn (turn 232).
- The `--determinism` check passes, because both plays miss the same shots.
- 0 of 256 all-Hard 8-empire games diverged.
- Game records from the app are not affected, because `Session::step` records the orders that it resolved.

The win rates in this report do not use the tapes, so the bug does not change them.

## Files

- `run.sh`: the exact commands.
- `analyse.py`: makes `summary.json` from the raw runs.
- `summary.json`: the results, with per-faction scores.
- `games.jsonl.gz`: one row per game.

The raw runner JSON is about 130 MB for each 1-against-1 run, so it is not in Git. `run.sh` makes it again.
