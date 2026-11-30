//! Train and measure the learned decision heads (`legatum_ai::heads`) in 1-against-1 games.
//!
//! heads_es eval  [--weights FILE] --opp proxy7|hard|rush [--games N] [--seed S] [--out FILE]
//! heads_es exploit --out DIR [--gens N] [--pairs K] [--games G] [--sigma S] [--lr L] [--seed S]
//! heads_es train --out DIR [--gens N] [--pairs K] [--games G] [--sigma S] [--lr L]
//!                [--seed S] [--val-games V] [--val-every E] [--init FILE]
//!
//! Games follow the simulator's duel matrix (`legatum-sim --duel-matrix`): game `i` plays the
//! ordered faction pair `(i / 2) mod 121` on seed `S + i / 2` on a Small map with barbarians,
//! and side A (the measured Hard) sits in seat `i mod 2`. Without `--weights`, side A is plain
//! Hard, so its games equal the simulator's.
//!
//! Training is evolution strategies with antithetic pairs: every candidate plays the same
//! games of a generation (two thirds against Proxy v7, a sixth each against plain Hard and the
//! full-game Rush opening), the fitness of a game is its score (win 1, draw 1/2, loss 0) plus
//! 0.1 times side A's final VP share, and Adam steps along the rank-weighted noise. The
//! weights stay near the starting point (keep Hard's order) through a pull toward it.

use legatum_ai::heads::{HeadStats, HeadWeights, HeadsBrain};
use legatum_ai::openings::{Opening, OpeningBrain, OpeningPolicy};
use legatum_ai::{HumanPlaybookV7Brain, ProxyTune, ScriptedBrain};
use legatum_core::{AiDifficulty, Faction, GameSetup, PlayerId, scoring};
use legatum_wasm::session::{BrainKind, Session, brain_seed};
use rayon::prelude::*;
use serde_json::json;
use std::io::Write;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opp {
    Proxy7,
    Hard,
    Rush,
    /// Proxy v7 with changed numbers (an exploiter candidate).
    Tuned(ProxyTune),
}

impl Opp {
    fn parse(s: &str) -> Opp {
        match s {
            "proxy7" => Opp::Proxy7,
            "hard" => Opp::Hard,
            "rush" => Opp::Rush,
            _ => panic!("--opp must be proxy7, hard or rush"),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Opp::Proxy7 => "proxy7",
            Opp::Hard => "hard",
            Opp::Rush => "rush",
            Opp::Tuned(_) => "proxy7-tuned",
        }
    }
}

/// Side A's Hard settings when `--gene name=value` changes any (no learned weights).
static SIDE_A: std::sync::OnceLock<Option<legatum_ai::AiParams>> = std::sync::OnceLock::new();

fn side_a_params(args: &[String]) -> Option<legatum_ai::AiParams> {
    let genes: Vec<&String> = args
        .windows(2)
        .filter(|w| w[0] == "--gene")
        .map(|w| &w[1])
        .collect();
    if genes.is_empty() {
        return None;
    }
    let mut value = serde_json::to_value(legatum_ai::AiParams::builtin()).expect("params json");
    for kv in genes {
        let (k, v) = kv.split_once('=').expect("--gene name=value");
        let d = value["decisions"].as_object_mut().expect("decisions");
        assert!(d.contains_key(k), "unknown gene {k}");
        d.insert(
            k.into(),
            json!(v.parse::<i64>().expect("integer gene value")),
        );
    }
    let p: legatum_ai::AiParams = serde_json::from_value(value).expect("params");
    p.validate().expect("valid params");
    Some(p)
}

#[derive(Clone, Debug)]
struct GameResult {
    score: f64,
    vp_share: f64,
    turns: u32,
    panicked: bool,
    /// The first city side A lost, when `probe` is set.
    first_loss: Option<serde_json::Value>,
}

