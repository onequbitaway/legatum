## 2026-11-29: A recorder must keep the orders `Session::step` resolved, not the brains' orders (#587)

- **Cause.** `Session::step` adds a `RangedAttack` for each unit on `StandingOrder::AutoFire` (an occupation-locked ranged unit gets it from `rules/occupation.rs::hold_locked_units`). `crates/sim/src/runner.rs` built its tape from the brains' orders, so the tape missed these shots and did not replay.
- **Evidence.** In 8-empire Proxy v7 runs on `fc197c2b`, 57 and 52 of 1,024 tapes diverged; `--determinism` passed, because both plays missed the same shots. Game 14 of `--proxy 0 --rotate-proxy --proxy-version 7 --barbarians true`, seed 7100001, diverged at turn 232; with the one missing shot added, it replayed.
- **What changed.** `Session::last_orders` returns the orders the last `step` resolved, and the runner records them. Test: `runner::tests::proxy_tape_with_automatic_shots_replays`.
- **Rule.** Any code that records a tape next to `Session::step` records `Session::last_orders`, and a replay check of the tape (`check_tape`) is the test, not `--determinism`.
