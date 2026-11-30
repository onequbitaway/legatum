//! Opt-in human playbook proxy brains (v6, v7, v8 Mongols, v8 Sparta).
//!
//! All four variants share the same fogged-view `PlaybookBrain` and `Plan` implementation,
//! parameterized by [`ProxyProfile`]. All decisions and memory derive exclusively from
//! `PlayerView`; no engine state, observer feedback, seed inspection or random choices.

use crate::Brain;
use crate::analysis::{Ctx, UNREACHABLE};
use legatum_core::data::{MIN_CITY_GAP, unit_stats};
use legatum_core::path::find_path;
use legatum_core::rules::movement::can_step;
use legatum_core::state::Map;
use legatum_core::view::{CityView, ProductionOption, UnitView};
use legatum_core::{
    AttackMode, BuildingKind, Faction, Hex, Order, PlayerView, ProductionItem, TechId, Terrain,
    UnitKind, forecast_attack_mode,
};
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

mod campaign;
mod economy;
mod tactics;

#[cfg(test)]
mod tests_v6;
#[cfg(test)]
mod tests_v7;

pub const PROXY_V6_VERSION: u32 = 6;
pub const PROXY_V7_VERSION: u32 = 7;
pub const PROXY_V8_MONGOLS_VERSION: u32 = 8;
pub const PROXY_V8_SPARTA_VERSION: u32 = 8;

/// Archers kept per Spearman-goal divisor (v7+ profiles).
const RANGED_DIV: usize = 2;
/// A Settler wave starts once this many Spearmen exist (v7/v8 Sparta).
const SETTLE_AFTER_SPEARMEN: usize = 2;

/// The playbook's adjustable numbers. Each profile's defaults (`ProxyTune::of`) are the values
/// it always played with; `HumanPlaybookV7Brain::with_tune` lets a simulator search change them
/// to look for exploits of Hard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ProxyTune {
    /// Spearmen that take a lightly held city (one more per extra defender in reach).
    pub assault_spearmen: usize,
    /// The most Spearmen an assault waits for.
    pub assault_cap: usize,
    /// Archers a walled city needs outside it before the assault.
    pub wall_siege_archers: usize,
    /// Archers kept per this many Spearmen of the goal.
    pub ranged_div: usize,
    pub ranged_max: usize,
    /// Archers kept while a walled target is chosen.
    pub wall_ranged: usize,
    /// Spearman goal: base, plus this many per city beyond the first, up to the max.
    pub goal_base: usize,
    pub goal_per_city: usize,
    pub goal_max: usize,
    /// Cities (with Settlers on the way) the playbook expands to.
    pub settle_cities: usize,
    /// A Settler wave starts once this many Spearmen exist.
    pub settle_after_spearmen: usize,
    pub settle_priority: i32,
}

impl ProxyTune {
    const fn of(profile: ProxyProfile) -> Self {
        Self {
            assault_spearmen: campaign::ASSAULT_SPEARMEN,
            assault_cap: campaign::ASSAULT_CAP,
            wall_siege_archers: campaign::WALL_SIEGE_ARCHERS,
            ranged_div: RANGED_DIV,
            ranged_max: profile.ranged_max(),
            wall_ranged: profile.wall_ranged(),
            goal_base: profile.goal_base(),
            goal_per_city: profile.goal_per_city(),
            goal_max: profile.goal_max(),
            settle_cities: profile.settle_cities(),
            settle_after_spearmen: SETTLE_AFTER_SPEARMEN,
            settle_priority: profile.settle_priority(),
        }
    }