/// One duel-matrix game. `weights` None keeps side A as plain Hard.
fn play(
    idx: u64,
    seed_base: u64,
    opp: Opp,
    weights: Option<&HeadWeights>,
    stats: Option<Arc<HeadStats>>,
    probe: bool,
) -> GameResult {
    let all = Faction::ALL;
    let n = all.len() as u64;
    let cell = (idx / 2) % (n * n);
    let (fa, fb) = (all[(cell / n) as usize], all[(cell % n) as usize]);
    let seat_a = (idx % 2) as usize;
    let seed = seed_base.wrapping_add(idx / 2);
    let mut setup = GameSetup::all_ai(seed);
    setup.players.truncate(2);
    (setup.width, setup.height) = (40, 26);
    setup.players[seat_a].faction = fa;
    setup.players[1 - seat_a].faction = fb;
    for p in &mut setup.players {
        p.difficulty = AiDifficulty::Hard;
    }
    setup.barbarians = true;
    let (a, b) = (PlayerId(seat_a as u8), PlayerId((1 - seat_a) as u8));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut s = Session::new(&setup, |_| BrainKind::Scripted);
        s.history = None;
        if weights.is_none()
            && let Some(params) = SIDE_A.get().and_then(Option::as_ref)
        {
            let brain =
                ScriptedBrain::with_params(fa, brain_seed(seed, a), a, AiDifficulty::Hard, params);
            s.replace_brain(a, Box::new(brain));
        }
        if let Some(w) = weights {
            let inner =
                ScriptedBrain::with_difficulty(fa, brain_seed(seed, a), a, AiDifficulty::Hard);
            s.replace_brain(a, Box::new(HeadsBrain::new(inner, w.clone(), stats)));
        }
        match opp {
            Opp::Proxy7 => s.replace_brain(b, Box::new(HumanPlaybookV7Brain::default())),
            Opp::Tuned(tune) => s.replace_brain(b, Box::new(HumanPlaybookV7Brain::with_tune(tune))),
            Opp::Rush => {
                let base =
                    ScriptedBrain::with_difficulty(fb, brain_seed(seed, b), b, AiDifficulty::Hard);
                let mut brain = OpeningBrain::new(base, OpeningPolicy::builtin(Opening::Rush));
                brain.primitives_enabled = true;
                s.replace_brain(b, Box::new(brain));
            }
            Opp::Hard => {}
        }
        let mut first_loss = None;
        let mut cities_at = serde_json::Map::new();
        while !s.state.finished && s.state.turn <= 1200 {
            if probe && [25, 50, 75, 100].contains(&s.state.turn) {
                let n = |p: PlayerId| s.state.cities_of(p).count();
                cities_at.insert(s.state.turn.to_string(), json!([n(a), n(b)]));
            }
            let before = (probe && first_loss.is_none()).then(|| loss_snapshot(&s.state, a, b));
            let orders = s.ai_orders();
            s.step(&orders);
            if let Some(snap) = before {
                first_loss = snap.into_iter().find_map(|(id, info)| {
                    (s.state.cities.get(&id).map(|c| c.owner) != Some(a)).then(|| {
                        let mut info = info;
                        info["turn"] = json!(s.state.turn - 1);
                        info["razed"] = json!(!s.state.cities.contains_key(&id));
                        info
                    })
                });
            }
        }
        let st = &s.state;
        let team_a = st.player(a).team;
        let score = match st.winner {
            Some(t) if t == team_a => 1.0,
            Some(_) => 0.0,
            None => 0.5,
        };
        let va = scoring::vp_total(st, a) as f64;
        let vb = scoring::vp_total(st, b) as f64;
        let vp_share = if va + vb > 0.0 { va / (va + vb) } else { 0.5 };
        let first_loss = probe.then(|| json!({"first": first_loss, "cities_at": cities_at}));
        (score, vp_share, st.turn, first_loss)
    }));
    match run {
        Ok((score, vp_share, turns, first_loss)) => GameResult {
            score,
            vp_share,
            turns,
            panicked: false,
            first_loss,
        },
        Err(_) => GameResult {
            score: 0.0,
            vp_share: 0.0,
            turns: 0,
            panicked: true,
            first_loss: None,
        },
    }
}

