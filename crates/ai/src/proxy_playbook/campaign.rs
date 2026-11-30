//! Campaign and border movement decisions use the same fogged snapshot as combat.
use super::*;
use legatum_core::diplomacy::TreatyKind;

/// Spearmen that take a lightly held city, and the Archers a walled one needs outside it.
pub(super) const ASSAULT_SPEARMEN: usize = 3;
pub(super) const WALL_SIEGE_ARCHERS: usize = 2;
/// The most Spearmen an assault waits for.
pub(super) const ASSAULT_CAP: usize = 6;

impl Plan<'_> {
    // Staging at radius three cannot see the center with ordinary two-tile sight.
    // A known weak city may justify a probe; its remembered defenses are not a
    // promise that hidden reinforcements are absent. Reassess after moving in.
    fn lightly_defended(&self, city: &CityView) -> bool {
        !city.walls
            && city.strength <= 26
            && !self.ctx.view.units.iter().any(|u| {
                u.military
                    && self.ctx.view.same_team(u.owner, city.owner)
                    && u.pos.distance(city.pos) <= 4
            })
    }

    fn infantry_assault(&self, city: &CityView) -> bool {
        let infantry: Vec<_> = self
            .ctx
            .own_units
            .iter()
            .filter(|u| {
                u.military
                    && u.ranged == 0
                    && u.kind != UnitKind::Scout
                    && u.hp >= 80
                    && u.pos.distance(city.pos) <= 4
            })
            .collect();
        self.lightly_defended(city)
            && infantry.len() >= 2
            && infantry
                .iter()
                .map(|u| u.strength * u.hp / 100)
                .sum::<i32>()
                >= city.strength * 2 + 20
    }

    /// Healthy Spearmen within a march of the city: the ones that take it.
    pub(super) fn assault_force(&self, at: Hex) -> usize {
        self.ctx
            .own_units
            .iter()
            .filter(|u| {
                u.military
                    && u.ranged == 0
                    && u.kind != UnitKind::Scout
                    && u.hp >= self.assault_hp()
                    && u.pos.distance(at) <= 4
            })
            .count()
    }

    fn assault_hp(&self) -> i32 {
        if self.fights_wounded() { 40 } else { 60 }
    }

    /// An early Wall ends a thin raid. A later veteran army may assemble for
    /// a siege before the local assault forecast is favorable.
    pub(super) fn siege_feasible(&self, city: &CityView) -> bool {
        city.walls
            && self.ctx.view.turn >= 50
            && self
                .ctx
                .own_units
                .iter()
                .filter(|u| u.military && u.ranged == 0 && u.kind != UnitKind::Scout && u.hp >= 60)
                .count()
                >= 6
            && self
                .ctx
                .own_units
                .iter()
                .filter(|u| u.ranged == 0 && u.level >= 3 && u.hp >= 40)
                .count()
                >= 1
    }

    /// Three or more Spearmen beat a defended city: the human took cities against two or three
    /// defenders with no ranged support. Defenders count by their melee strength, the city by
    /// double its own, and our wounded count for less.
    pub(super) fn assault_ready(&self, city: &CityView) -> bool {
        let defenders: Vec<_> = self
            .ctx
            .view
            .units
            .iter()
            .filter(|u| {
                u.military
                    && self.ctx.view.same_team(u.owner, city.owner)
                    && u.pos.distance(city.pos) <= 3
            })
            .collect();
        // Every defender in reach is another Spearman needed: a garrison behind a broken wall
        // still has to be killed.
        let need = (self.tune.assault_spearmen + defenders.len().saturating_sub(1))
            .min(self.tune.assault_cap);
        if self.assault_force(city.pos) < need {
            return false;
        }
        // A walled city shoots back at everything near it, so it is shot from outside first.
        // Sparta's five-Spearman stack can take late Walls at a cost without Archers.
        let wall_archers_needed = city.walls
            && (self.profile != ProxyProfile::V8Sparta || self.assault_force(city.pos) < 5);
        if wall_archers_needed
            && self
                .ctx
                .own_units
                .iter()
                .filter(|u| u.ranged > 0 && u.hp >= 60 && u.pos.distance(city.pos) <= 4)
                .count()
                < self.tune.wall_siege_archers
        {
            return false;
        }
        let power: i32 = self
            .ctx
            .own_units
            .iter()
            .filter(|u| u.military && u.kind != UnitKind::Scout && u.pos.distance(city.pos) <= 4)
            .map(|u| u.strength.max(u.ranged / 2) * u.hp / 100)
            .sum();
        let defense: i32 = city.strength * 2
            + defenders
                .iter()
                .map(|u| u.strength.max(u.ranged / 2) * u.hp / 100)
                .sum::<i32>();
        power * 10 >= defense * 8
    }

    pub(super) fn legal(&self, order: &Order) -> bool {
        self.ctx
            .view
            .diplomacy
            .actions
            .iter()
            .any(|a| a.order == *order && a.blocked_reason.is_none())
    }

    pub(super) fn select_campaign(&mut self) {
        if self.profile == ProxyProfile::V8Mongols && self.phase == Phase::Settle {
            self.target = None;
            return;
        }
        let v = self.ctx.view;
        if self.profile.is_v6() && matches!(self.phase, Phase::Expand | Phase::Consolidate) {
            self.target = None;
            return;
        }
        let is_sparta = self.profile == ProxyProfile::V8Sparta;
        if self.target.is_some_and(|id| {
            v.cities.iter().any(|c| {
                c.id == id
                    && c.owner != v.me
                    && !v.same_team(v.me, c.owner)
                    && (self.profile.is_v6() || !self.stalled.contains(&v.team_of(c.owner)))
                    && (!is_sparta
                        || (v.at_war(v.me, c.owner)
                            && (!c.walls || self.assault_ready(c) || self.siege_feasible(c))))
                    && (!v.turn.is_multiple_of(12) || c.visible && c.hp < c.max_hp)
            })
        }) {
            return;
        }
        let candidates = |skip_stalled: bool| {
            v.cities
                .iter()
                .filter(|c| !v.same_team(v.me, c.owner))
                .filter(|c| {
                    self.profile.is_v6()
                        || !skip_stalled
                        || !self.stalled.contains(&v.team_of(c.owner))
                })
                .filter(|c| v.players.iter().any(|p| p.id == c.owner && p.alive))
                // Sparta aborts a weak early attack on completed Walls. A seasoned army
                // may select a later walled target, gather, then use the local assault forecast.
                .filter(|c| {
                    !is_sparta || !c.walls || self.assault_ready(c) || self.siege_feasible(c)
                })
                .filter(|c| {
                    self.ctx.own_cities.iter().any(|home| {
                        let within_reach = if self.profile.is_v6() {
                            self.duel || home.pos.distance(c.pos) <= 14
                        } else {
                            home.pos.distance(c.pos) <= 24
                        };
                        within_reach
                            && find_path(&self.map, home.pos, c.pos, |h| {
                                let tile = v.tile(h)?;
                                (tile.explored
                                    && (v.passage_allowed(
                                        v.me,
                                        legatum_core::UnitKind::Spearman,
                                        tile.owner,
                                    ) || tile
                                        .owner
                                        .is_some_and(|owner| v.same_team(owner, c.owner))))
                                .then(|| tile.terrain?.move_cost())
                                .flatten()
                            })
                            .is_some()
                    })
                })
                .filter(|c| {
                    v.at_war(v.me, c.owner)
                        || self.legal(&Order::DeclareWar {
                            against: v.team_of(c.owner),
                            breach: false,
                        })
                })
                .min_by_key(|c| {
                    let home_distance = self
                        .ctx
                        .own_cities
                        .iter()
                        .map(|h| h.pos.distance(c.pos))
                        .min()
                        .unwrap_or(100);
                    let army_hp = if self.profile.is_v6() { 60 } else { 40 };
                    let army_distance = self
                        .ctx
                        .own_units
                        .iter()
                        .filter(|u| u.military && u.kind != UnitKind::Scout && u.hp >= army_hp)
                        .map(|u| u.pos.distance(c.pos))
                        .min()
                        .unwrap_or(home_distance);
                    let defenders: i32 = v
                        .units
                        .iter()
                        .filter(|u| {
                            u.military
                                && v.same_team(u.owner, c.owner)
                                && u.pos.distance(c.pos) <= 4
                        })
                        .map(|u| u.strength.max(u.ranged) * u.hp / 100)
                        .sum();
                    let (home_weight, army_weight, wall_weight) = match self.profile {
                        ProxyProfile::V6 => (6, 10, 0),
                        ProxyProfile::V7 | ProxyProfile::V8Mongols => (4, 10, 100),
                        ProxyProfile::V8Sparta => (
                            if v.turn < 35 { 30 } else { 4 },
                            if v.turn < 35 { 4 } else { 10 },
                            if self.assault_ready(c) { 60 } else { 250 },
                        ),
                    };
                    (
                        home_distance * home_weight
                            + army_distance * army_weight
                            + c.strength * 2
                            + c.hp / 5
                            + defenders * 2
                            + i32::from(c.walls) * wall_weight
                            - i32::from(c.visible && defenders == 0) * 80
                            - i32::from(v.at_war(v.me, c.owner)) * 100,
                        c.id,
                    )
                })
                .map(|c| c.id)
        };
        if self.profile.is_v6() {
            self.target = candidates(false);
        } else {
            // A war that stalled moves the army to another front; with no other front it stays.
            self.target = candidates(true).or_else(|| candidates(false));
        }
    }

    pub(super) fn diplomacy(&mut self) {
        let v = self.ctx.view;
        for p in &v.diplomacy.proposals {
            if p.to != v.team {
                continue;
            }
            let accept = match self.profile {
                ProxyProfile::V6 => {
                    p.kind == TreatyKind::Peace
                        && self.phase == Phase::Consolidate
                        && !self.goal_pending(Faction::Sparta)
                }
                ProxyProfile::V7 | ProxyProfile::V8Sparta => {
                    p.kind == TreatyKind::Peace && self.stalled.contains(&p.from)
                }
                ProxyProfile::V8Mongols => {
                    p.kind == TreatyKind::Peace
                        && (self.phase == Phase::Settle || self.stalled.contains(&p.from))
                }
            };
            let order = Order::RespondToProposal {
                proposal: p.id,
                accept,
                explanation: None,
            };
            if self.legal(&order) {
                self.orders.push(order);
            }
        }
        if self.profile.is_v6() {
            if self.phase == Phase::Consolidate {
                if self.goal_pending(Faction::Sparta) {
                    return;
                }
                for p in &v.players {
                    let order = Order::ProposeTreaty {
                        to: p.team,
                        kind: TreatyKind::Peace,
                        gold: 0,
                    };
                    if p.alive && p.team != v.team && v.at_war(v.me, p.id) && self.legal(&order) {
                        self.orders.push(order);
                    }
                }
                return;
            }
        } else {
            for p in &v.players {
                let order = Order::ProposeTreaty {
                    to: p.team,
                    kind: TreatyKind::Peace,
                    gold: 0,
                };
                if p.alive
                    && p.team != v.team
                    && self.stalled.contains(&p.team)
                    && v.at_war(v.me, p.id)
                    && self.legal(&order)
                {
                    self.orders.push(order);
                    self.peace_offers.push(p.team);
                }
            }
        }
        let settler_snipe_ok = match self.profile {
            ProxyProfile::V6 => {
                self.ctx.own_cities.len() >= 2
                    && !v.players.iter().any(|p| p.alive && v.at_war(v.me, p.id))
            }
            ProxyProfile::V7 => !self.ctx.own_cities.is_empty(),
            ProxyProfile::V8Mongols => v.turn <= 35 && !self.ctx.own_cities.is_empty(),
            ProxyProfile::V8Sparta => v.turn >= 24 && !self.ctx.own_cities.is_empty(),
        };
        if settler_snipe_ok
            && let Some(settler) =
                v.units
                    .iter()
                    .filter(|e| {
                        e.kind == UnitKind::Settler
                            && !v.same_team(v.me, e.owner)
                            && (self.profile.is_v6() || !v.at_war(v.me, e.owner))
                            && !v.units.iter().any(|guard| {
                                guard.military
                                    && v.same_team(guard.owner, e.owner)
                                    && guard.pos.distance(e.pos) <= 2
                            })
                            && !v.cities.iter().any(|c| {
                                v.same_team(c.owner, e.owner) && c.pos.distance(e.pos) <= 2
                            })
                            && v.tile(e.pos).is_some_and(|t| {
                                t.owner.is_none_or(|owner| {
                                    v.same_team(owner, e.owner)
                                        || v.passage_allowed(
                                            v.me,
                                            legatum_core::UnitKind::Spearman,
                                            Some(owner),
                                        )
                                })
                            })
                            && self.ctx.own_units.iter().any(|u| match self.profile {
                                ProxyProfile::V6 => {
                                    u.military && u.hp >= 75 && u.pos.distance(e.pos) == 1
                                }
                                ProxyProfile::V8Mongols => {
                                    u.military
                                        && u.hp >= 60
                                        && u.pos.distance(e.pos) <= u.max_moves
                                        && self.one_turn_path(u, e.pos, true)
                                }
                                ProxyProfile::V7 | ProxyProfile::V8Sparta => {
                                    u.military && u.hp >= 60 && u.pos.distance(e.pos) == 1
                                }
                            })
                            && self.legal(&Order::DeclareWar {
                                against: v.team_of(e.owner),
                                breach: false,
                            })
                    })
                    .min_by_key(|e| e.id)
        {
            self.orders.push(Order::DeclareWar {
                against: v.team_of(settler.owner),
                breach: false,
            });
            if self.profile.is_v6() {
                self.stage_raider(settler.pos);
            }
            return;
        }
        let Some(city) = self
            .target
            .and_then(|id| v.cities.iter().find(|c| c.id == id))
        else {
            return;
        };
        if v.at_war(v.me, city.owner) {
            return;
        }
        let order = Order::DeclareWar {
            against: v.team_of(city.owner),
            breach: false,
        };
        if self.profile.is_v6() {
            let ready = (self.phase == Phase::Conquer || self.lightly_defended(city))
                && self
                    .ctx
                    .own_units
                    .iter()
                    .filter(|u| u.ranged > 0 && u.hp >= 60 && u.pos.distance(city.pos) <= 4)
                    .count()
                    >= if self.lightly_defended(city) { 2 } else { 3 }
                && self
                    .ctx
                    .own_units
                    .iter()
                    .filter(|u| {
                        u.military
                            && u.ranged == 0
                            && u.kind != UnitKind::Scout
                            && u.hp >= 60
                            && u.pos.distance(city.pos) <= 4
                    })
                    .count()
                    >= 2;
            // The Sparta objective needs two home guards plus a healthy veteran
            // abroad. Do not wait for those home guards to join the expedition.
            let expedition = self.goal_pending(Faction::Sparta)
                && self.ctx.own_cities.iter().filter(|c| c.walls).count() >= 2
                && self.ctx.own_units.iter().any(|u| {
                    legatum_core::data::is_veteran_infantry(u.kind)
                        && u.hp >= 80
                        && u.pos.distance(city.pos) <= 5
                });
            // A visible unguarded settler can be stolen on the next turn. Never assume its
            // future position, and never open a second front for this opportunity.
            let settler = self.phase != Phase::Expand
                && v.units.iter().any(|e| {
                    e.owner == city.owner
                        && e.kind == UnitKind::Settler
                        && !v.units.iter().any(|guard| {
                            guard.military
                                && v.same_team(guard.owner, e.owner)
                                && guard.pos.distance(e.pos) <= 1
                        })
                        && self
                            .ctx
                            .own_units
                            .iter()
                            .any(|u| u.military && u.hp >= 75 && u.pos.distance(e.pos) <= 1)
                });
            if (ready || settler || expedition || self.infantry_assault(city)) && self.legal(&order)
            {
                self.orders.push(order);
                if settler
                    && let Some(pos) = v
                        .units
                        .iter()
                        .filter(|e| e.owner == city.owner && e.kind == UnitKind::Settler)
                        .map(|e| e.pos)
                        .find(|pos| {
                            self.ctx
                                .own_units
                                .iter()
                                .any(|u| u.military && u.hp >= 75 && u.pos.distance(*pos) == 1)
                        })
                {
                    self.stage_raider(pos);
                }
            }
        } else if self.profile == ProxyProfile::V8Sparta {
            let early_stack = v.turn >= 20
                && v.turn <= 60
                && !city.walls
                && self
                    .ctx
                    .own_units
                    .iter()
                    .filter(|u| u.military && u.ranged == 0 && u.kind != UnitKind::Scout)
                    .count()
                    >= 4
                && self.assault_force(city.pos) >= 3
                && self
                    .ctx
                    .own_cities
                    .iter()
                    .any(|home| home.pos.distance(city.pos) <= 10);
            if v.turn >= 20
                && self.phase == Phase::Conquer
                && (self.assault_ready(city) || early_stack)
                && self.legal(&order)
            {
                self.orders.push(order);
            }
        } else if self.phase == Phase::Conquer && self.assault_ready(city) && self.legal(&order) {
            self.orders.push(order);
        }
    }

    fn stage_raider(&mut self, settler: Hex) {
        if let Some(u) = self
            .ctx
            .own_units
            .iter()
            .filter(|u| u.military && u.hp >= 75 && u.pos.distance(settler) == 1)
            .max_by_key(|u| (u.max_moves, Reverse(u.id)))
        {
            self.orders.push(Order::SkipUnit { unit: u.id });
            self.reserved.insert((true, u.pos));
            self.committed.insert(u.id);
        }
    }

    pub(super) fn city_incoming(&self, u: &UnitView, pos: Hex) -> i32 {
        self.ctx
            .enemy_cities
            .iter()
            .filter(|c| {
                if pos == u.pos {
                    return legatum_core::city_strike_target(self.ctx.view, c) == Some(u.id);
                }
                // Only one city shot. Include the already assigned infantry screen
                // in the next-turn forecast, without relying on unseen enemy orders.
                !self.ctx.view.units.iter().any(|v| {
                    if v.id == u.id
                        || !v.military
                        || !self.ctx.view.at_war(c.owner, v.owner)
                        || (v.hp, v.id) >= (u.hp, u.id)
                    {
                        return false;
                    }
                    let end = self
                        .orders
                        .iter()
                        .find_map(|o| match o {
                            Order::MoveUnitPath { unit, to, .. } if *unit == v.id => Some(*to),
                            _ => None,
                        })
                        .unwrap_or(v.pos);
                    (1..=2).contains(&c.pos.distance(end)) && self.ranged_incoming(v) < v.hp
                })
            })
            .filter_map(|c| legatum_core::forecast_city_strike(self.ctx.view, c, u, pos))
            .map(|s| s.damage_at_roll(legatum_core::combat::ROLL_MAX))
            .sum()
    }

    /// City fire precedes movement. Leave while the current shot is survivable,
    /// instead of discovering next turn that retreat can no longer save the unit.
    /// A guaranteed volley that disables the city keeps its finishing shot.
    pub(super) fn needs_rotation(&self, u: &UnitView) -> bool {
        let today = self.city_incoming(u, u.pos);
        if today == 0 || today >= u.hp {
            return false;
        }
        let mut wounded = u.clone();
        wounded.hp -= today;
        let tomorrow: i32 = self
            .ctx
            .enemy_cities
            .iter()
            .filter_map(|city| {
                // The volley hits the city even when it is garrisoned (core
                // `combat::city_tile_defender`), and a city at 0 HP stops firing.
                let damage = self.damage.get(&city.pos).copied().unwrap_or(0);
                let occupier = self.ctx.own_units.iter().any(|melee| {
                    melee.ranged == 0
                        && melee.military
                        && melee.kind != UnitKind::Scout
                        && melee.hp >= 60
                        && melee.pos.distance(city.pos) == 1
                });
                if damage >= city.hp && occupier {
                    return None;
                }
                let mut projected = (*city).clone();
                projected.hp = (city.hp - damage).max(0);
                if !self.profile.is_v6() || damage == 0 {
                    projected.hp = projected
                        .hp
                        .saturating_add(legatum_core::data::CITY_HEAL)
                        .min(city.max_hp);
                }
                legatum_core::forecast_city_strike(self.ctx.view, &projected, &wounded, u.pos)
            })
            .map(|shot| shot.damage_at_roll(legatum_core::combat::ROLL_MAX))
            .sum();
        tomorrow > 0 && tomorrow >= wounded.hp - 10
    }

    pub(super) fn march(&mut self, u: &UnitView) -> bool {
        let target = self
            .target
            .and_then(|id| self.ctx.view.cities.iter().find(|c| c.id == id));
        let active_target = target.filter(|_| {
            if self.profile.is_v6() {
                self.phase != Phase::Expand
            } else {
                self.phase == Phase::Conquer
            }
        });
        let (center, radius) = if let Some(c) = active_target {
            let at_war = self.ctx.view.at_war(u.owner, c.owner);
            let exposed = c.visible
                && c.hp <= 60
                && !self
                    .ctx
                    .enemy_units
                    .iter()
                    .any(|e| e.military && e.pos.distance(c.pos) <= 2);
            let engaged = self
                .ctx
                .own_units
                .iter()
                .any(|v| v.military && v.kind != UnitKind::Scout && v.pos.distance(c.pos) <= 2);
            let radius = if self.profile.is_v6() {
                let shooters = self
                    .ctx
                    .own_units
                    .iter()
                    .filter(|v| v.ranged > 0 && v.hp >= 65 && v.pos.distance(c.pos) <= 4)
                    .count();
                let infantry = self
                    .ctx
                    .own_units
                    .iter()
                    .filter(|v| {
                        v.ranged == 0
                            && v.military
                            && v.kind != UnitKind::Scout
                            && v.hp >= 65
                            && v.pos.distance(c.pos) <= 4
                    })
                    .count();
                let massed = (shooters >= if self.lightly_defended(c) { 2 } else { 3 }
                    && infantry >= 2)
                    || self.infantry_assault(c);
                if !at_war || !(massed || exposed || engaged && shooters >= 2 && infantry >= 1) {
                    3
                } else if u.ranged > 0 {
                    u.range
                } else {
                    1
                }
            } else if self.profile == ProxyProfile::V8Sparta && c.walls && !self.assault_ready(c) {
                4
            } else if at_war && (self.assault_ready(c) || exposed || engaged) {
                if u.ranged > 0 { u.range } else { 1 }
            } else {
                2
            };
            (c.pos, radius)
        } else if let Some(c) = self.ctx.nearest_own_city(u.pos) {
            // Leave the city tile clear for purchases and new production.
            (c.pos, 1)
        } else {
            return false;
        };
        let field = self.ctx.distance_field(u.pos, false);
        let rings = if self.profile.is_v6() {
            if self.duel && radius == 3 { 2 } else { 1 }
        } else if radius == 2 {
            5
        } else {
            1
        };
        let mut spots: Vec<_> =
            (0..rings)
                .flat_map(|extra| {
                    center
                        .ring(radius + extra)
                        .into_iter()
                        .map(move |h| (extra, h))
                })
                .filter(|(_, h)| {
                    self.free(u, *h)
                        && self.ctx.view.tile(*h).is_some_and(|t| {
                            self.ctx.view.passage_allowed(u.owner, u.kind, t.owner)
                        })
                })
                .filter_map(|(extra, h)| {
                    let distance = field[self.ctx.view.index(h)?];
                    (distance != UNREACHABLE)
                        .then(|| (self.incoming(u, h) * 3 + distance * 8 + extra * 40, h))
                })
                .collect();
        spots.sort();
        for (_, h) in spots {
            if h == u.pos {
                self.hold(u);
                return true;
            }
            if self.go(u, h, false) {
                return true;
            }
        }
        // The explored map does not reach the target yet: open the road to it.
        if !self.profile.is_v6() && target.is_some() && self.phase == Phase::Conquer {
            let mut frontier: Vec<_> = self
                .ctx
                .frontier
                .iter()
                .copied()
                .filter(|h| *h != u.pos)
                .filter_map(|h| {
                    let d = field[self.ctx.view.index(h)?];
                    (d != UNREACHABLE && self.exposure(h) == 0)
                        .then(|| (h.distance(center) * 10 + d * 3, h))
                })
                .collect();
            frontier.sort();
            for (_, h) in frontier.into_iter().take(6) {
                if self.go(u, h, false) {
                    return true;
                }
            }
        }
        false
    }
}
