//! Learned decision heads on top of Hard (an experiment; no game level uses them).
//!
//! Two small integer linear heads read features from the seat's own `PlayerView` and choose
//! among actions Hard already has. Each head's first action keeps Hard's order, and
//! `HeadWeights::keep` scores only that action, so the starting point plays exactly as Hard.
//! - Unit head, per own land military unit: keep, hold this turn, go to the nearest own city,
//!   go to the most threatened own city.
//! - City head, per own city: keep, build the strongest melee unit, build the strongest ranged
//!   unit, build Walls, buy the strongest defender.
//!
//! Weights are fixed point (1024 = 1.0); features are scaled to about 0..1024.

use crate::{Brain, ScriptedBrain};
use legatum_core::data::{unit_class, unit_stats};
use legatum_core::view::{CityView, PlayerView, UnitView};
use legatum_core::{BuildingKind, CityId, Hex, Order, PlayerId, ProductionItem, UnitClass, UnitId};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

pub const UNIT_FEATURES: usize = 16;
pub const UNIT_ACTIONS: usize = 4;
pub const CITY_FEATURES: usize = 15;
pub const CITY_ACTIONS: usize = 5;
const ONE: i64 = 1024;

/// Head weights, one row of feature weights per action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadWeights {
    pub unit: Vec<[i32; UNIT_FEATURES]>,
    pub city: Vec<[i32; CITY_FEATURES]>,
}

impl HeadWeights {
    /// Every head keeps Hard's order: the keep action's bias is 1.0, everything else 0.
    pub fn keep() -> Self {
        let mut unit = vec![[0; UNIT_FEATURES]; UNIT_ACTIONS];
        let mut city = vec![[0; CITY_FEATURES]; CITY_ACTIONS];
        unit[0][0] = ONE as i32;
        city[0][0] = ONE as i32;
        Self { unit, city }
    }

    pub fn len() -> usize {
        UNIT_ACTIONS * UNIT_FEATURES + CITY_ACTIONS * CITY_FEATURES
    }

    /// Flat parameter vector, unit rows first.
    pub fn to_flat(&self) -> Vec<i32> {
        self.unit
            .iter()
            .flat_map(|r| r.iter().copied())
            .chain(self.city.iter().flat_map(|r| r.iter().copied()))
            .collect()
    }

    pub fn from_flat(flat: &[i32]) -> Self {
        assert_eq!(flat.len(), Self::len());
        let (u, c) = flat.split_at(UNIT_ACTIONS * UNIT_FEATURES);
        Self {
            unit: u
                .chunks(UNIT_FEATURES)
                .map(|r| r.try_into().expect("unit row"))
                .collect(),
            city: c
                .chunks(CITY_FEATURES)
                .map(|r| r.try_into().expect("city row"))
                .collect(),
        }
    }
}

/// How often each action was chosen (diagnostics shared across games).
#[derive(Debug, Default)]
pub struct HeadStats {
    pub unit: [AtomicU64; UNIT_ACTIONS],
    pub city: [AtomicU64; CITY_ACTIONS],
}

impl HeadStats {
    pub fn snapshot(&self) -> (Vec<u64>, Vec<u64>) {
        (
            self.unit
                .iter()
                .map(|c| c.load(Ordering::Relaxed))
                .collect(),
            self.city
                .iter()
                .map(|c| c.load(Ordering::Relaxed))
                .collect(),
        )
    }
}

/// Hard plus the heads.
pub struct HeadsBrain {
    inner: ScriptedBrain,
    weights: HeadWeights,
    stats: Option<Arc<HeadStats>>,
    /// The weights only keep Hard's orders, so the heads are skipped.
    passthrough: bool,
}

impl HeadsBrain {
    pub fn new(inner: ScriptedBrain, weights: HeadWeights, stats: Option<Arc<HeadStats>>) -> Self {
        let passthrough = weights == HeadWeights::keep();
        Self {
            inner,
            weights,
            stats,
            passthrough,
        }
    }
}

fn choose<const F: usize>(rows: &[[i32; F]], x: &[i64; F], available: &[bool]) -> usize {
    let mut best = (0, i64::MIN);
    for (a, row) in rows.iter().enumerate() {
        if !available[a] {
            continue;
        }
        let score: i64 = row.iter().zip(x).map(|(w, v)| i64::from(*w) * v).sum();
        if score > best.1 {
            best = (a, score);
        }
    }
    best.0
}

fn cap(v: i64) -> i64 {
    v.clamp(-ONE, ONE)
}

/// Fighting strength of a unit at its health: the larger of melee and ranged strength.
fn power(u: &UnitView) -> i64 {
    i64::from(u.strength.max(u.ranged)) * i64::from(u.hp.max(0)) / 100
}

