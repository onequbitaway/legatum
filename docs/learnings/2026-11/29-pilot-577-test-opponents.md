## 2026-11-29: Proxy v6 no longer stands in for the designer; simulator tapes miss automatic shots

- **Context.** Proxy v6 was the main scripted AI test from 2026-10-06 (`docs/sim-results/ai-quality/README.md`). The rules and Hard changed many times since then.
- **Evidence (#577 pilot, `docs/sim-results/ai-quality/pilot-577/`, commit `fc197c2b`, rules 70).**
  - Hard scores 72.7% and 74.0% (held out) against Proxy v6 in 2,420 1-against-1 games each. On 2026-10-06 it scored 24.9%. The designer won 20 of 20 finished games against Hard from 2026-10-27 to 2026-11-21.
  - Proxy v7 still beats Hard: Hard scores 42.3% and 43.6%.
  - In 8-empire games, Proxy v7 wins 1.5% to 1.7%. That test cannot show a gain.
  - Egypt is the weakest Hard faction against Proxy v7 (29% to 31%). The last all-Hard census (rules 67) is from before #475 cut the Nile Food bonus (rules 69), so do not compare the two.
- **Rule.** Before a scripted test player gates a change, check that it still gives the human result that it stands in for. Use Proxy v7 in 1-against-1 games, not Proxy v6 or the 8-empire test, as the scripted stand-in until the human test positions are measured again.
- **Simulator tapes.** `crates/sim/src/runner.rs` records the brains' orders, but `Session::step` also adds a shot for each occupation-locked ranged unit on `AutoFire`. Tapes from `--tape-out`, `--analyze` and the Proxy benchmark then do not replay (57 and 52 of 1,024 8-empire Proxy v7 games). `--determinism` passes, because both plays miss the same shots. App game records are not affected.