    /// Proxy v7's own numbers.
    pub const fn v7() -> Self {
        Self::of(ProxyProfile::V7)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProxyProfile {
    /// Balanced 3-city expand -> muster -> conquer -> consolidate playbook.
    V6,
    /// Spearman-first serial conqueror that uses peace only to rotate off stalled wars.
    V7,
    /// Mongols 8.5 proxy: brief mobile raid, rapid settlement, early Walls, Yam Relay Station.
    V8Mongols,
    /// Sparta 8.4 proxy: five early Spearmen, early war, serial captures and veteran fighting.
    V8Sparta,
}

impl ProxyProfile {
    const fn is_v6(self) -> bool {
        matches!(self, Self::V6)
    }

    const fn initial_phase(self) -> Phase {
        match self {
            Self::V6 => Phase::Expand,
            Self::V7 | Self::V8Mongols | Self::V8Sparta => Phase::Muster,
        }
    }

    const fn goal_base(self) -> usize {
        match self {
            Self::V6 | Self::V7 => 6,
            Self::V8Mongols => 1,
            Self::V8Sparta => 7,
        }
    }

    const fn goal_per_city(self) -> usize {
        match self {
            Self::V8Mongols => 0,
            Self::V6 | Self::V7 | Self::V8Sparta => 2,
        }
    }

    const fn goal_max(self) -> usize {
        match self {
            Self::V8Mongols => 4,
            Self::V6 | Self::V7 | Self::V8Sparta => 16,
        }
    }

    const fn ranged_max(self) -> usize {
        match self {
            Self::V8Mongols => 2,
            Self::V6 | Self::V7 | Self::V8Sparta => 4,
        }
    }

    const fn wall_ranged(self) -> usize {
        match self {
            Self::V8Mongols => 2,
            Self::V6 | Self::V7 | Self::V8Sparta => 4,
        }
    }

    const fn settle_cities(self) -> usize {
        match self {
            Self::V6 | Self::V7 => 5,
            Self::V8Mongols => 9,
            Self::V8Sparta => 1,
        }
    }

    const fn settle_priority(self) -> i32 {
        match self {
            Self::V8Mongols => 900,
            Self::V6 | Self::V7 | Self::V8Sparta => 780,
        }
    }

    const fn tech_priorities(self) -> &'static [TechId] {
        use TechId::*;
        match self {
            Self::V6 => &[
                Irrigation,
                BronzeWorking,
                Currency,
                Writing,
                Masonry,
                Feudalism,
                IronWorking,
                Mathematics,
                Education,
                CropRotation,
                Philosophy,
                CodeOfLaws,
                Electricity,
                Philosophy,
                Banking,
                Engineering,
                Machinery,
                Industrialization,
                Gunpowder,
            ],
            Self::V7 => &[
                Irrigation,
                Currency,
                BronzeWorking,
                Masonry,
                Feudalism,
                Writing,
                Engineering,
                IronWorking,
                Mathematics,
                Education,
                CropRotation,
                Philosophy,
                CodeOfLaws,
                Electricity,
                Philosophy,
                Banking,
                Machinery,
                Industrialization,
                Gunpowder,
            ],
            Self::V8Mongols => &[
                Masonry,
                Irrigation,
                Currency,
                BronzeWorking,
                Writing,
                CropRotation,
                IronWorking,
                Education,
                Banking,
                Feudalism,
                Engineering,
                Mathematics,
                Philosophy,
                CodeOfLaws,
                Electricity,
                Philosophy,
                Machinery,
                Industrialization,
                Gunpowder,
            ],
            Self::V8Sparta => &[
                Irrigation,
                Masonry,
                Engineering,
                Currency,
                BronzeWorking,
                Feudalism,
                Writing,
                IronWorking,
                Mathematics,
                Education,
                CropRotation,
                Philosophy,
                CodeOfLaws,
                Electricity,
                Philosophy,
                Banking,
                Machinery,
                Industrialization,
                Gunpowder,
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Early three-city expansion (v6 only).
    Expand,
    /// Spearmen/first wave are being trained; the army gathers at home.
    Muster,
    /// The army marches on the nearest or weakest rival city.
    Conquer,
    /// Post-campaign consolidation and peace (v6 only).
    Consolidate,
    /// The one early raid is over; settlement and held VP decide the game (v8 Mongols only).
    Settle,
}

/// What this brain has seen of one war, from its own view only.
#[derive(Clone, Debug, Default)]
struct WarLog {
    /// The last turn the war showed a gain: a capture, a damaged city or a kill.
    progress: u32,
    /// Own units lost near this rival since the last progress.
    losses: u32,
}

struct PlaybookBrain {
    profile: ProxyProfile,
    tune: ProxyTune,
    phase: Phase,
    target: Option<legatum_core::CityId>,
    owners: BTreeMap<legatum_core::CityId, legatum_core::PlayerId>,
    city_hp: BTreeMap<legatum_core::CityId, i32>,
    captured_cities: BTreeSet<legatum_core::CityId>,
    original_homes: BTreeSet<legatum_core::CityId>,
    campaign_started: Option<u32>,
    burst_open: bool,
    wars: BTreeMap<legatum_core::TeamId, WarLog>,
    /// Rivals we asked for peace: their cities are not targets until the turn given.
    avoid: BTreeMap<legatum_core::TeamId, u32>,
    military: usize,
    captures: usize,
    /// Visible rival military units last turn: where, and whose.
    seen: BTreeMap<legatum_core::UnitId, (Hex, legatum_core::TeamId)>,
}

impl PlaybookBrain {
    fn new(profile: ProxyProfile) -> Self {
        Self {
            profile,
            tune: ProxyTune::of(profile),
            phase: profile.initial_phase(),
            target: None,
            owners: BTreeMap::new(),
            city_hp: BTreeMap::new(),
            captured_cities: BTreeSet::new(),
            original_homes: BTreeSet::new(),
            campaign_started: None,
            burst_open: false,
            wars: BTreeMap::new(),
            avoid: BTreeMap::new(),
            military: 0,
            captures: 0,
            seen: BTreeMap::new(),
        }
    }

    fn observe_city_owners(&mut self, view: &PlayerView) {
        for city in &view.cities {
            if city.owner == view.me {
                match self.owners.get(&city.id) {
                    None => {
                        self.original_homes.insert(city.id);
                    }
                    Some(owner) if *owner != view.me && !self.original_homes.contains(&city.id) => {
                        self.captured_cities.insert(city.id);
                    }
                    _ => {}
                }
            }
            self.owners.insert(city.id, city.owner);
        }
    }

    fn observe(&mut self, view: &PlayerView) {
        self.observe_city_owners(view);
        let military = view
            .units
            .iter()
            .filter(|u| u.owner == view.me && u.military && u.kind != UnitKind::Scout)
            .count();
        let lost = self.military.saturating_sub(military) as u32;
        self.military = military;
        let captured = self.captured_cities.len() > self.captures;
        self.captures = self.captured_cities.len();
        let at_war: BTreeSet<_> = view
            .players
            .iter()
            .filter(|p| p.alive && !view.same_team(view.me, p.id) && view.at_war(view.me, p.id))
            .map(|p| p.team)
            .collect();
        // A rival unit that vanished from the middle of our sight was killed, not moved away.
        let killed: Vec<_> = self
            .seen
            .iter()
            .filter(|(id, (pos, _))| {
                !view.units.iter().any(|u| u.id == **id)
                    && pos
                        .within(2)
                        .into_iter()
                        .all(|h| view.tile(h).is_none_or(|t| t.visible))
            })
            .map(|(_, (_, team))| *team)
            .collect();
        self.seen = view
            .units
            .iter()
            .filter(|u| u.military && !view.same_team(view.me, u.owner) && !u.owner.is_barbarian())
            .map(|u| (u.id, (u.pos, view.team_of(u.owner))))
            .collect();
        self.wars.retain(|team, _| at_war.contains(team));
        self.avoid.retain(|_, until| *until > view.turn);
        for team in at_war {
            let log = self.wars.entry(team).or_insert_with(|| WarLog {
                progress: view.turn,
                ..Default::default()
            });
            let enemies: Vec<_> = view
                .units
                .iter()
                .filter(|u| u.military && view.team_of(u.owner) == team)
                .collect();
            let hit = view.cities.iter().any(|c| {
                view.team_of(c.owner) == team
                    && c.visible
                    && self.city_hp.get(&c.id).is_some_and(|hp| c.hp < *hp)
            });
            if hit || captured || killed.contains(&team) {
                log.progress = view.turn;
                log.losses = 0;
            }
            if lost > 0
                && view.units.iter().any(|u| {
                    u.owner == view.me && enemies.iter().any(|e| e.pos.distance(u.pos) <= 4)
                })
            {
                log.losses += lost;
            }
        }
        self.city_hp = view
            .cities
            .iter()
            .filter(|c| c.visible)
            .map(|c| (c.id, c.hp))
            .collect();
    }

    /// A war that has stopped paying: no gain for many turns, or units lost without one.
    fn stalled(&self, view: &PlayerView) -> BTreeSet<legatum_core::TeamId> {
        let patience = 16_u32;
        self.wars
            .iter()
            .filter(|(_, log)| {
                let idle = view.turn.saturating_sub(log.progress);
                idle >= patience || (log.losses >= 2 && idle >= patience / 2)
            })
            .map(|(team, _)| *team)
            .collect()
    }

    fn build_plan<'a>(&self, view: &'a PlayerView) -> Plan<'a> {
        let duel = view.players.len() == 2;
        let mut stalled = if self.profile.is_v6() || duel {
            BTreeSet::new()
        } else {
            self.stalled(view)
        };
        if !self.profile.is_v6() {
            stalled.extend(self.avoid.keys().copied());
        }
        let mut p = Plan {
            profile: self.profile,
            tune: self.tune,
            ctx: Ctx::new(view),
            map: Map::new(view.width, view.height, Terrain::Mountains),
            orders: Vec::new(),
            reserved: BTreeSet::new(),
            sites: Vec::new(),
            damage: BTreeMap::new(),
            incoming_cache: RefCell::new(BTreeMap::new()),
            committed: BTreeSet::new(),
            rotating: BTreeSet::new(),
            gold: view.economy.gold,
            phase: self.phase,
            duel,
            burst_open: self.burst_open,
            stalled,
            peace_offers: Vec::new(),
            target: self.target,
        };
        if self.profile == ProxyProfile::V8Sparta {
            for rival in view
                .players
                .iter()
                .filter(|r| r.alive && view.at_war(view.me, r.id))
            {
                let known: Vec<_> = view.cities.iter().filter(|c| c.owner == rival.id).collect();
                if !known.is_empty()
                    && known
                        .iter()
                        .all(|c| c.walls && !p.assault_ready(c) && !p.siege_feasible(c))
                {
                    p.stalled.insert(rival.team);
                }
            }
        }
        for (tile, known) in p.map.tiles.iter_mut().zip(&view.tiles) {
            if let Some(terrain) = known.terrain {
                tile.terrain = terrain;
            }
        }
        p
    }

    fn plan(&mut self, view: &PlayerView) -> Vec<Order> {
        if view.finished {
            return Vec::new();
        }
        if self.profile.is_v6() {
            return self.plan_v6(view);
        }
        self.observe(view);
        let infantry = view
            .units
            .iter()
            .filter(|u| {
                u.owner == view.me && u.military && u.ranged == 0 && u.kind != UnitKind::Scout
            })
            .count();
        match self.profile {
            ProxyProfile::V7 => {
                if self.phase == Phase::Muster && infantry >= 3 {
                    self.phase = Phase::Conquer;
                }
            }
            ProxyProfile::V8Sparta => {
                if self.phase == Phase::Muster && infantry >= 4 && view.turn >= 20 {
                    self.phase = Phase::Conquer;
                }
            }
            ProxyProfile::V8Mongols => {
                if self.phase == Phase::Muster && infantry >= 2 {
                    self.phase = Phase::Conquer;
                }
                if view.turn >= 35 || !self.captured_cities.is_empty() {
                    self.phase = Phase::Settle;
                    self.target = None;
                }
            }
            ProxyProfile::V6 => unreachable!(),
        }
        let mut first = self.build_plan(view);
        first.select_campaign();
        first.diplomacy();
        // A surprise war at plain Peace takes effect before movement: plan the strike against
        // the war it opens, so the army declares and attacks in the same turn.
        let declared: Vec<_> = first
            .orders
            .iter()
            .filter_map(|o| match o {
                Order::DeclareWar {
                    against,
                    breach: false,
                } => Some(*against),
                _ => None,
            })
            .collect();
        let mut war_view;
        let mut p = if declared.is_empty() {
            first
        } else {
            war_view = view.clone();
            for team in &declared {
                use legatum_core::diplomacy::{Relation, RelationState};
                match war_view
                    .diplomacy
                    .relations
                    .iter_mut()
                    .find(|r| r.between(view.team, *team))
                {
                    Some(r) if r.state == RelationState::Peace => r.state = RelationState::War,
                    Some(_) => {}
                    // A missing pair is Peace in a view; the strike plans against its war.
                    None => {
                        let (a, b) = legatum_core::diplomacy::pair(view.team, *team);
                        war_view.diplomacy.relations.push(Relation {
                            a,
                            b,
                            state: RelationState::War,
                            effective_turn: view.turn,
                            guarantee_until: 0,
                            version: 0,
                            security: None,
                            war_id: None,
                            declarers: vec![view.team],
                        });
                    }
                }
            }
            let mut second = self.build_plan(&war_view);
            second.orders = first.orders.clone();
            second.committed = first.committed.clone();
            second.reserved = first.reserved.clone();
            second.target = first.target;
            second.peace_offers = first.peace_offers.clone();
            second
        };
        self.target = p.target;
        for team in p.peace_offers.clone() {
            self.avoid.insert(team, view.turn + 24);
        }
        self.finish_turn(&mut p);
        p.orders
    }

    fn plan_v6(&mut self, view: &PlayerView) -> Vec<Order> {
        self.observe_city_owners(view);
        let held_captures = self
            .captured_cities
            .iter()
            .filter(|id| {
                view.cities
                    .iter()
                    .any(|c| c.id == **id && c.owner == view.me)
            })
            .count();
        let cities = view.cities.iter().filter(|c| c.owner == view.me).count();
        let shooters = view
            .units
            .iter()
            .filter(|u| u.owner == view.me && u.ranged > 0)
            .count();
        let infantry = view
            .units
            .iter()
            .filter(|u| {
                u.owner == view.me && u.military && u.ranged == 0 && u.kind != UnitKind::Scout
            })
            .count();
        if self.phase == Phase::Expand && cities >= 3 {
            self.phase = Phase::Muster;
        }
        if self.phase == Phase::Muster && shooters >= 3 && infantry >= 2 {
            self.phase = Phase::Conquer;
            self.campaign_started = Some(view.turn);
        }
        // In a duel the campaign never ends: consolidating means peace with the only rival,
        // which hands the rest of the game to its economy. Eight-player lobbies keep the
        // v6 schedule, so the calibrated benchmark is unchanged.
        let duel = view.players.len() == 2;
        if !duel
            && (held_captures >= 3
                || cities >= 7
                || self
                    .campaign_started
                    .is_some_and(|start| view.turn.saturating_sub(start) >= 130)
                || view.turn >= 230)
        {
            self.phase = Phase::Consolidate;
        }
        let shot_price = view
            .cities
            .iter()
            .filter(|c| c.owner == view.me)
            .filter_map(|c| c.detail.as_ref())
            .flat_map(|d| &d.options)
            .filter(|o| {
                o.item
                    == ProductionItem::Unit {
                        unit: UnitKind::Archer,
                    }
            })
            .filter_map(|o| o.buy_cost)
            .min()
            .unwrap_or(200);
        let mut wave_budget = shot_price * 3 + 50;
        if view
            .players
            .iter()
            .any(|p| p.id == view.me && p.faction == Faction::Switzerland)
        {
            wave_budget = wave_budget.max(legatum_core::goals::SWISS_HOARD_GOLD + 50);
        }
        if self.phase != Phase::Expand && view.economy.gold >= wave_budget {
            self.burst_open = true;
        }
        let mut p = self.build_plan(view);
        p.select_campaign();
        self.target = p.target;
        p.diplomacy();
        self.finish_turn(&mut p);
        p.orders
    }

    fn finish_turn(&self, p: &mut Plan<'_>) {
        p.research();
        p.volley();
        p.finish_captures();
        let mut units = p.ctx.own_units.clone();
        // Move capture infantry first, then bring the firing line into its screen.
        units.sort_by_key(|u| (u.ranged > 0, u.id));
        for u in units {
            if p.committed.contains(&u.id) {
                continue;
            }
            match u.kind {
                UnitKind::Settler => p.settler(u),
                UnitKind::Scout => {
                    if self.profile == ProxyProfile::V8Mongols && p.capture_settler(u) {
                        continue;
                    }
                    p.explore(u);
                }
                _ => p.army(u),
            }
        }
        p.cities();
        p.buy_infrastructure();
    }
}

/// Opt-in human playbook v6: 3-city expand -> muster -> conquer -> consolidate.
pub struct HumanPlaybookV6Brain(PlaybookBrain);

impl Default for HumanPlaybookV6Brain {
    fn default() -> Self {
        Self(PlaybookBrain::new(ProxyProfile::V6))
    }
}

impl Brain for HumanPlaybookV6Brain {
    fn plan(&mut self, view: &PlayerView) -> Vec<Order> {
        self.0.plan(view)
    }
}

/// Opt-in human playbook v7 (conqueror): Spearman-first serial conqueror.
pub struct HumanPlaybookV7Brain(PlaybookBrain);

impl Default for HumanPlaybookV7Brain {
    fn default() -> Self {
        Self(PlaybookBrain::new(ProxyProfile::V7))
    }
}

impl HumanPlaybookV7Brain {
    /// Proxy v7 with changed numbers (`ProxyTune::v7` plays as the default).
    pub fn with_tune(tune: ProxyTune) -> Self {
        let mut brain = PlaybookBrain::new(ProxyProfile::V7);
        brain.tune = tune;
        Self(brain)
    }
}

impl Brain for HumanPlaybookV7Brain {
    fn plan(&mut self, view: &PlayerView) -> Vec<Order> {
        self.0.plan(view)
    }
}

/// Opt-in Mongols playtest 8.5 proxy: brief mobile raid, rapid settlement,
/// early Walls, and a protected Yam Relay Station for the VP race.
pub struct HumanMongolsBrain(PlaybookBrain);

impl Default for HumanMongolsBrain {
    fn default() -> Self {
        Self(PlaybookBrain::new(ProxyProfile::V8Mongols))
    }
}

impl Brain for HumanMongolsBrain {
    fn plan(&mut self, view: &PlayerView) -> Vec<Order> {
        self.0.plan(view)
    }
}

/// Opt-in Sparta playtest 8.4 proxy: five early Spearmen, an early war,
/// then serial captures and veteran fighting.
pub struct HumanSpartaBrain(PlaybookBrain);

impl Default for HumanSpartaBrain {
    fn default() -> Self {
        Self(PlaybookBrain::new(ProxyProfile::V8Sparta))
    }
}

impl Brain for HumanSpartaBrain {
    fn plan(&mut self, view: &PlayerView) -> Vec<Order> {
        self.0.plan(view)
    }
}

struct Plan<'a> {
    profile: ProxyProfile,
    tune: ProxyTune,
    ctx: Ctx<'a>,
    // Only dimensions: all path costs come from the fogged view.
    map: Map,
    orders: Vec<Order>,
    reserved: BTreeSet<(bool, Hex)>,
    sites: Vec<Hex>,
    damage: BTreeMap<Hex, i32>,
    // Turn-local memoization, cleared whenever the committed ranged damage changes.
    incoming_cache: RefCell<BTreeMap<(legatum_core::UnitId, Hex), i32>>,
    committed: BTreeSet<legatum_core::UnitId>,
    rotating: BTreeSet<legatum_core::UnitId>,
    gold: i32,
    phase: Phase,
    /// A two-player lobby: one rival, so no neighbour to pick among and nobody to ally with.
    duel: bool,
    burst_open: bool,
    /// Rivals whose war has stalled or whom we have asked for peace.
    stalled: BTreeSet<legatum_core::TeamId>,
    /// Peace offers made this turn.
    peace_offers: Vec<legatum_core::TeamId>,
    target: Option<legatum_core::CityId>,
}

impl Plan<'_> {
    /// Coordinate the whole ranged phase before choosing retreats. A wounded shooter
    /// need not flee from a counterattack that the combined volley will prevent.
    fn volley(&mut self) {
        let targets: BTreeSet<_> = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| e.military)
            .map(|e| e.pos)
            .chain(
                self.ctx
                    .enemy_cities
                    .iter()
                    .filter(|c| c.visible)
                    .map(|c| c.pos),
            )
            .collect();
        let mut shots = BTreeMap::new();
        for u in self
            .ctx
            .own_units
            .iter()
            .filter(|u| u.ranged > 0 && !self.committed.contains(&u.id))
        {
            let best = targets
                .iter()
                .filter_map(|h| {
                    let f = forecast_attack_mode(self.ctx.view, u.id, *h, AttackMode::Ranged)?;
                    let remaining = f.defender_hp - self.damage.get(h).copied().unwrap_or(0);
                    if remaining <= 0 {
                        return None;
                    }
                    // A city with HP shields its garrison: such a shot hits the city.
                    let military = self
                        .ctx
                        .enemy_units
                        .iter()
                        .any(|e| e.pos == *h && e.military)
                        && f.garrison.as_ref().is_none_or(|g| !g.shielded);
                    let score =
                        i32::from(military) * 100 + f.expected_damage_to_defender * 100 / remaining;
                    let damage = legatum_core::combat::damage(
                        f.attacker_strength.total,
                        f.defender_strength.total,
                        80,
                    );
                    Some(((score, Reverse(*h)), *h, damage))
                })
                .max_by_key(|x| x.0);
            if let Some((_, h, damage)) = best {
                shots.insert(u.id, (h, damage));
                *self.damage.entry(h).or_default() += damage;
                self.incoming_cache.borrow_mut().clear();
            }
        }
        loop {
            let retreat = self.ctx.own_units.iter().find(|u| {
                if !shots.contains_key(&u.id) {
                    return false;
                }
                let unavoidable = self.ranged_incoming(u);
                let total = self.incoming(u, u.pos);
                // Moving follows simultaneous fire. Do not waste a finishing
                // shot trying to outrun an unavoidable volley.
                unavoidable < u.hp
                    && ((total > unavoidable && total >= u.hp - 15) || self.needs_rotation(u))
            });
            let Some(u) = retreat else {
                break;
            };
            let (h, damage) = shots.remove(&u.id).expect("planned shot");
            self.rotating.insert(u.id);
            *self.damage.get_mut(&h).expect("volley damage") -= damage;
            self.incoming_cache.borrow_mut().clear();
        }
        for (unit, (target, _)) in shots {
            let u = self
                .ctx
                .own_units
                .iter()
                .find(|u| u.id == unit)
                .expect("own shooter");
            self.reserved.insert((true, u.pos));
            self.committed.insert(unit);
            self.orders.push(Order::RangedAttack { unit, target });
        }
    }

    /// Ranged unit goal for v6 (duel override on `v6_base`) or v7+ profiles.
    fn ranged_goal(&self, v6_base: usize) -> usize {
        if self.profile.is_v6() {
            return if self.duel { 8 } else { v6_base };
        }
        let base = if self.fights_wounded() {
            if self.profile == ProxyProfile::V8Sparta && self.ctx.view.turn < 40 {
                0
            } else {
                1
            }
        } else {
            (self.infantry_goal() / self.tune.ranged_div.max(1))
                .clamp(1, self.tune.ranged_max.max(1))
        };
        // Walls make a city fire at whoever stands near it: shoot it from outside.
        if self.walled_target() {
            base.max(self.tune.wall_ranged)
        } else {
            base
        }
    }

    fn walled_target(&self) -> bool {
        self.target
            .is_some_and(|id| self.ctx.view.cities.iter().any(|c| c.id == id && c.walls))
    }

    fn infantry_goal(&self) -> usize {
        match self.profile {
            ProxyProfile::V6 => {
                if self.duel || self.goal_pending(Faction::Sparta) {
                    4
                } else {
                    3
                }
            }
            ProxyProfile::V8Mongols
                if self.ctx.view.turn >= 65 && self.ctx.own_cities.len() >= 5 =>
            {
                4
            }
            ProxyProfile::V8Sparta if self.ctx.view.turn < 40 => 5,
            _ => (self.tune.goal_base
                + self.tune.goal_per_city * self.ctx.own_cities.len().saturating_sub(1))
            .min(self.tune.goal_max),
        }
    }

    /// Kills and captures refill a Sparta army, so it fights on while wounded (v7+).
    fn fights_wounded(&self) -> bool {
        !self.profile.is_v6() && self.goal_faction(Faction::Sparta)
    }

    fn goal_faction(&self, faction: Faction) -> bool {
        self.ctx
            .view
            .players
            .iter()
            .any(|p| p.id == self.ctx.me && p.faction == faction)
    }

    /// A treasury that cannot carry another unit's upkeep for a dozen turns disbands units at the
    /// front, so the army never outgrows what its income pays for.
    fn can_support_unit(&self) -> bool {
        let military = self.ctx.own_units.iter().filter(|u| u.military).count() as i32;
        let extra = if military >= legatum_core::data::FREE_MILITARY_UNITS {
            legatum_core::data::military_upkeep(self.ctx.view.faction_of(self.ctx.me))
        } else {
            0
        };
        self.gold + (self.ctx.view.economy.gold_per_turn.total - extra) * 8 >= 0
    }

    /// Damage margin below which a veteran retreats.
    fn retreat_margin(&self) -> i32 {
        if self.fights_wounded() { 5 } else { 15 }
    }

    /// Hit points below which a unit rests instead of attacking.
    fn rest_hp(&self) -> i32 {
        if self.fights_wounded() { 30 } else { 75 }
    }

    /// No city of the rival is known, so there is nothing to march on.
    fn rival_unknown(&self) -> bool {
        !self
            .ctx
            .view
            .cities
            .iter()
            .any(|c| !self.ctx.view.same_team(self.ctx.me, c.owner))
    }

    fn goal_pending(&self, faction: Faction) -> bool {
        self.ctx
            .view
            .players
            .iter()
            .any(|p| p.id == self.ctx.me && p.faction == faction && !p.faction_goal_done)
    }

    fn research(&mut self) {
        if self.ctx.view.research.current.is_some() {
            return;
        }
        let priorities = self.profile.tech_priorities();
        if let Some(t) = self.ctx.view.research.available.iter().min_by_key(|t| {
            let rank = priorities.iter().position(|p| *p == t.tech).unwrap_or(100);
            let rank = if self.goal_pending(Faction::Byzantium) && t.tech == TechId::Philosophy {
                rank.min(5)
            } else {
                rank
            };
            (rank, t.cost.total, t.tech)
        }) {
            self.orders.push(Order::SetResearch { tech: t.tech });
        }
    }

    fn cities(&mut self) {
        let mut pipeline = BTreeMap::<UnitKind, usize>::new();
        for u in &self.ctx.own_units {
            *pipeline.entry(u.kind).or_default() += 1;
        }
        for c in &self.ctx.own_cities {
            if let Some(ProductionItem::Unit { unit }) = c.detail.as_ref().and_then(|d| d.producing)
            {
                *pipeline.entry(unit).or_default() += 1;
            }
        }
        let room = if self.profile == ProxyProfile::V8Mongols {
            self.ctx.site_score.iter().enumerate().any(|(i, score)| {
                score.is_some_and(|s| s >= 60)
                    && self.ctx.own_cities.iter().any(|c| {
                        c.pos.distance(self.ctx.hex_at(i)) <= 15
                            && self.ctx.reachable(c.pos, self.ctx.hex_at(i))
                    })
            })
        } else {
            self.ctx.site_score.iter().enumerate().any(|(i, score)| {
                score.is_some_and(|s| s >= 90)
                    && !self.ctx.in_danger(self.ctx.hex_at(i))
                    && self.ctx.own_cities.iter().any(|c| {
                        c.pos.distance(self.ctx.hex_at(i)) <= 9
                            && self.ctx.reachable(c.pos, self.ctx.hex_at(i))
                    })
            })
        };
        let count = |ranged: bool| {
            self.ctx
                .own_units
                .iter()
                .filter(|u| u.military && u.kind != UnitKind::Scout && (u.ranged > 0) == ranged)
                .count()
        };
        let mut ranged = count(true);
        let mut melee = count(false);
        let reserve = (-self.ctx.view.economy.gold_per_turn.total).max(0) * 12 + 30;
        let saving_wins = self.goal_pending(Faction::Switzerland)
            && self
                .ctx
                .view
                .standings
                .iter()
                .any(|s| s.team == self.ctx.view.team && s.vp + 2 >= s.target);
        let burst = self.phase != Phase::Expand
            && self.target.is_some()
            && (self.burst_open || self.phase == Phase::Conquer && ranged < 4);
        let target = self
            .target
            .and_then(|id| self.ctx.view.cities.iter().find(|c| c.id == id))
            .map(|c| c.pos);
        // Fill the cities nearest the front first.
        let mut cities = self.ctx.own_cities.clone();
        cities.sort_by_key(|c| (target.map_or(0, |h| c.pos.distance(h)), c.id));
        for c in cities {
            let d = c.detail.as_ref().expect("own detail");
            if d.resistance > 0 {
                continue;
            }
            if self.profile == ProxyProfile::V8Mongols && self.mongols_capital_queue(c, d) {
                continue;
            }
            let emergency = self.emergency_defender(c);
            let work = (self.profile.is_v6()
                && (self.phase == Phase::Consolidate || self.ctx.own_cities.len() >= 4))
                .then(|| self.great_work(c))
                .flatten();
            let option = if self.profile == ProxyProfile::V8Mongols {
                emergency.or_else(|| {
                    d.options
                        .iter()
                        .filter(|o| {
                            o.turns > 0 && self.production_priority(c, o, &pipeline, room) > 0
                        })
                        .max_by_key(|o| {
                            (
                                self.production_priority(c, o, &pipeline, room)
                                    + i32::from(d.producing == Some(o.item)) * 60,
                                Reverse(o.cost),
                                Reverse(o.item),
                            )
                        })
                })
            } else {
                emergency
                    .or(work)
                    .or_else(|| {
                        d.producing
                            .and_then(|item| d.options.iter().find(|o| o.item == item))
                    })
                    .or_else(|| {
                        d.options
                            .iter()
                            .filter(|o| {
                                o.turns > 0 && self.production_priority(c, o, &pipeline, room) > 0
                            })
                            .max_by_key(|o| {
                                (
                                    self.production_priority(c, o, &pipeline, room),
                                    Reverse(o.cost),
                                    Reverse(o.item),
                                )
                            })
                    })
            };
            if let Some(o) = option
                && d.producing != Some(o.item)
            {
                if let Some(ProductionItem::Unit { unit }) = d.producing {
                    *pipeline.entry(unit).or_default() -= 1;
                }
                self.orders.push(Order::SetProduction {
                    city: c.id,
                    item: o.item,
                });
                if let ProductionItem::Unit { unit } = o.item {
                    *pipeline.entry(unit).or_default() += 1;
                }
            }
            let skip_buy = match self.profile {
                ProxyProfile::V6 => saving_wins || (!burst && emergency.is_none()),
                ProxyProfile::V8Mongols => {
                    saving_wins || !self.can_support_unit() || self.ctx.view.turn < 85
                }
                ProxyProfile::V7 | ProxyProfile::V8Sparta => {
                    saving_wins || !self.can_support_unit()
                }
            };
            if skip_buy {
                continue;
            }
            let ranged_cap = self.ranged_goal(6);
            let want_ranged = melee >= 2 && ranged < ranged_cap;
            let army_full = if self.profile.is_v6() {
                ranged >= ranged_cap && melee >= self.infantry_goal()
            } else {
                !want_ranged && melee >= self.infantry_goal()
            };
            if emergency.is_none() && army_full {
                continue;
            }
            let buy = d
                .options
                .iter()
                .filter(|o| {
                    o.buy_block.is_none()
                        && o.buy_cost.is_some_and(|cost| cost <= self.gold - reserve)
                })
                .filter(|o| {
                    matches!(o.item, ProductionItem::Unit { unit }
                    if unit != UnitKind::Scout && unit_stats(unit).military
                    && (unit_stats(unit).ranged > 0) == want_ranged)
                })
                .max_by_key(|o| {
                    let ProductionItem::Unit { unit } = o.item else {
                        unreachable!()
                    };
                    let stats = legatum_core::data::unit_stats_for(
                        self.ctx.view.faction_of(self.ctx.me),
                        unit,
                    );
                    (
                        stats.strength.max(stats.ranged)
                            + legatum_core::data::siege_city_bonus(unit),
                        Reverse(o.buy_cost),
                        Reverse(o.item),
                    )
                });
            if let Some(o) = buy {
                self.orders.push(Order::BuyItem {
                    city: c.id,
                    item: o.item,
                });
                self.gold -= o.buy_cost.expect("affordable");
                if want_ranged {
                    ranged += 1;
                } else {
                    melee += 1;
                }
            }
        }
    }

    /// Mongols opening banks a Quarry and Granary at T2, then commits the capital to
    /// a Farm and five Settlers at T12. Queueing preserves that decision through pop dips.
    fn mongols_capital_queue(&mut self, c: &CityView, d: &legatum_core::view::CityDetail) -> bool {
        if !c.is_capital {
            return false;
        }
        if self.ctx.view.turn == 2 {
            let quarry = d.options.iter().find(|o| {
                matches!(
                    o.item,
                    ProductionItem::Improvement {
                        improvement: legatum_core::ImprovementKind::Quarry,
                        ..
                    }
                )
            });
            let granary = d.options.iter().find(|o| {
                o.item
                    == ProductionItem::Building {
                        building: BuildingKind::Granary,
                    }
            });
            let queue: Vec<_> = quarry.into_iter().chain(granary).map(|o| o.item).collect();
            if !queue.is_empty() {
                self.orders
                    .push(Order::SetProductionQueue { city: c.id, queue });
                return true;
            }
        }
        if self.ctx.view.turn == 12 {
            let farm = d.options.iter().find(|o| {
                matches!(
                    o.item,
                    ProductionItem::Improvement {
                        improvement: legatum_core::ImprovementKind::Farm,
                        ..
                    }
                )
            });
            let settler = d.options.iter().find(|o| {
                o.item
                    == ProductionItem::Unit {
                        unit: UnitKind::Settler,
                    }
            });
            if let Some(settler) = settler {
                let mut queue: Vec<_> = farm.into_iter().map(|o| o.item).collect();
                queue.extend(std::iter::repeat_n(settler.item, 5));
                self.orders
                    .push(Order::SetProductionQueue { city: c.id, queue });
                return true;
            }
        }
        self.ctx.view.turn < 70
            && d.production_queue.iter().any(|item| {
                matches!(
                    item,
                    ProductionItem::Unit {
                        unit: UnitKind::Settler
                    }
                )
            })
    }

    fn great_work<'c>(&self, city: &'c CityView) -> Option<&'c ProductionOption> {
        if self.ctx.own_cities.iter().any(|c| {
            c.detail
                .as_ref()
                .and_then(|d| d.producing)
                .is_some_and(legatum_core::data::is_great_work_item)
        }) || self.orders.iter().any(|o| {
            matches!(o, Order::SetProduction { item, .. } if legatum_core::data::is_great_work_item(*item))
        }) {
            return None;
        }
        let host = self
            .ctx
            .own_cities
            .iter()
            .filter_map(|c| {
                let d = c.detail.as_ref()?;
                if d.resistance > 0 {
                    return None;
                }
                let option = d
                    .options
                    .iter()
                    .filter(|o| legatum_core::data::is_great_work_item(o.item) && o.turns > 0)
                    .min_by_key(|o| (o.turns, o.item))?;
                Some((option.turns, c.id, option.item))
            })
            .min()?;
        if host.1 != city.id {
            return None;
        }
        city.detail
            .as_ref()?
            .options
            .iter()
            .find(|o| o.item == host.2)
    }

    fn emergency_defender<'c>(&self, city: &'c CityView) -> Option<&'c ProductionOption> {
        let enemy: i32 = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| {
                e.military
                    && !e.owner.is_barbarian()
                    && e.kind != UnitKind::Scout
                    && e.pos.distance(city.pos) <= 3
            })
            .map(|e| e.strength.max(e.ranged) * e.hp / 100)
            .sum();
        let friendly: i32 = self
            .ctx
            .own_units
            .iter()
            .filter(|u| u.military && u.kind != UnitKind::Scout && u.pos.distance(city.pos) <= 3)
            .map(|u| u.strength.max(u.ranged) * u.hp / 100)
            .sum();
        if enemy <= friendly {
            return None;
        }
        city.detail
            .as_ref()?
            .options
            .iter()
            .filter(|o| o.buy_cost.is_some_and(|cost| cost <= self.gold - 10))
            .filter(|o| {
                matches!(
                    o.item,
                    ProductionItem::Unit { unit }
                        if unit != UnitKind::Scout && unit != UnitKind::Settler
                )
            })
            .max_by_key(|o| {
                let ProductionItem::Unit { unit } = o.item else {
                    unreachable!()
                };
                let stats =
                    legatum_core::data::unit_stats_for(self.ctx.view.faction_of(self.ctx.me), unit);
                (
                    stats.strength.max(stats.ranged),
                    Reverse(o.buy_cost),
                    Reverse(unit),
                )
            })
    }

    fn production_priority(
        &self,
        c: &CityView,
        o: &ProductionOption,
        counts: &BTreeMap<UnitKind, usize>,
        room: bool,
    ) -> i32 {
        use BuildingKind::*;
        use UnitKind::*;
        let count = |u| counts.get(&u).copied().unwrap_or(0);
        let cities = self.ctx.own_cities.len();
        let ranged = count(Archer) + count(Crossbowman);
        let melee = count(Spearman) + count(Pikeman) + count(Musketman);
        let threatened = self
            .ctx
            .enemy_units
            .iter()
            .any(|e| e.military && !e.owner.is_barbarian() && e.pos.distance(c.pos) <= 4);
        match o.item {
            ProductionItem::Project { .. } => 0,
            // A human fills improvements in around the main plan.
            ProductionItem::Improvement { .. } => 200,
            ProductionItem::Unit { unit: Settler } => match self.profile {
                ProxyProfile::V6 => {
                    let goal = if self.phase == Phase::Expand { 3 } else { 6 };
                    if room && cities + count(Settler) < goal && count(Settler) < 2 {
                        if cities < 3 { 800 } else { 580 }
                    } else {
                        -200
                    }
                }
                ProxyProfile::V8Mongols => {
                    let already_building = c
                        .detail
                        .as_ref()
                        .is_some_and(|d| d.producing == Some(o.item));
                    if room
                        && cities + count(Settler) < self.tune.settle_cities
                        && (count(Settler) < 3 || already_building)
                        && (c.is_capital || cities >= 4)
                    {
                        self.tune.settle_priority
                    } else {
                        -200
                    }
                }
                ProxyProfile::V7 | ProxyProfile::V8Sparta => {
                    if room
                        && !threatened
                        && cities + count(Settler) < self.tune.settle_cities
                        && count(Settler) == 0
                        && melee >= self.tune.settle_after_spearmen
                    {
                        self.tune.settle_priority
                    } else {
                        -200
                    }
                }
            },
            ProductionItem::Unit { unit: Scout } => {
                let want_scout = if self.profile.is_v6() {
                    self.duel
                        && self.phase != Phase::Expand
                        && count(Scout) == 0
                        && self.rival_unknown()
                } else {
                    count(Scout) == 0 && self.rival_unknown() && melee >= 2
                };
                if want_scout { 650 } else { -100 }
            }
            ProductionItem::Unit { unit } => {
                let ranged_unit = unit_stats(unit).ranged > 0;
                let infantry_goal = self.infantry_goal();
                if self.profile.is_v6() {
                    let needed = if ranged_unit {
                        ranged < self.ranged_goal(5)
                    } else {
                        melee < infantry_goal
                    };
                    if !needed || self.ctx.view.economy.gold_per_turn.total < -2 {
                        return -100;
                    }
                    let base = if melee == 0 && !ranged_unit {
                        750
                    } else if (self.phase != Phase::Expand
                        && self.phase != Phase::Consolidate
                        && (ranged_unit && ranged < 3 || !ranged_unit && melee < 2))
                        || (!ranged_unit
                            && melee < 2
                            && self.ctx.view.research.known.contains(&TechId::Feudalism))
                    {
                        760
                    } else if self.phase == Phase::Expand {
                        100
                    } else if !ranged_unit && melee < infantry_goal && ranged >= 2 {
                        720
                    } else if threatened {
                        740
                    } else if self.phase == Phase::Consolidate || cities >= 5 {
                        200
                    } else {
                        620
                    };
                    return base
                        + if ranged_unit { 20 } else { 0 }
                        + match unit {
                            Crossbowman | Musketman => 15,
                            Pikeman => 10,
                            _ => 0,
                        };
                }
                let needed = if ranged_unit {
                    ranged < self.ranged_goal(5) && melee >= 2
                } else {
                    melee < infantry_goal
                };
                let mongols_pause = self.profile == ProxyProfile::V8Mongols
                    && (35..65).contains(&self.ctx.view.turn);
                if !needed || !self.can_support_unit() || mongols_pause {
                    return -100;
                }
                let base = if ranged_unit {
                    720
                } else if self.profile == ProxyProfile::V8Sparta {
                    1000
                } else if melee < 3 {
                    800
                } else {
                    740
                };
                base + match unit {
                    Pikeman => 10,
                    Musketman => 15,
                    Crossbowman => 15,
                    _ => 0,
                }
            }
            ProductionItem::Building { building } | ProductionItem::Wonder { building, .. } => {
                match building {
                    Market => {
                        if self.ctx.view.economy.gold_per_turn.total < 6 {
                            790
                        } else {
                            700
                        }
                    }
                    Workshop => 660,
                    Library => 710,
                    Granary => {
                        if self.goal_pending(Faction::Celts)
                            || c.is_capital && self.goal_pending(Faction::Germany)
                        {
                            710
                        } else if self.profile == ProxyProfile::V8Mongols {
                            740
                        } else {
                            400
                        }
                    }
                    University => 530,
                    Forge => 450,
                    Mill | Supermarket => 420,
                    Bank | StockExchange => 430,
                    RiceStorehouse => {
                        if c.is_capital && self.goal_pending(Faction::Germany) {
                            705
                        } else {
                            300
                        }
                    }
                    Walls => {
                        if self.profile.is_v6() {
                            if self.goal_pending(Faction::Sparta)
                                && self.phase != Phase::Expand
                                && melee >= 2
                                && self
                                    .ctx
                                    .own_cities
                                    .iter()
                                    .take(2)
                                    .any(|home| home.id == c.id)
                            {
                                return 750;
                            }
                            if (self.phase != Phase::Expand && self.goal_pending(Faction::Sparta))
                                || c.is_capital && self.goal_pending(Faction::Germany)
                            {
                                695
                            } else if threatened {
                                580
                            } else {
                                100
                            }
                        } else if self.profile == ProxyProfile::V8Mongols {
                            if self.ctx.view.turn < 36 {
                                -100
                            } else if !c.walls {
                                if threatened { 980 } else { 830 }
                            } else if c.is_capital && self.goal_pending(Faction::Germany) {
                                695
                            } else if threatened {
                                580
                            } else {
                                100
                            }
                        } else if c.is_capital && self.goal_pending(Faction::Germany) {
                            695
                        } else if threatened {
                            580
                        } else {
                            100
                        }
                    }
                    Castle | UpgradeWalls => {
                        if threatened {
                            480
                        } else {
                            50
                        }
                    }
                    YamRelayStation if self.profile == ProxyProfile::V8Mongols => {
                        let first_expansion = self
                            .ctx
                            .own_cities
                            .iter()
                            .filter(|city| !city.is_capital)
                            .map(|city| city.id)
                            .min();
                        if cities >= 5 && self.ctx.view.turn >= 60 && first_expansion == Some(c.id)
                        {
                            980
                        } else {
                            -200
                        }
                    }
                    StarFort | GreatLibrary | Pyramids | HagiaSophia | EiffelTower
                    | IterFusionReactor | RoyalArsenal | GrandBazaar | YamRelayStation
                    | ImperialDiwan | Roadworks | AirDefence => -200,
                    ResearchLab => 520,
                    Factory => 440,
                    Agoge => {
                        if self.profile == ProxyProfile::V8Sparta
                            && !c.is_capital
                            && cities >= 3
                            && melee >= 5
                        {
                            1100
                        } else {
                            80
                        }
                    }
                }
            }
        }
    }

    fn exposure(&self, h: Hex) -> i32 {
        let units: i32 = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| e.military && e.kind != UnitKind::Scout)
            .map(|e| {
                let d = h.distance(e.pos);
                if e.ranged > 0 && d <= e.range {
                    e.ranged
                } else if d <= e.max_moves && self.ctx.reachable(e.pos, h) {
                    e.strength
                } else {
                    0
                }
            })
            .sum();
        let cities: i32 = self
            .ctx
            .enemy_cities
            .iter()
            .filter(|c| legatum_core::city_fires(c) && c.pos.distance(h) <= 2)
            .map(|c| c.strength)
            .sum();
        units + cities
    }

    /// Worst-roll damage from visible enemies able to attack this arrival. Friendly
    /// screens block routes; unseen troops and hidden orders are deliberately unknown.
    fn incoming(&self, u: &UnitView, h: Hex) -> i32 {
        let key = (u.id, h);
        if let Some(damage) = self.incoming_cache.borrow().get(&key) {
            return *damage;
        }
        let damage = self.incoming_uncached(u, h);
        self.incoming_cache.borrow_mut().insert(key, damage);
        damage
    }

    /// Our city at `h` with HP left, which takes every attack on its tile (core
    /// `combat::city_tile_defender`), and its defense strength.
    fn shielding_city(&self, h: Hex) -> Option<(i32, i32)> {
        let c = self
            .ctx
            .own_cities
            .iter()
            .find(|c| c.pos == h && c.hp > 0)?;
        Some((c.hp, c.strength))
    }

    fn ranged_incoming(&self, u: &UnitView) -> i32 {
        // Ranged fire on a city with HP hits the city, never its garrison.
        if u.military && self.shielding_city(u.pos).is_some() {
            return self.city_incoming(u, u.pos);
        }
        let terrain = self
            .ctx
            .view
            .tile(u.pos)
            .and_then(|t| t.terrain)
            .unwrap_or(Terrain::Grassland);
        let defense = legatum_core::combat::unit_defense_total(
            self.ctx.view.faction_of(u.owner),
            u.kind,
            u.hp,
            terrain,
            u.fortify,
            u.level,
        );
        let units: i32 = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| e.ranged > 0 && e.pos.distance(u.pos) <= e.range)
            .map(|e| {
                legatum_core::combat::damage(
                    legatum_core::combat::unit_ranged_total(
                        self.ctx.view.faction_of(e.owner),
                        e.kind,
                        e.hp,
                        e.level,
                    ),
                    defense,
                    120,
                )
            })
            .sum();
        units + self.city_incoming(u, u.pos)
    }

    fn incoming_uncached(&self, u: &UnitView, h: Hex) -> i32 {
        let terrain = self
            .ctx
            .view
            .tile(h)
            .and_then(|t| t.terrain)
            .unwrap_or(Terrain::Grassland);
        let defense = legatum_core::combat::unit_defense_total(
            self.ctx.view.faction_of(u.owner),
            u.kind,
            u.hp,
            terrain,
            if h == u.pos { u.fortify } else { 0 },
            u.level,
        );
        let shield = self.shielding_city(h).filter(|_| u.military);
        let worst = |attack: i32, vs_city: i32| {
            (
                legatum_core::combat::damage(attack, defense, 120),
                shield.map_or(0, |(_, city)| {
                    legatum_core::combat::damage(vs_city, city, 120)
                }),
            )
        };
        // (damage to the unit, damage to a shielding city, ranged) per visible enemy.
        let attacks: Vec<(i32, i32, bool)> = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| e.military)
            .map(|e| {
                let hp = e.hp - self.damage.get(&e.pos).copied().unwrap_or(0);
                let faction = self.ctx.view.faction_of(e.owner);
                if e.ranged > 0 && e.pos.distance(h) <= e.range && (hp > 0 || h == u.pos) {
                    let attack = legatum_core::combat::unit_ranged_total(
                        faction,
                        e.kind,
                        if h == u.pos { e.hp } else { hp },
                        e.level,
                    );
                    let (to_unit, to_city) = worst(
                        attack,
                        attack + legatum_core::data::siege_city_bonus(e.kind),
                    );
                    return (to_unit, to_city, true);
                }
                if hp <= 0 || e.pos.distance(h) > e.max_moves {
                    return (0, 0, false);
                }
                let path = find_path(&self.map, e.pos, h, |p| {
                    if p != h
                        && self
                            .ctx
                            .view
                            .units
                            .iter()
                            .any(|v| v.military && v.pos == p && v.id != u.id)
                    {
                        return None;
                    }
                    self.ctx.move_cost(p)
                });
                let reachable = path.is_some_and(|p| {
                    let mut moves = e.max_moves;
                    p.iter().all(|p| {
                        let cost = self.ctx.move_cost(*p).unwrap_or(100);
                        let ok = can_step(moves, e.max_moves, cost);
                        moves = (moves - cost).max(0);
                        ok
                    })
                });
                if reachable {
                    let attack =
                        legatum_core::combat::unit_attack_total(faction, e.kind, hp, e.level);
                    let (to_unit, to_city) = worst(attack, attack);
                    (to_unit, to_city, false)
                } else {
                    (0, 0, false)
                }
            })
            .collect();
        // Our city absorbs every attack while it has HP: the garrison is exposed only if
        // the worst case breaks the city this turn, and then only to melee.
        let units: i32 = match shield {
            Some((city_hp, _)) if attacks.iter().map(|a| a.1).sum::<i32>() < city_hp => 0,
            Some(_) => attacks.iter().filter(|a| !a.2).map(|a| a.0).sum(),
            None => attacks.iter().map(|a| a.0).sum(),
        };
        units + self.city_incoming(u, h)
    }

    fn retreat(&mut self, u: &UnitView) -> bool {
        let incoming = self.incoming(u, u.pos);
        let mut spots: Vec<_> = u
            .pos
            .within(u.max_moves)
            .into_iter()
            .filter(|h| self.free(u, *h))
            .filter_map(|h| {
                let damage = self.incoming(u, h);
                let path = self.path(u, h, false)?;
                let mut moves = u.max_moves;
                let reachable = path.iter().all(|p| {
                    let cost = self.ctx.move_cost(*p).unwrap_or(100);
                    let ok = can_step(moves, u.max_moves, cost);
                    moves = (moves - cost).max(0);
                    ok
                });
                (reachable && damage < incoming).then_some((
                    damage,
                    Reverse(
                        self.ctx
                            .view
                            .tile(h)
                            .is_some_and(|t| t.owner == Some(u.owner)),
                    ),
                    h,
                ))
            })
            .collect();
        spots.sort();
        for (_, _, h) in spots {
            if self.go(u, h, false) {
                return true;
            }
        }
        false
    }

    fn free(&self, u: &UnitView, h: Hex) -> bool {
        self.ctx.move_cost(h).is_some()
            && !self.reserved.contains(&(u.military, h))
            && !self
                .ctx
                .view
                .units
                .iter()
                .any(|v| v.id != u.id && v.pos == h && v.military == u.military)
    }

    fn path(&self, u: &UnitView, to: Hex, attack: bool) -> Option<Vec<Hex>> {
        let open = |h| {
            self.ctx
                .view
                .tile(h)
                .is_some_and(|t| self.ctx.view.passage_allowed(u.owner, u.kind, t.owner))
        };
        let exits = (!open(u.pos)).then(|| legatum_core::path::exit_distances(&self.map, open));
        legatum_core::path::find_path_by_step(&self.map, u.pos, to, |from, h| {
            if !legatum_core::path::border_step(&self.map, from, h, open, exits.as_deref()) {
                return None;
            }
            let i = self.ctx.view.index(h)?;
            let hostile = self.ctx.hostile_at[i];
            let defended = self
                .ctx
                .enemy_units
                .iter()
                .any(|e| e.military && e.pos == h)
                || self.ctx.enemy_cities.iter().any(|c| c.pos == h && c.hp > 0);
            if attack && h == to && (!self.reserved.contains(&(u.military, h)) || defended) {
                return self.ctx.move_cost(h);
            }
            self.ctx.move_cost(h).filter(|_| {
                self.free(u, h)
                    && !hostile
                    && !self.ctx.neutral_at[i]
                    && (u.military || !self.ctx.settler_danger[i])
            })
        })
    }

    fn go(&mut self, u: &UnitView, to: Hex, attack: bool) -> bool {
        if !attack
            && self.ctx.view.cities.iter().any(|c| {
                c.pos == to
                    && !self.ctx.view.same_team(u.owner, c.owner)
                    && self.ctx.view.allied(u.owner, c.owner)
            })
        {
            return false;
        }
        let Some(path) = self.path(u, to, attack) else {
            return false;
        };
        let mut moves = u.max_moves;
        let mut end = u.pos;
        let mut steps = Vec::new();
        for h in path {
            let cost = self.ctx.move_cost(h).expect("known path");
            if !can_step(moves, u.max_moves, cost) {
                break;
            }
            moves = (moves - cost).max(0);
            steps.push(h);
            end = h;
        }
        if end == u.pos {
            return false;
        }
        if !attack && u.military {
            let incoming = self.incoming(u, end);
            if incoming >= u.hp - 25 && incoming >= self.incoming(u, u.pos) {
                return false;
            }
        }
        self.reserved.insert((u.military, end));
        self.orders.push(Order::MoveUnitPath {
            unit: u.id,
            to: end,
            path: steps,
            stop_on_block: false,
        });
        self.incoming_cache.borrow_mut().clear();
        true
    }

    fn hold(&mut self, u: &UnitView) {
        self.reserved.insert((u.military, u.pos));
        self.orders.push(Order::SkipUnit { unit: u.id });
    }

    fn recover(&mut self, u: &UnitView) -> bool {
        if u.hp >= if self.fights_wounded() { 25 } else { 50 } {
            return false;
        }
        if self.profile == ProxyProfile::V8Sparta
            && self.fights_wounded()
            && let Some(home) = self.ctx.nearest_own_city(u.pos)
        {
            let mut haven: Vec<_> = home
                .pos
                .within(1)
                .into_iter()
                .filter(|h| self.free(u, *h) && self.incoming(u, *h) == 0)
                .collect();
            haven.sort_by_key(|h| (u.pos.distance(*h), *h));
            for h in haven {
                if h == u.pos {
                    self.hold(u);
                    return true;
                }
                if self.go(u, h, false) {
                    return true;
                }
            }
        }
        if self.exposure(u.pos) == 0 {
            self.hold(u);
            return true;
        }
        let mut spots = u
            .pos
            .within(u.max_moves)
            .into_iter()
            .filter(|h| self.free(u, *h) && self.exposure(*h) < self.exposure(u.pos))
            .collect::<Vec<_>>();
        spots.sort_by_key(|h| {
            (
                self.exposure(*h),
                Reverse(
                    self.ctx
                        .view
                        .tile(*h)
                        .is_some_and(|t| t.owner == Some(u.owner)),
                ),
                *h,
            )
        });
        for h in spots {
            if self.go(u, h, false) {
                return true;
            }
        }
        false
    }

    fn settler(&mut self, u: &UnitView) {
        let field = self.ctx.settler_distance_field(u.pos);
        let mut sites: Vec<_> = self
            .ctx
            .site_score
            .iter()
            .enumerate()
            .filter_map(|(i, score)| {
                let score = (*score)?;
                let h = self.ctx.hex_at(i);
                if field[i] == UNREACHABLE
                    || self.ctx.settler_danger[i]
                    || self.sites.iter().any(|s| s.distance(h) <= MIN_CITY_GAP)
                    || self
                        .ctx
                        .enemy_units
                        .iter()
                        .any(|e| e.kind == UnitKind::Settler && e.pos.distance(h) <= MIN_CITY_GAP)
                {
                    return None;
                }
                let faction = self.ctx.view.faction_of(u.owner);
                let mut worked: Vec<_> = h
                    .neighbors()
                    .into_iter()
                    .filter_map(|n| self.ctx.view.tile(n))
                    .filter(|t| t.owner.is_none() || t.owner == Some(u.owner))
                    .filter_map(|t| t.terrain)
                    .map(|t| legatum_core::data::terrain_yields(faction, t))
                    .collect();
                worked.sort_by_key(|y| {
                    Reverse(legatum_core::economy::tile_score(
                        *y,
                        legatum_core::CityFocus::Balanced,
                    ))
                });
                let center = legatum_core::data::CITY_CENTER_YIELDS
                    + legatum_core::data::terrain_yields(faction, self.ctx.view.tile(h)?.terrain?);
                let first = worked.iter().take(2).fold(center, |sum, y| sum + *y);
                let supply: i32 = if self.profile == ProxyProfile::V8Mongols {
                    0
                } else {
                    self.ctx
                        .view
                        .supply
                        .iter()
                        .filter(|s| s.revealed && s.supplied.total == 0)
                        .map(|s| {
                            i32::from(h.within(1).into_iter().any(|n| {
                                self.ctx.view.tile(n).is_some_and(|t| {
                                    t.resource == Some(s.resource)
                                        && t.owner.is_none_or(|owner| owner == u.owner)
                                })
                            })) * 180
                        })
                        .sum()
                };
                let value = score / 3
                    + first.production.max(3) * 45
                    + (first.food - 4).clamp(-2, 5) * 18
                    + supply;
                let first_city = self.ctx.own_cities.is_empty();
                if first_city && field[i] > u.max_moves * 3 {
                    return None;
                }
                let dist_weight = if self.profile == ProxyProfile::V8Mongols {
                    50
                } else {
                    10
                };
                let value = if first_city {
                    value - 20 * ((field[i] + u.max_moves - 1) / u.max_moves)
                } else {
                    value * 100 / (100 + dist_weight * field[i])
                };
                let value = value
                    + if first_city && self.ctx.view.turn >= 4 && h == u.pos {
                        10000
                    } else {
                        0
                    };
                Some((Reverse(value + i32::from(h == u.pos) * 15), h))
            })
            .collect();
        sites.sort();
        for (_, h) in sites {
            if h == u.pos {
                self.sites.push(h);
                self.orders.push(Order::FoundCity { unit: u.id });
                return;
            }
            if self.go(u, h, false) {
                self.sites.push(h);
                return;
            }
        }
        // A dead scout or closed border can exhaust the known settlement sites.
        // Reveal more land by walking a known safe route, instead of holding a
        // trained settler at home for the rest of the game.
        let mut frontier: Vec<_> = self
            .ctx
            .frontier
            .iter()
            .copied()
            .filter_map(|h| {
                let i = self.ctx.view.index(h)?;
                let d = field[i];
                (h != u.pos && d != UNREACHABLE && !self.ctx.settler_danger[i])
                    .then(|| (d * 10 - self.ctx.unexplored_near(h) * 3, h))
            })
            .collect();
        frontier.sort();
        for (_, h) in frontier {
            if self.go(u, h, false) {
                return;
            }
        }
        self.hold(u);
    }

    fn explore(&mut self, u: &UnitView) {
        if u.kind == UnitKind::Scout {
            let mut cities: Vec<_> = self
                .ctx
                .enemy_cities
                .iter()
                .filter(|c| c.visible && c.hp <= 20 && u.pos.distance(c.pos) <= u.max_moves)
                .map(|c| c.pos)
                .collect();
            cities.sort_by_key(|h| (u.pos.distance(*h), *h));
            for h in cities {
                if forecast_attack_mode(self.ctx.view, u.id, h, AttackMode::Melee)
                    .is_some_and(|f| f.win_chance == 100 && f.loss_chance == 0)
                    && self.incoming(u, h) < u.hp - 25
                    && self.go(u, h, true)
                {
                    return;
                }
            }
        }
        if self.capture_settler(u) {
            return;
        }
        if u.kind == UnitKind::Scout && self.exposure(u.pos) > 0 {
            let mut safe: Vec<_> = u
                .pos
                .within(u.max_moves)
                .into_iter()
                .filter(|h| self.free(u, *h) && self.exposure(*h) == 0)
                .collect();
            safe.sort_by_key(|h| (u.pos.distance(*h), *h));
            for h in safe {
                if self.path(u, h, false).is_some_and(|p| {
                    p.iter()
                        .map(|h| self.ctx.move_cost(*h).unwrap_or(100))
                        .sum::<i32>()
                        <= u.max_moves
                }) && self.go(u, h, false)
                {
                    return;
                }
            }
        }
        if self.recover(u) {
            return;
        }
        if u.kind == UnitKind::Scout && self.stalk_settler(u) {
            return;
        }
        if u.kind == UnitKind::Scout && self.profile_scout_patrol(u) {
            return;
        }
        let field = self.ctx.distance_field(u.pos, true);
        let mut frontier: Vec<_> = self
            .ctx
            .frontier
            .iter()
            .copied()
            .filter(|h| *h != u.pos && self.exposure(*h) == 0)
            .filter_map(|h| {
                let d = field[self.ctx.view.index(h)?];
                let ruin = self.ctx.view.tile(h)?.ruin;
                (d != UNREACHABLE).then(|| {
                    (
                        d * 10 - self.ctx.unexplored_near(h) * 4 - i32::from(ruin) * 40,
                        h,
                    )
                })
            })
            .collect();
        frontier.sort();
        for (_, h) in frontier {
            if self.go(u, h, false) {
                return;
            }
        }
        self.hold(u);
    }

    fn profile_scout_patrol(&mut self, u: &UnitView) -> bool {
        match self.profile {
            ProxyProfile::V8Mongols => {
                // Keep one mobile Scout near a known rival's settlement corridor during the
                // early Settler wave.
                if (22..=30).contains(&self.ctx.view.turn)
                    && self
                        .ctx
                        .own_units
                        .iter()
                        .filter(|v| v.kind == UnitKind::Scout)
                        .map(|v| v.id)
                        .nth(1)
                        .or_else(|| {
                            self.ctx
                                .own_units
                                .iter()
                                .filter(|v| v.kind == UnitKind::Scout)
                                .map(|v| v.id)
                                .min()
                        })
                        == Some(u.id)
                    && let Some(home) = self.ctx.own_cities.iter().find(|c| c.is_capital)
                    && let Some(rival) = self
                        .ctx
                        .view
                        .cities
                        .iter()
                        .filter(|c| !self.ctx.view.same_team(c.owner, home.owner))
                        .filter(|c| (5..=12).contains(&home.pos.distance(c.pos)))
                        .min_by_key(|c| (u.pos.distance(c.pos), c.id))
                {
                    let mut watch: Vec<_> = rival
                        .pos
                        .within(2)
                        .into_iter()
                        .filter(|h| (1..=2).contains(&h.distance(rival.pos)))
                        .filter(|h| h.distance(home.pos) < rival.pos.distance(home.pos))
                        .filter(|h| self.free(u, *h) && self.exposure(*h) == 0)
                        .collect();
                    watch.sort_by_key(|h| {
                        (h.distance(rival.pos), Reverse(h.r), u.pos.distance(*h), *h)
                    });
                    for h in watch {
                        if h == u.pos {
                            self.hold(u);
                            return true;
                        }
                        if self.go(u, h, false) {
                            return true;
                        }
                    }
                }
                false
            }
            ProxyProfile::V8Sparta => {
                // Follow the starting Scout's western approach long enough to reveal the
                // near neighbour before its first Wall closes the cheap-conquest window.
                if self.ctx.view.turn <= 12
                    && let Some(home) = self.ctx.own_cities.iter().find(|c| c.is_capital)
                    && !self.ctx.view.cities.iter().any(|c| {
                        !self.ctx.view.same_team(c.owner, home.owner) && c.pos.q < home.pos.q
                    })
                {
                    let field = self.ctx.distance_field(u.pos, true);
                    let mut west: Vec<_> = self
                        .ctx
                        .frontier
                        .iter()
                        .copied()
                        .filter(|h| h.q <= home.pos.q - 2 && h.r <= home.pos.r)
                        .filter(|h| self.exposure(*h) == 0)
                        .filter_map(|h| {
                            let d = field[self.ctx.view.index(h)?];
                            (d != UNREACHABLE)
                                .then_some((d * 5 - self.ctx.unexplored_near(h) * 4 + h.q * 10, h))
                        })
                        .collect();
                    west.sort();
                    for (_, h) in west {
                        if self.go(u, h, false) {
                            return true;
                        }
                    }
                }
                // The first war is already fixed by T24. Search the nearer eastern
                // corridor now so the army knows its next neighbour when that war ends.
                if (24..=35).contains(&self.ctx.view.turn)
                    && let Some(home) = self.ctx.own_cities.iter().find(|c| c.is_capital)
                    && self.ctx.view.cities.iter().any(|c| {
                        !self.ctx.view.same_team(c.owner, home.owner) && c.pos.q < home.pos.q
                    })
                    && !self.ctx.view.cities.iter().any(|c| {
                        !self.ctx.view.same_team(c.owner, home.owner) && c.pos.q > home.pos.q + 4
                    })
                {
                    let field = self.ctx.distance_field(u.pos, true);
                    let mut corridor: Vec<_> = self
                        .ctx
                        .frontier
                        .iter()
                        .copied()
                        .filter(|h| h.q > home.pos.q + 2 && h.r < home.pos.r)
                        .filter(|h| (4..=10).contains(&h.distance(home.pos)))
                        .filter(|h| self.exposure(*h) == 0)
                        .filter_map(|h| {
                            let d = field[self.ctx.view.index(h)?];
                            (d != UNREACHABLE).then_some((
                                (h.distance(home.pos) - 7).abs() * 8 + d * 6
                                    - self.ctx.unexplored_near(h) * 5,
                                h,
                            ))
                        })
                        .collect();
                    corridor.sort();
                    for (_, h) in corridor {
                        if self.go(u, h, false) {
                            return true;
                        }
                    }
                }
                false
            }
            ProxyProfile::V6 | ProxyProfile::V7 => false,
        }
    }

    fn army(&mut self, u: &UnitView) {
        if self.capture_settler(u) {
            return;
        }
        // Preserve veterans instead of firing from a tile on which the visible
        // counterattack kills them. A retreat must actually arrive safely this turn.
        let danger = self.incoming(u, u.pos);
        if (danger >= u.hp - self.retreat_margin()
            || self.rotating.contains(&u.id)
            || self.needs_rotation(u))
            && self.retreat(u)
        {
            return;
        }
        if self.upgrade(u) {
            return;
        }
        let projected = if u.ranged == 0 {
            self.after_volley()
        } else {
            self.ctx.view.clone()
        };
        let mut shots = Vec::new();
        let targets: BTreeSet<_> = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| e.military)
            .map(|e| e.pos)
            .chain(
                self.ctx
                    .enemy_cities
                    .iter()
                    .filter(|c| c.visible)
                    .map(|c| c.pos),
            )
            .collect();
        for h in targets {
            let mode = if u.ranged > 0 {
                AttackMode::Ranged
            } else {
                AttackMode::Melee
            };
            if u.pos.distance(h) > if u.ranged > 0 { u.range } else { u.max_moves } {
                continue;
            }
            let Some(f) = forecast_attack_mode(&projected, u.id, h, mode) else {
                continue;
            };
            // The defender is a unit (a field unit, or the garrison of a fallen city);
            // a city with HP shields its garrison (core `combat::city_tile_defender`).
            let garrison = projected
                .units
                .iter()
                .any(|e| e.military && e.owner != u.owner && e.pos == h)
                && f.garrison.as_ref().is_none_or(|g| !g.shielded);
            // A melee win captures when it beats the city's last layer.
            let last_layer = f.garrison.as_ref().is_none_or(|g| !g.shielded);
            let city = projected
                .cities
                .iter()
                .find(|c| c.owner != u.owner && c.pos == h);
            if self.profile == ProxyProfile::V8Sparta
                && city.is_some_and(|c| c.walls && !self.assault_ready(c))
            {
                continue;
            }
            let remaining = f.defender_hp
                - if u.ranged > 0 {
                    self.damage.get(&h).copied().unwrap_or(0)
                } else {
                    0
                };
            if u.ranged > 0 {
                if remaining <= 0 {
                    continue;
                }
            } else {
                let assault = !self.profile.is_v6() && city.is_some() && self.assault_force(h) >= 2;
                let reserve = if self.fights_wounded() {
                    0
                } else if f.win_chance >= 90 {
                    10
                } else {
                    30
                };
                let loss_cap = if assault || self.fights_wounded() {
                    25
                } else {
                    10
                };
                if f.loss_chance > loss_cap
                    || f.expected_damage_to_attacker >= u.hp - reserve
                    || (!assault
                        && f.expected_damage_to_attacker > f.expected_damage_to_defender
                        && remaining > 30)
                {
                    continue;
                }
                let Some(path) = self.path(u, h, true) else {
                    continue;
                };
                let mut moves = u.max_moves;
                if !path.iter().all(|p| {
                    let cost = self.ctx.move_cost(*p).expect("path");
                    let ok = can_step(moves, u.max_moves, cost);
                    moves = (moves - cost).max(0);
                    ok
                }) {
                    continue;
                }
            }
            let key = (
                i32::from(u.ranged == 0 && city.is_some() && last_layer && f.win_chance >= 90)
                    * 1000
                    + i32::from(garrison) * 100
                    + i32::from(self.ctx.own_cities.iter().any(|c| c.pos.distance(h) <= 3)) * 100
                    + f.expected_damage_to_defender * 100 / remaining.max(1),
                Reverse(h),
            );
            let guaranteed = legatum_core::combat::damage(
                f.attacker_strength.total,
                f.defender_strength.total,
                80,
            );
            shots.push((key, h, guaranteed));
        }
        shots.sort_by_key(|s| Reverse(s.0));
        for (_, h, damage) in shots {
            if u.ranged > 0 {
                self.reserved.insert((true, u.pos));
                self.orders.push(Order::RangedAttack {
                    unit: u.id,
                    target: h,
                });
            } else if !self.go(u, h, true) {
                continue;
            }
            if u.ranged > 0 {
                *self.damage.entry(h).or_default() += damage;
                self.incoming_cache.borrow_mut().clear();
            }
            return;
        }
        let besieging = !self.profile.is_v6()
            && self.target.is_some_and(|id| {
                self.ctx.view.cities.iter().any(|c| {
                    c.id == id
                        && self.ctx.view.at_war(u.owner, c.owner)
                        && c.pos.distance(u.pos) <= 2
                })
            });
        if u.hp < self.rest_hp() && danger == 0 && !(besieging && u.hp >= 40) {
            self.hold(u);
            return;
        }
        if self.recover(u) {
            return;
        }
        if self.capture_settler(u) {
            return;
        }
        if self.profile.is_v6() {
            if self.goal_garrison(u) {
                return;
            }
            if self.intercept(u) {
                return;
            }
        } else {
            let at_front = self.profile == ProxyProfile::V8Sparta
                && self.ctx.own_cities.len() >= 5
                && self.target.is_some_and(|id| {
                    self.ctx.view.cities.iter().any(|c| {
                        c.id == id
                            && self.ctx.view.at_war(u.owner, c.owner)
                            && u.pos.distance(c.pos) <= 6
                            && self.assault_force(c.pos) >= 3
                    })
                });
            if !at_front && self.guard_city(u) {
                return;
            }
            if !at_front && self.intercept(u) {
                return;
            }
        }
        // Hold a fresh capture against visible counterattacks until the city recovers.
        if u.ranged == 0
            && self.ctx.own_cities.iter().any(|c| {
                c.pos == u.pos
                    && c.hp < c.max_hp
                    && self
                        .ctx
                        .enemy_units
                        .iter()
                        .any(|e| e.military && e.pos.distance(c.pos) <= 4)
            })
        {
            self.hold(u);
            return;
        }
        if self.seek_rival(u) {
            self.explore(u);
            return;
        }
        if !self.profile.is_v6() && u.ranged == 0 && self.stalk_settler(u) {
            return;
        }
        if self.march(u) {
            return;
        }
        self.explore(u);
    }

    /// With no rival city known (the scouts are dead or never found it), one infantryman
    /// looks for it while the rest of the army waits: a campaign needs a target.
    fn seek_rival(&self, u: &UnitView) -> bool {
        if self.profile.is_v6() {
            return self.duel
                && self.phase != Phase::Expand
                && self.target.is_none()
                && self.rival_unknown()
                && u.ranged == 0
                && u.kind != UnitKind::Scout
                && !self.ctx.own_units.iter().any(|v| v.kind == UnitKind::Scout)
                && self
                    .ctx
                    .own_units
                    .iter()
                    .filter(|v| v.military && v.ranged == 0 && v.kind != UnitKind::Scout)
                    .map(|v| v.id)
                    .min()
                    == Some(u.id);
        }
        let mut infantry: Vec<_> = self
            .ctx
            .own_units
            .iter()
            .filter(|v| v.military && v.ranged == 0 && v.kind != UnitKind::Scout)
            .map(|v| v.id)
            .collect();
        infantry.sort();
        let has_scout = self.ctx.own_units.iter().any(|v| v.kind == UnitKind::Scout);
        self.target.is_none()
            && self.rival_unknown()
            && u.ranged == 0
            && u.kind != UnitKind::Scout
            && infantry
                .iter()
                .take(if has_scout { 1 } else { 2 })
                .any(|id| *id == u.id)
    }

    fn capture_settler(&mut self, u: &UnitView) -> bool {
        let mut targets: Vec<_> = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| e.kind == UnitKind::Settler && u.pos.distance(e.pos) <= u.max_moves)
            .map(|e| e.pos)
            .filter(|h| {
                !self.ctx.enemy_cities.iter().any(|c| c.pos == *h)
                    && !self
                        .ctx
                        .enemy_units
                        .iter()
                        .any(|e| e.military && e.pos == *h)
                    && self.incoming(u, *h) < u.hp - 25
            })
            .collect();
        targets.sort_by_key(|h| (u.pos.distance(*h), *h));
        for h in targets {
            if self.path(u, h, true).is_some_and(|path| {
                let mut moves = u.max_moves;
                path.iter().all(|p| {
                    let cost = self.ctx.move_cost(*p).unwrap_or(100);
                    let ok = can_step(moves, u.max_moves, cost);
                    moves = (moves - cost).max(0);
                    ok
                })
            }) && self.go(u, h, true)
            {
                return true;
            }
        }
        false
    }

    /// Home cities stay lightly guarded: one unit, and only where a rival army is in sight.
    fn guard_city(&mut self, u: &UnitView) -> bool {
        let busy = |v: &UnitView| {
            self.target.is_some_and(|id| {
                self.ctx
                    .view
                    .cities
                    .iter()
                    .any(|c| c.id == id && c.pos.distance(v.pos) <= 3)
            })
        };
        for city in &self.ctx.own_cities {
            let threatened = self.ctx.enemy_units.iter().any(|e| {
                e.military
                    && !e.owner.is_barbarian()
                    && e.kind != UnitKind::Scout
                    && e.pos.distance(city.pos) <= 3
            });
            if !threatened {
                continue;
            }
            if self
                .ctx
                .own_units
                .iter()
                .any(|v| v.military && v.id != u.id && v.pos == city.pos)
            {
                continue;
            }
            let nearest = self
                .ctx
                .own_units
                .iter()
                .filter(|v| {
                    v.military
                        && v.kind != UnitKind::Scout
                        && !self.committed.contains(&v.id)
                        && !busy(v)
                        && v.pos.distance(city.pos) <= 8
                })
                .min_by_key(|v| (v.pos.distance(city.pos), v.id));
            if nearest.is_some_and(|v| v.id == u.id) {
                if u.pos == city.pos {
                    self.hold(u);
                    return true;
                }
                return self.go(u, city.pos, false);
            }
        }
        false
    }

    fn intercept(&mut self, u: &UnitView) -> bool {
        let threat = self
            .ctx
            .enemy_units
            .iter()
            .filter(|e| e.military && e.kind != UnitKind::Scout && e.pos.distance(u.pos) <= 6)
            .filter(|e| {
                self.ctx
                    .own_cities
                    .iter()
                    .any(|c| c.pos.distance(e.pos) <= 3)
            })
            .min_by_key(|e| (u.pos.distance(e.pos), e.id));
        let Some(enemy) = threat else {
            return false;
        };
        let radius = if u.ranged > 0 { u.range } else { 1 };
        let field = self.ctx.distance_field(u.pos, false);
        let mut positions: Vec<_> = enemy
            .pos
            .ring(radius)
            .into_iter()
            .filter(|h| self.free(u, *h))
            .filter_map(|h| {
                let distance = field[self.ctx.view.index(h)?];
                (distance != UNREACHABLE).then(|| (distance * 8 + self.incoming(u, h) * 3, h))
            })
            .collect();
        positions.sort();
        for (_, h) in positions {
            if h == u.pos {
                self.hold(u);
                return true;
            }
            if self.go(u, h, false) {
                return true;
            }
        }
        false
    }

    fn goal_garrison(&mut self, u: &UnitView) -> bool {
        if !self.goal_pending(Faction::Sparta) || !legatum_core::data::sparta_home_guard(u.kind) {
            return false;
        }
        let mut assigned = BTreeSet::new();
        for city in self
            .ctx
            .own_cities
            .clone()
            .into_iter()
            .filter(|c| c.walls)
            .take(2)
        {
            let nearest = self
                .ctx
                .own_units
                .iter()
                .filter(|v| {
                    legatum_core::data::sparta_home_guard(v.kind) && !assigned.contains(&v.id)
                })
                .min_by_key(|v| {
                    (
                        legatum_core::data::is_veteran_infantry(v.kind),
                        v.pos.distance(city.pos),
                        v.id,
                    )
                });
            if let Some(v) = nearest {
                assigned.insert(v.id);
                if v.id == u.id {
                    if u.pos == city.pos {
                        self.hold(u);
                        return true;
                    }
                    return self.go(u, city.pos, false);
                }
            }
        }
        if assigned.len() == 2 && legatum_core::data::is_veteran_infantry(u.kind) && u.hp >= 80 {
            let mut positions: Vec<_> = self
                .ctx
                .view
                .tiles
                .iter()
                .enumerate()
                .filter_map(|(i, t)| {
                    let h = self.ctx.hex_at(i);
                    (t.owner
                        .is_some_and(|owner| self.ctx.view.at_war(u.owner, owner))
                        && self.free(u, h)
                        && self.exposure(h) == 0)
                        .then_some(h)
                })
                .collect();
            positions.sort_by_key(|h| (u.pos.distance(*h), *h));
            for h in positions {
                if h == u.pos {
                    self.hold(u);
                    return true;
                }
                if self.go(u, h, false) {
                    return true;
                }
            }
        }
        false
    }
}