struct CityFacts<'a> {
    city: &'a CityView,
    garrison: i64,
    hostile_near: i64,
    foreign_near: i64,
    /// Threat minus own nearby strength, in -1024..1024.
    balance: i64,
    threat: i64,
}

struct Facts<'a> {
    any_war: bool,
    own_military: i64,
    foreign_military: i64,
    gold: i64,
    cities: Vec<CityFacts<'a>>,
}

fn facts(view: &PlayerView) -> Facts<'_> {
    let me = view.me;
    let foreign =
        |owner: PlayerId| owner != me && (owner.is_barbarian() || !view.same_team(me, owner));
    let hostile =
        |owner: PlayerId| owner.is_barbarian() || (foreign(owner) && view.at_war(me, owner));
    let military = |u: &&UnitView| u.military && unit_class(u.kind) != Some(UnitClass::Air);
    let mine: Vec<&UnitView> = view
        .units
        .iter()
        .filter(|u| u.owner == me)
        .filter(military)
        .collect();
    let others: Vec<&UnitView> = view
        .units
        .iter()
        .filter(|u| foreign(u.owner))
        .filter(military)
        .collect();
    let any_war = view
        .players
        .iter()
        .any(|p| p.alive && p.id != me && !view.same_team(me, p.id) && view.at_war(me, p.id));
    let cities = view
        .cities
        .iter()
        .filter(|c| c.owner == me)
        .map(|city| {
            let near = |u: &&&UnitView, d: i32| u.pos.distance(city.pos) <= d;
            let garrison = mine.iter().filter(|u| near(u, 1)).count() as i64;
            let own: i64 = mine.iter().filter(|u| near(u, 2)).map(|u| power(u)).sum();
            let hostile_units: Vec<_> = others
                .iter()
                .filter(|u| near(u, 4) && hostile(u.owner))
                .collect();
            let foreign_units: Vec<_> = others.iter().filter(|u| near(u, 4)).collect();
            let threat: i64 = hostile_units.iter().map(|u| power(u)).sum::<i64>()
                + foreign_units
                    .iter()
                    .filter(|u| !hostile(u.owner))
                    .map(|u| power(u) / 2)
                    .sum::<i64>();
            let balance = cap((threat - own) * ONE / (threat + own + 1));
            CityFacts {
                city,
                garrison,
                hostile_near: hostile_units.len() as i64,
                foreign_near: foreign_units.len() as i64,
                balance,
                threat: threat - own,
            }
        })
        .collect();
    Facts {
        any_war,
        own_military: mine.len() as i64,
        foreign_military: others.len() as i64,
        gold: i64::from(view.economy.gold),
        cities,
    }
}

fn nearest<'a>(f: &'a Facts, at: Hex) -> Option<&'a CityFacts<'a>> {
    f.cities
        .iter()
        .min_by_key(|c| (c.city.pos.distance(at), c.city.id))
}

fn turn_feature(view: &PlayerView) -> i64 {
    i64::from(view.turn.min(300)) * ONE / 300
}

fn flag(b: bool) -> i64 {
    if b { ONE } else { 0 }
}

fn hp_missing(c: &CityView) -> i64 {
    if c.max_hp > 0 {
        i64::from(c.max_hp - c.hp).max(0) * ONE / i64::from(c.max_hp)
    } else {
        0
    }
}

fn unit_features(view: &PlayerView, f: &Facts, u: &UnitView) -> [i64; UNIT_FEATURES] {
    let me = view.me;
    let near_units = |hostile_only: bool| {
        view.units
            .iter()
            .filter(|o| o.owner != me && o.military && o.pos.distance(u.pos) <= 3)
            .filter(|o| {
                let foreign = o.owner.is_barbarian() || !view.same_team(me, o.owner);
                foreign && (!hostile_only || o.owner.is_barbarian() || view.at_war(me, o.owner))
            })
            .count() as i64
    };
    let home = nearest(f, u.pos);
    [
        ONE,
        turn_feature(view),
        flag(f.any_war),
        (near_units(true) * 256).min(ONE),
        (near_units(false) * 256).min(ONE),
        home.map_or(ONE, |c| i64::from(c.city.pos.distance(u.pos).min(8)) * 128),
        i64::from(u.hp.clamp(0, 100)) * ONE / 100,
        flag(u.ranged > 0),
        flag(home.is_some_and(|c| c.city.pos == u.pos)),
        home.map_or(0, |c| (c.garrison * 256).min(ONE)),
        home.map_or(0, |c| c.balance),
        home.map_or(0, |c| flag(c.city.walls)),
        home.map_or(0, |c| flag(c.city.is_capital)),
        home.map_or(0, |c| hp_missing(c.city)),
        (f.own_military * 64).min(ONE),
        (f.foreign_military * 64).min(ONE),
    ]
}