/// Side A's cities at the start of a turn, with what defends them and what threatens them.
fn loss_snapshot(
    st: &legatum_core::GameState,
    a: PlayerId,
    b: PlayerId,
) -> Vec<(legatum_core::CityId, serde_json::Value)> {
    let military = |owner: PlayerId| {
        st.units
            .values()
            .filter(move |u| u.owner == owner && legatum_core::rules::is_military(u.kind))
    };
    let army_a = military(a).count();
    let army_b = military(b).count();
    let at_war = st.at_war(a, b);
    st.cities_of(a)
        .map(|c| {
            let within = |owner: PlayerId, d: i32| military(owner).filter(|u| u.pos.distance(c.pos) <= d).count();
            (
                c.id,
                json!({"capital": c.is_capital, "age": st.turn.saturating_sub(c.founded_turn),
                    "walls": c.walls_level > 0, "walls_breached": c.walls_breached_by.is_some(),
                    "walls_built": c.buildings.contains(&legatum_core::BuildingKind::Walls), "garrison": within(a, 1), "enemy_near": within(b, 2),
                    "army_a": army_a, "army_b": army_b, "at_war_before": at_war, "cities_a": st.cities_of(a).count(),
                    "hp": c.hp}),
            )
        })
        .collect()
}

fn arg(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

fn arg_or<T: std::str::FromStr>(args: &[String], flag: &str, default: T) -> T {
    arg(args, flag).map_or(default, |v| {
        v.parse().unwrap_or_else(|_| panic!("bad {flag}"))
    })
}

fn load_weights(path: &str) -> HeadWeights {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read weights"))
        .expect("weights JSON")
}

fn mean_ci(xs: &[f64]) -> (f64, f64, f64) {
    let n = xs.len() as f64;
    let m = xs.iter().sum::<f64>() / n;
    let var = xs.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (n - 1.0).max(1.0);
    let h = 1.96 * (var / n).sqrt();
    (m, m - h, m + h)
}

fn eval(args: &[String]) {
    let weights = arg(args, "--weights").map(|p| load_weights(&p));
    let mut opp = Opp::parse(&arg(args, "--opp").expect("--opp"));
    if let Some(path) = arg(args, "--tune") {
        opp = Opp::Tuned(
            serde_json::from_str(&std::fs::read_to_string(path).expect("read tune"))
                .expect("tune JSON"),
        );
    }
    let games: u64 = arg_or(args, "--games", 242);
    let seed: u64 = arg_or(args, "--seed", 7_100_001);
    let stats = Arc::new(HeadStats::default());
    let probe = args.iter().any(|a| a == "--probe");
    let results: Vec<(u64, GameResult)> = (0..games)
        .into_par_iter()
        .map(|i| {
            (
                i,
                play(i, seed, opp, weights.as_ref(), Some(stats.clone()), probe),
            )
        })
        .collect();
    if let Some(out) = arg(args, "--out") {
        let mut f = std::fs::File::create(out).expect("create --out");
        for (i, r) in &results {
            writeln!(
                f,
                "{}",
                json!({"idx": i, "seed": seed + i / 2, "seat_a": i % 2, "opp": opp.name(),
                "score": r.score, "vp_share": r.vp_share, "turns": r.turns, "panicked": r.panicked,
                "first_loss": r.first_loss})
            )
            .expect("write");
        }
    }
    let scores: Vec<f64> = results.iter().map(|(_, r)| r.score).collect();
    let (m, lo, hi) = mean_ci(&scores);
    let (u, c) = stats.snapshot();
    println!(
        "{} games vs {} seed {}: Hard score {:.1}% [{:.1}, {:.1}], panics {}, unit actions {:?}, city actions {:?}",
        games,
        opp.name(),
        seed,
        100.0 * m,
        100.0 * lo,
        100.0 * hi,
        results.iter().filter(|(_, r)| r.panicked).count(),
        u,
        c
    );
}

/// SplitMix64 with a Box-Muller normal, for the training noise only (never inside a game).
struct Noise(u64);
impl Noise {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn uniform(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        let (u1, u2) = (self.uniform(), self.uniform());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

fn to_weights(theta: &[f64]) -> HeadWeights {
    HeadWeights::from_flat(
        &theta
            .iter()
            .map(|x| (x * 1024.0).round() as i32)
            .collect::<Vec<_>>(),
    )
}

fn train(args: &[String]) {
    let out = arg(args, "--out").expect("--out DIR");
    std::fs::create_dir_all(&out).expect("create --out");
    let gens: usize = arg_or(args, "--gens", 60);
    let pairs: usize = arg_or(args, "--pairs", 16);
    let games: u64 = arg_or(args, "--games", 48);
    let sigma: f64 = arg_or(args, "--sigma", 0.3);
    let lr: f64 = arg_or(args, "--lr", 0.05);
    let pull: f64 = arg_or(args, "--pull", 0.002);
    let seed: u64 = arg_or(args, "--seed", 8_100_001);
    let val_games: u64 = arg_or(args, "--val-games", 242);
    let val_every: usize = arg_or(args, "--val-every", 5);
    let val_seed: u64 = arg_or(args, "--val-seed", 8_900_001);
    let start = arg(args, "--init").map_or_else(HeadWeights::keep, |p| load_weights(&p));
    let theta0: Vec<f64> = HeadWeights::keep()
        .to_flat()
        .iter()
        .map(|w| f64::from(*w) / 1024.0)
        .collect();
    let mut theta: Vec<f64> = start
        .to_flat()
        .iter()
        .map(|w| f64::from(*w) / 1024.0)
        .collect();
    let d = theta.len();
    let (mut m1, mut m2) = (vec![0.0; d], vec![0.0; d]);
    let (b1, b2, eps) = (0.9, 0.999, 1e-8);
    let mut noise = Noise(seed ^ 0x4845_4144_5345_5300);
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{out}/log.jsonl"))
        .expect("open log");
    let opp_of = |j: u64| match j % 6 {
        4 => Opp::Hard,
        5 => Opp::Rush,
        _ => Opp::Proxy7,
    };
    for g in 0..gens {
        let t0 = std::time::Instant::now();
        let noises: Vec<Vec<f64>> = (0..pairs)
            .map(|_| (0..d).map(|_| noise.normal()).collect())
            .collect();
        let candidates: Vec<HeadWeights> = noises
            .iter()
            .flat_map(|e| {
                let plus: Vec<f64> = theta.iter().zip(e).map(|(t, n)| t + sigma * n).collect();
                let minus: Vec<f64> = theta.iter().zip(e).map(|(t, n)| t - sigma * n).collect();
                [to_weights(&plus), to_weights(&minus)]
            })
            .collect();
        let base = g as u64 * games;
        let stats = Arc::new(HeadStats::default());
        let jobs: Vec<(usize, u64)> = (0..candidates.len())
            .flat_map(|c| (0..games).map(move |j| (c, j)))
            .collect();
        let results: Vec<(usize, GameResult)> = jobs
            .par_iter()
            .map(|&(c, j)| {
                (
                    c,
                    play(
                        base + j,
                        seed,
                        opp_of(j),
                        Some(&candidates[c]),
                        Some(stats.clone()),
                        false,
                    ),
                )
            })
            .collect();
        let mut fitness = vec![0.0; candidates.len()];
        let mut wins = vec![0.0; candidates.len()];
        for (c, r) in &results {
            fitness[*c] += (r.score + 0.1 * r.vp_share) / games as f64;
            wins[*c] += r.score / games as f64;
        }
        // Centered ranks in [-0.5, 0.5].
        let mut order: Vec<usize> = (0..fitness.len()).collect();
        order.sort_by(|&x, &y| fitness[x].partial_cmp(&fitness[y]).unwrap().then(x.cmp(&y)));
        let mut rank = vec![0.0; fitness.len()];
        for (r, &c) in order.iter().enumerate() {
            rank[c] = r as f64 / (fitness.len() - 1) as f64 - 0.5;
        }
        let mut grad = vec![0.0; d];
        for (k, e) in noises.iter().enumerate() {
            let diff = rank[2 * k] - rank[2 * k + 1];
            for (gi, n) in grad.iter_mut().zip(e) {
                *gi += diff * n / (2.0 * pairs as f64 * sigma);
            }
        }
        let step = (g + 1) as i32;
        for i in 0..d {
            m1[i] = b1 * m1[i] + (1.0 - b1) * grad[i];
            m2[i] = b2 * m2[i] + (1.0 - b2) * grad[i] * grad[i];
            let mh = m1[i] / (1.0 - b1.powi(step));
            let vh = m2[i] / (1.0 - b2.powi(step));
            theta[i] += lr * mh / (vh.sqrt() + eps) - pull * (theta[i] - theta0[i]);
        }
        let center = to_weights(&theta);
        std::fs::write(
            format!("{out}/weights-{g:03}.json"),
            serde_json::to_string(&center).unwrap(),
        )
        .unwrap();
        std::fs::write(
            format!("{out}/weights-last.json"),
            serde_json::to_string(&center).unwrap(),
        )
        .unwrap();
        let mean_win = wins.iter().sum::<f64>() / wins.len() as f64;
        let best = wins.iter().cloned().fold(f64::MIN, f64::max);
        let (u, ct) = stats.snapshot();
        let mut row = json!({"gen": g, "mean_score": mean_win, "best_score": best,
            "mean_fitness": fitness.iter().sum::<f64>() / fitness.len() as f64,
            "unit_actions": u, "city_actions": ct, "secs": t0.elapsed().as_secs_f64(),
            "panics": results.iter().filter(|(_, r)| r.panicked).count()});
        if (g + 1) % val_every == 0 || g + 1 == gens {
            let val: Vec<f64> = (0..val_games)
                .into_par_iter()
                .map(|i| play(i, val_seed, Opp::Proxy7, Some(&center), None, false).score)
                .collect();
            let (m, lo, hi) = mean_ci(&val);
            row["val_proxy7"] = json!([m, lo, hi]);
        }
        writeln!(log, "{row}").expect("write log");
        log.flush().ok();
        println!("{row}");
    }
}

/// Proxy v7's adjustable numbers: (name, default, min, max, step of one search unit).
const KNOBS: [(&str, i32, i32, i32, i32); 12] = [
    ("assault_spearmen", 3, 1, 6, 1),
    ("assault_cap", 6, 2, 10, 1),
    ("wall_siege_archers", 2, 0, 4, 1),
    ("ranged_div", 2, 1, 6, 1),
    ("ranged_max", 4, 1, 8, 1),
    ("wall_ranged", 4, 0, 8, 1),
    ("goal_base", 6, 2, 14, 1),
    ("goal_per_city", 2, 0, 4, 1),
    ("goal_max", 16, 4, 24, 2),
    ("settle_cities", 5, 1, 9, 1),
    ("settle_after_spearmen", 2, 0, 6, 1),
    ("settle_priority", 780, 300, 1200, 100),
];

fn tune_of(theta: &[f64]) -> ProxyTune {
    let v: Vec<i32> = KNOBS
        .iter()
        .zip(theta)
        .map(|((_, d, lo, hi, step), x)| {
            ((f64::from(*d) + x * f64::from(*step)).round() as i32).clamp(*lo, *hi)
        })
        .collect();
    let u = |i: usize| v[i] as usize;
    ProxyTune {
        assault_spearmen: u(0),
        assault_cap: u(1),
        wall_siege_archers: u(2),
        ranged_div: u(3),
        ranged_max: u(4),
        wall_ranged: u(5),
        goal_base: u(6),
        goal_per_city: u(7),
        goal_max: u(8),
        settle_cities: u(9),
        settle_after_spearmen: u(10),
        settle_priority: v[11],
    }
}

/// Search Proxy v7's numbers for the version that beats the current plain Hard most often.
fn exploit(args: &[String]) {
    let out = arg(args, "--out").expect("--out DIR");
    std::fs::create_dir_all(&out).expect("create --out");
    let gens: usize = arg_or(args, "--gens", 30);
    let pairs: usize = arg_or(args, "--pairs", 12);
    let games: u64 = arg_or(args, "--games", 128);
    let sigma: f64 = arg_or(args, "--sigma", 1.0);
    let lr: f64 = arg_or(args, "--lr", 0.3);
    let seed: u64 = arg_or(args, "--seed", 8_100_001);
    let val_games: u64 = arg_or(args, "--val-games", 242);
    let val_every: usize = arg_or(args, "--val-every", 5);
    let val_seed: u64 = arg_or(args, "--val-seed", 8_900_001);
    let d = KNOBS.len();
    let mut theta = vec![0.0; d];
    let (mut m1, mut m2) = (vec![0.0; d], vec![0.0; d]);
    let (b1, b2, eps) = (0.9, 0.999, 1e-8);
    let mut noise = Noise(seed ^ 0x4558_504c_4f49_5400);
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{out}/log.jsonl"))
        .expect("open log");
    let proxy_score = |tune: ProxyTune, i: u64, base: u64| {
        let r = play(i, base, Opp::Tuned(tune), None, None, false);
        (1.0 - r.score, r)
    };
    let validate = |tune: ProxyTune| {
        let v: Vec<f64> = (0..val_games)
            .into_par_iter()
            .map(|i| proxy_score(tune, i, val_seed).0)
            .collect();
        mean_ci(&v)
    };
    let stock = validate(ProxyTune::v7());
    writeln!(
        log,
        "{}",
        json!({"stock_proxy7_val": [stock.0, stock.1, stock.2]})
    )
    .ok();
    println!(
        "stock Proxy v7 on the validation games: {:.1}% [{:.1}, {:.1}]",
        100.0 * stock.0,
        100.0 * stock.1,
        100.0 * stock.2
    );
    for g in 0..gens {
        let t0 = std::time::Instant::now();
        let noises: Vec<Vec<f64>> = (0..pairs)
            .map(|_| (0..d).map(|_| noise.normal()).collect())
            .collect();
        let candidates: Vec<ProxyTune> = noises
            .iter()
            .flat_map(|e| {
                let plus: Vec<f64> = theta.iter().zip(e).map(|(t, n)| t + sigma * n).collect();
                let minus: Vec<f64> = theta.iter().zip(e).map(|(t, n)| t - sigma * n).collect();
                [tune_of(&plus), tune_of(&minus)]
            })
            .collect();
        let base = g as u64 * games;
        let jobs: Vec<(usize, u64)> = (0..candidates.len())
            .flat_map(|c| (0..games).map(move |j| (c, j)))
            .collect();
        let results: Vec<(usize, f64, GameResult)> = jobs
            .par_iter()
            .map(|&(c, j)| {
                let (s, r) = proxy_score(candidates[c], base + j, seed);
                (c, s, r)
            })
            .collect();
        let mut fitness = vec![0.0; candidates.len()];
        let mut wins = vec![0.0; candidates.len()];
        for (c, s, r) in &results {
            fitness[*c] += (s + 0.1 * (1.0 - r.vp_share)) / games as f64;
            wins[*c] += s / games as f64;
        }
        let mut order: Vec<usize> = (0..fitness.len()).collect();
        order.sort_by(|&x, &y| fitness[x].partial_cmp(&fitness[y]).unwrap().then(x.cmp(&y)));
        let mut rank = vec![0.0; fitness.len()];
        for (r, &c) in order.iter().enumerate() {
            rank[c] = r as f64 / (fitness.len() - 1) as f64 - 0.5;
        }
        let mut grad = vec![0.0; d];
        for (k, e) in noises.iter().enumerate() {
            let diff = rank[2 * k] - rank[2 * k + 1];
            for (gi, n) in grad.iter_mut().zip(e) {
                *gi += diff * n / (2.0 * pairs as f64 * sigma);
            }
        }
        let step = (g + 1) as i32;
        for i in 0..d {
            m1[i] = b1 * m1[i] + (1.0 - b1) * grad[i];
            m2[i] = b2 * m2[i] + (1.0 - b2) * grad[i] * grad[i];
            let mh = m1[i] / (1.0 - b1.powi(step));
            let vh = m2[i] / (1.0 - b2.powi(step));
            theta[i] += lr * mh / (vh.sqrt() + eps);
        }
        let center = tune_of(&theta);
        std::fs::write(
            format!("{out}/tune-{g:03}.json"),
            serde_json::to_string(&center).unwrap(),
        )
        .unwrap();
        std::fs::write(
            format!("{out}/tune-last.json"),
            serde_json::to_string(&center).unwrap(),
        )
        .unwrap();
        let best = order.last().map(|&c| (wins[c], candidates[c])).unwrap();
        let mut row = json!({"gen": g, "mean_proxy_score": wins.iter().sum::<f64>() / wins.len() as f64,
            "best_proxy_score": best.0, "best_tune": best.1, "center": center,
            "secs": t0.elapsed().as_secs_f64(), "panics": results.iter().filter(|(_, _, r)| r.panicked).count()});
        if (g + 1) % val_every == 0 || g + 1 == gens {
            let (m, lo, hi) = validate(center);
            row["val_proxy_score"] = json!([m, lo, hi]);
        }
        writeln!(log, "{row}").expect("write log");
        log.flush().ok();
        println!("{row}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    SIDE_A.set(side_a_params(&args)).ok();
    match args.get(1).map(String::as_str) {
        Some("eval") => eval(&args),
        Some("train") => train(&args),
        Some("exploit") => exploit(&args),
        _ => eprintln!("usage: heads_es eval|train ... (see the file header)"),
    }
}
