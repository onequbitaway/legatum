#!/bin/bash
# Pilot for #577, option B: Hard on the current master against the scripted test opponents.
# Measurement only. Run from the repository root after:
#   cargo build --release -p legatum-sim --bin legatum-sim --example rush_ladder
set -u
SIM=./target/release/legatum-sim
OUT=${OUT:-/tmp/legatum-pilot/runs}
T=${THREADS:-16}
mkdir -p "$OUT"
for seed in 7100001 9100001; do
  set_name=$([ "$seed" = 7100001 ] && echo std || echo heldout)
  for opp in proxy6 proxy7 rush; do
    $SIM --players 2 --map-size small --duel-matrix --difficulty hard --duel-opponent $opp \
      --games 2420 --seed $seed --threads $T --label pilot-duel-$opp-$set_name --out-dir "$OUT"
  done
  $SIM --players 8 --proxy 0 --rotate-proxy --proxy-version 7 --proxy-start peace --barbarians true \
    --difficulty hard --games 1024 --seed $seed --threads $T --label pilot-8p-proxy7-$set_name --out-dir "$OUT"
  RAYON_NUM_THREADS=$T ./target/release/examples/rush_ladder --arm hard --mode rush --players 6 --turns 100 \
    --games 600 --seed $seed --out "$OUT/pilot-rusher-$set_name.jsonl"
done
RAYON_NUM_THREADS=$T ./target/release/examples/rush_ladder --arm hard --mode duel --players 6 --turns 100 \
  --games 600 --seed 7100001 --out "$OUT/pilot-ordinary-std.jsonl"