fn hard_choice(orders: &[Order], c: &CityView) -> Option<ProductionItem> {
    orders
        .iter()
        .rev()
        .find_map(|o| match o {
            Order::SetProduction { city, item } if *city == c.id => Some(*item),
            Order::SetProductionQueue { city, queue } if *city == c.id => queue.first().cloned(),
            _ => None,
        })
        .or_else(|| c.detail.as_deref().and_then(|d| d.producing))
}

fn city_features(
    view: &PlayerView,
    f: &Facts,
    c: &CityFacts,
    choice: Option<&ProductionItem>,
) -> [i64; CITY_FEATURES] {
    let unit_choice = |pred: &dyn Fn(legatum_core::UnitKind) -> bool| matches!(choice, Some(ProductionItem::Unit { unit }) if pred(*unit));
    [
        ONE,
        turn_feature(view),
        flag(f.any_war),
        (c.hostile_near * 256).min(ONE),
        (c.foreign_near * 256).min(ONE),
        c.balance,
        (c.garrison * 256).min(ONE),
        flag(c.city.walls),
        flag(c.city.is_capital),
        (i64::from(c.city.population) * 64).min(ONE),
        hp_missing(c.city),
        f.gold.clamp(0, 1000) * ONE / 1000,
        (f.own_military * 64).min(ONE),
        flag(unit_choice(&|k| unit_stats(k).military)),
        flag(unit_choice(&|k| k == legatum_core::UnitKind::Settler)),
    ]
}

/// The strongest unit option of a class, by strength (ranged strength for ranged units).
fn best_unit(
    view: &PlayerView,
    c: &CityView,
    class: UnitClass,
) -> Option<(ProductionItem, Option<i32>)> {
    let detail = c.detail.as_deref()?;
    let _ = view;
    detail
        .options
        .iter()
        .filter_map(|o| match &o.item {
            ProductionItem::Unit { unit } if unit_class(*unit) == Some(class) => {
                let s = unit_stats(*unit);
                let bought = o.buy_cost.filter(|_| o.buy_blocker.is_none());
                Some((s.strength.max(s.ranged), o.item, bought))
            }
            _ => None,
        })
        .max_by_key(|(strength, item, _)| (*strength, format!("{item:?}")))
        .map(|(_, item, bought)| (item, bought))
}

fn walls_option(c: &CityView) -> Option<ProductionItem> {
    c.detail
        .as_deref()?
        .options
        .iter()
        .find_map(|o| match &o.item {
            ProductionItem::Building {
                building: BuildingKind::Walls | BuildingKind::UpgradeWalls,
            } => Some(o.item),
            _ => None,
        })
}

fn order_city(o: &Order) -> Option<CityId> {
    match o {
        Order::SetProduction { city, .. }
        | Order::SetProductionQueue { city, .. }
        | Order::SetCityAutomation { city, .. }
        | Order::BuyItem { city, .. }
        | Order::BuyTile { city, .. } => Some(*city),
        _ => None,
    }
}

fn set_unit_order(orders: &mut Vec<Order>, unit: UnitId, order: Order) {
    orders.retain(|o| legatum_core::rules::units::order_unit(o) != Some(unit));
    orders.push(order);
}

/// Apply both heads to Hard's orders for this turn.
pub fn apply(
    view: &PlayerView,
    weights: &HeadWeights,
    stats: Option<&HeadStats>,
    orders: &mut Vec<Order>,
) {
    let f = facts(view);
    let me = view.me;
    // Units.
    let units: Vec<UnitView> = view
        .units
        .iter()
        .filter(|u| u.owner == me && u.military && unit_class(u.kind) != Some(UnitClass::Air))
        .cloned()
        .collect();
    let threatened = f
        .cities
        .iter()
        .filter(|c| c.threat > 0)
        .max_by_key(|c| (c.threat, std::cmp::Reverse(c.city.id)))
        .map(|c| c.city.pos);
    for u in &units {
        let x = unit_features(view, &f, u);
        let home = nearest(&f, u.pos).map(|c| c.city.pos);
        let available = [
            true,
            true,
            home.is_some_and(|h| h != u.pos),
            threatened.is_some_and(|h| h != u.pos),
        ];
        let a = choose(&weights.unit, &x, &available);
        if let Some(s) = stats {
            s.unit[a].fetch_add(1, Ordering::Relaxed);
        }
        match a {
            1 => set_unit_order(orders, u.id, Order::SkipUnit { unit: u.id }),
            2 => set_unit_order(
                orders,
                u.id,
                Order::MoveUnit {
                    unit: u.id,
                    to: home.expect("home"),
                },
            ),
            3 => set_unit_order(
                orders,
                u.id,
                Order::MoveUnit {
                    unit: u.id,
                    to: threatened.expect("threatened city"),
                },
            ),
            _ => {}
        }
    }
    // Cities.
    let mut committed: i64 = orders
        .iter()
        .filter_map(|o| match o {
            Order::BuyItem { city, item } => view
                .cities
                .iter()
                .find(|c| c.id == *city)
                .and_then(|c| c.detail.as_deref())
                .and_then(|d| d.options.iter().find(|op| op.item == *item))
                .and_then(|op| op.buy_cost)
                .map(i64::from),
            _ => None,
        })
        .sum();
    for c in &f.cities {
        if c.city.occupation_lock.is_some() || c.city.detail.is_none() {
            continue;
        }
        let choice = hard_choice(orders, c.city);
        let x = city_features(view, &f, c, choice.as_ref());
        let melee = best_unit(view, c.city, UnitClass::Melee);
        let ranged = best_unit(view, c.city, UnitClass::Ranged);
        let walls = walls_option(c.city);
        let defender = [&melee, &ranged]
            .into_iter()
            .flatten()
            .filter_map(|(item, cost)| cost.map(|cost| (*item, i64::from(cost))))
            .filter(|(_, cost)| f.gold - committed >= *cost)
            .min_by_key(|(item, cost)| {
                (
                    std::cmp::Reverse(match item {
                        ProductionItem::Unit { unit } => {
                            let s = unit_stats(*unit);
                            s.strength.max(s.ranged)
                        }
                        _ => 0,
                    }),
                    *cost,
                )
            });
        let available = [
            true,
            melee.is_some(),
            ranged.is_some(),
            walls.is_some(),
            defender.is_some(),
        ];
        let a = choose(&weights.city, &x, &available);
        if let Some(s) = stats {
            s.city[a].fetch_add(1, Ordering::Relaxed);
        }
        let build = match a {
            1 => melee.map(|(item, _)| item),
            2 => ranged.map(|(item, _)| item),
            3 => walls,
            _ => None,
        };
        if let Some(item) = build {
            orders.retain(|o| {
                order_city(o) != Some(c.city.id)
                    || matches!(o, Order::BuyItem { .. } | Order::BuyTile { .. })
            });
            orders.push(Order::SetProduction {
                city: c.city.id,
                item,
            });
        }
        if a == 4
            && let Some((item, cost)) = defender
        {
            orders.retain(|o| {
                !(order_city(o) == Some(c.city.id)
                    && matches!(o, Order::BuyItem { .. } | Order::BuyTile { .. }))
            });
            orders.push(Order::BuyItem {
                city: c.city.id,
                item,
            });
            committed += cost;
        }
    }
}

impl Brain for HeadsBrain {
    fn opponent_memory(&self) -> Option<crate::OpponentMemory> {
        self.inner.opponent_memory()
    }
    fn restore_opponent_memory(&mut self, memory: crate::OpponentMemory) {
        self.inner.restore_opponent_memory(memory);
    }
    fn strategy_switches(&self) -> &[crate::opponents::StrategySwitch] {
        self.inner.strategy_switches()
    }
    fn threat_log(&self) -> &[crate::threat::ThreatEvent] {
        self.inner.threat_log()
    }
    fn campaign_events(&self) -> &[crate::campaign::CampaignEvent] {
        self.inner.campaign_events()
    }
    fn plan_events(&self) -> &[crate::plan::PlanEvent] {
        self.inner.plan_events()
    }
    fn blocked_expenses(&self) -> u32 {
        self.inner.blocked_expenses()
    }
    fn plan(&mut self, view: &PlayerView) -> Vec<Order> {
        self.inner.plan(view)
    }
    fn orders(&mut self, view: &PlayerView) -> Vec<Order> {
        let mut orders = self.inner.orders(view);
        if self.passthrough {
            return orders;
        }
        let view = crate::supply::affordable(view);
        apply(&view, &self.weights, self.stats.as_deref(), &mut orders);
        let mut orders = crate::supply::within_budget(&view, orders);
        crate::drop_stays_in_allied_cities(&view, &mut orders);
        crate::drop_leaving_orders_of_locked_units(&view, &mut orders);
        crate::drop_purchases_in_frozen_cities(&view, &mut orders);
        orders
    }
}
