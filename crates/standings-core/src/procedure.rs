use crate::season::{SeasonIndex, SeasonState};
use crate::steps::{StepId, StepNeeds};
use crate::types::{ClubSet, MAX_TEAMS, TieKind, TieReason, TraceEntry};

#[derive(Debug, Clone)]
pub struct Procedure {
    pub name: &'static str,
    pub prune_to_division_leaders: bool,
    pub two_club: &'static [StepId],
    pub multi_club: &'static [StepId],
}

#[derive(Debug, Clone)]
pub struct RulesModule {
    pub id: &'static str,
    pub league: &'static str,
    pub conferences: &'static [&'static str],
    pub wild_cards: usize,
    pub byes: usize,
    pub division: Procedure,
    pub wild_card: Procedure,
}

const NFL_DIVISION_STEPS: &[StepId] = &[
    StepId::HeadToHead,
    StepId::DivisionRecord,
    StepId::CommonGames { minimum: 0 },
    StepId::ConferenceRecord,
    StepId::StrengthOfVictory,
    StepId::StrengthOfSchedule,
    StepId::CombinedRankingConference,
    StepId::CombinedRankingAll,
    StepId::NetPointsCommon,
    StepId::NetPointsAll,
    StepId::NetTouchdowns,
    StepId::CoinToss,
];

const NFL_WILDCARD_TWO: &[StepId] = &[
    StepId::HeadToHead,
    StepId::ConferenceRecord,
    StepId::CommonGames { minimum: 4 },
    StepId::StrengthOfVictory,
    StepId::StrengthOfSchedule,
    StepId::CombinedRankingConference,
    StepId::CombinedRankingAll,
    StepId::NetPointsConference,
    StepId::NetPointsAll,
    StepId::NetTouchdowns,
    StepId::CoinToss,
];

const NFL_WILDCARD_MULTI: &[StepId] = &[
    StepId::HeadToHeadSweep,
    StepId::ConferenceRecord,
    StepId::CommonGames { minimum: 4 },
    StepId::StrengthOfVictory,
    StepId::StrengthOfSchedule,
    StepId::CombinedRankingConference,
    StepId::CombinedRankingAll,
    StepId::NetPointsConference,
    StepId::NetPointsAll,
    StepId::NetTouchdowns,
    StepId::CoinToss,
];

pub static NFL_2020: RulesModule = RulesModule {
    id: "nfl@2020",
    league: "nfl",
    conferences: &["AFC", "NFC"],
    wild_cards: 3,
    byes: 1,
    division: Procedure {
        name: "NFL division",
        prune_to_division_leaders: false,
        two_club: NFL_DIVISION_STEPS,
        multi_club: NFL_DIVISION_STEPS,
    },
    wild_card: Procedure {
        name: "NFL wild card",
        prune_to_division_leaders: true,
        two_club: NFL_WILDCARD_TWO,
        multi_club: NFL_WILDCARD_MULTI,
    },
};

pub fn select_rules(league: &str, season: i32) -> Result<&'static RulesModule, String> {
    if league == "nfl" && season >= 2020 {
        Ok(&NFL_2020)
    } else {
        Err(format!("no rules module for {league} season {season}"))
    }
}

/// Compact 24-byte stack trace entry for fast CEGAR explanation generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionKind {
    DivisionPruning,
    SameDivisionOrder,
    Step(StepId),
    Unknowable(StepId, TieReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepDecision {
    pub kind: TieKind,
    pub clubs: ClubSet,
    pub step: DecisionKind,
    pub survivors: ClubSet,
}

pub trait TieResolver {
    fn decide(
        &mut self,
        clubs: ClubSet,
        reason: TieReason,
        kind: TieKind,
        label: &str,
        idx: &SeasonIndex,
    ) -> usize;
}

pub struct TieEnv<'a, R: TieResolver> {
    pub idx: &'a SeasonIndex,
    pub s: &'a SeasonState,
    pub rules: &'a RulesModule,
    pub resolver: &'a mut R,
    pub trace: Option<&'a mut Vec<TraceEntry>>,
    pub decisions: Option<&'a mut Vec<StepDecision>>,
    /// When set, ties among clubs whose winning percentage differs from `focus_team`'s cannot change `focus_team`'s fate.
    pub focus_team: Option<usize>,
    /// True during a single-slot final pick where once `focus_team` is eliminated, which rival wins no longer matters.
    pub only_focus_matters: bool,
    /// Lazily populated division orders (rank 0..len per division).
    pub div_orders: [LazyOrder; 16],
}

impl<'a, R: TieResolver> TieEnv<'a, R> {
    pub fn new(
        idx: &'a SeasonIndex,
        s: &'a SeasonState,
        rules: &'a RulesModule,
        resolver: &'a mut R,
        trace: Option<&'a mut Vec<TraceEntry>>,
        decisions: Option<&'a mut Vec<StepDecision>>,
        focus_team: Option<usize>,
    ) -> Self {
        debug_assert!(idx.div_teams.len() <= 16);
        let mut div_orders = std::array::from_fn(|_| LazyOrder::empty());
        for (d, &clubs) in idx.div_teams.iter().enumerate() {
            div_orders[d] = LazyOrder::new(clubs, s);
        }
        Self {
            idx,
            s,
            rules,
            resolver,
            trace,
            decisions,
            focus_team,
            only_focus_matters: false,
            div_orders,
        }
    }

    pub fn ensure_division(&mut self, d: usize, depth: usize, kind: TieKind) {
        if self.div_orders[d].order_len >= depth
            || self.div_orders[d].order_len == self.div_orders[d].total_size
        {
            return;
        }
        let label = if self.trace.is_some() {
            format!("{} division", self.idx.division_names[d])
        } else {
            String::new()
        };
        while self.div_orders[d].order_len < depth
            && self.div_orders[d].head_group < self.div_orders[d].num_groups
        {
            let g_idx = self.div_orders[d].head_group;
            let group = self.div_orders[d].groups[g_idx];
            let winner = if group.len() == 1 {
                group.first().unwrap()
            } else {
                self.pick_winner(group, &self.rules.division, kind, &label)
            };
            self.div_orders[d].record_winner(winner);
        }
    }

    /// Lazily advances division `d` ONLY until the highest-ranked club belonging to `subset` is determined,
    /// avoiding unnecessary 3rd/4th-place tiebreakers below that leader!
    #[inline]
    pub fn best_in_division_among(&mut self, d: usize, subset: ClubSet) -> usize {
        if subset.len() == 1 {
            return subset.first().unwrap();
        }
        loop {
            for &c in self.div_orders[d].slice() {
                if subset.contains(c) {
                    return c;
                }
            }
            let next_depth = self.div_orders[d].order_len + 1;
            let prev_flag = self.only_focus_matters;
            self.only_focus_matters = false;
            self.ensure_division(d, next_depth, TieKind::DivisionOrder);
            self.only_focus_matters = prev_flag;
        }
    }

    pub fn pick_winner(
        &mut self,
        clubs: ClubSet,
        proc: &Procedure,
        kind: TieKind,
        label: &str,
    ) -> usize {
        if let Some(ft) = self.focus_team {
            let first = clubs.first().unwrap();
            if !same_pct(self.s, first, ft) {
                return first;
            }
            if self.only_focus_matters && !clubs.contains(ft) {
                return first;
            }
        }
        let mut set = clubs;
        if proc.prune_to_division_leaders && set.len() > 2 {
            let mut sub_by_div = [ClubSet::EMPTY; 16];
            let mut active_divs = 0u16;
            for c in set.iter() {
                let d = self.idx.div_of[c];
                sub_by_div[d].insert(c);
                active_divs |= 1u16 << d;
            }
            let mut kept = ClubSet::EMPTY;
            for d in 0..16 {
                if (active_divs & (1u16 << d)) != 0 {
                    let leader = self.best_in_division_among(d, sub_by_div[d]);
                    kept.insert(leader);
                }
            }
            if kept.len() < set.len() {
                if let Some(dec) = self.decisions.as_deref_mut() {
                    dec.push(StepDecision {
                        kind,
                        clubs: set,
                        step: DecisionKind::DivisionPruning,
                        survivors: kept,
                    });
                }
                if let Some(tr) = self.trace.as_deref_mut() {
                    tr.push(TraceEntry {
                        context: label.to_string(),
                        clubs: ids_of(self.idx, set),
                        step: "division_pruning".to_string(),
                        survivors: ids_of(self.idx, kept),
                    });
                }
            }
            set = kept;
        }

        if set.len() == 1 {
            return set.first().unwrap();
        }
        if let Some(ft) = self.focus_team
            && self.only_focus_matters
            && !set.contains(ft)
        {
            return set.first().unwrap();
        }

        if proc.prune_to_division_leaders && set.len() == 2 {
            let mut it = set.iter();
            let a = it.next().unwrap();
            let b = it.next().unwrap();
            if self.idx.div_of[a] == self.idx.div_of[b] {
                let winner = self.best_in_division_among(self.idx.div_of[a], set);
                if let Some(dec) = self.decisions.as_deref_mut() {
                    dec.push(StepDecision {
                        kind,
                        clubs: set,
                        step: DecisionKind::SameDivisionOrder,
                        survivors: ClubSet::singleton(winner),
                    });
                }
                return winner;
            }
        }

        let steps = if set.len() == 2 {
            proc.two_club
        } else {
            proc.multi_club
        };
        let scores_known = self.s.scores_complete();

        for &step in steps {
            if let Some(need) = step.needs()
                && !(need == StepNeeds::Scores && scores_known)
            {
                let reason = need.reason();
                let winner = self.resolver.decide(set, reason, kind, label, self.idx);
                if let Some(dec) = self.decisions.as_deref_mut() {
                    dec.push(StepDecision {
                        kind,
                        clubs: set,
                        step: DecisionKind::Unknowable(step, reason),
                        survivors: ClubSet::singleton(winner),
                    });
                }
                if let Some(tr) = self.trace.as_deref_mut() {
                    tr.push(TraceEntry {
                        context: label.to_string(),
                        clubs: ids_of(self.idx, set),
                        step: format!("{} ({})", step.id_str(), reason.as_str()),
                        survivors: ids_of(self.idx, ClubSet::singleton(winner)),
                    });
                }
                return winner;
            }

            let survivors = step.apply(set, self.idx, self.s);
            if let Some(dec) = self.decisions.as_deref_mut() {
                dec.push(StepDecision {
                    kind,
                    clubs: set,
                    step: DecisionKind::Step(step),
                    survivors,
                });
            }
            if survivors.len() < set.len()
                && let Some(tr) = self.trace.as_deref_mut()
            {
                tr.push(TraceEntry {
                    context: label.to_string(),
                    clubs: ids_of(self.idx, set),
                    step: step.id_str().to_string(),
                    survivors: ids_of(self.idx, survivors),
                });
            }
            if survivors.len() == 1 {
                return survivors.first().unwrap();
            }
            if survivors.len() < set.len() {
                return self.pick_winner(survivors, proc, kind, label);
            }
        }

        panic!("{} procedure ended without a winner", proc.name);
    }
}

fn ids_of(idx: &SeasonIndex, clubs: ClubSet) -> Vec<String> {
    clubs.iter().map(|c| idx.team_ids[c].clone()).collect()
}

/// Stack-allocated lazy ordering of clubs grouped by winning percentage.
#[derive(Debug, Clone, Copy)]
pub struct LazyOrder {
    pub order: [usize; MAX_TEAMS],
    pub order_len: usize,
    pub groups: [ClubSet; MAX_TEAMS],
    pub num_groups: usize,
    pub head_group: usize,
    pub total_size: usize,
}

impl LazyOrder {
    pub const fn empty() -> Self {
        Self {
            order: [0; MAX_TEAMS],
            order_len: 0,
            groups: [ClubSet::EMPTY; MAX_TEAMS],
            num_groups: 0,
            head_group: 0,
            total_size: 0,
        }
    }

    pub fn new(clubs: ClubSet, s: &SeasonState) -> Self {
        let mut sorted = [0usize; MAX_TEAMS];
        let mut count = 0usize;
        for c in clubs.iter() {
            sorted[count] = c;
            count += 1;
        }
        sorted[..count].sort_by(|&a, &b| {
            let da = s.pct_den(a);
            let db = s.pct_den(b);
            if da == 0 || db == 0 {
                return (if da == 0 { 1 } else { 0 }).cmp(&(if db == 0 { 1 } else { 0 }));
            }
            let lhs = s.pct_num(b) * da;
            let rhs = s.pct_num(a) * db;
            lhs.cmp(&rhs)
        });

        let mut groups = [ClubSet::EMPTY; MAX_TEAMS];
        let mut num_groups = 0usize;
        let mut prev_rep: Option<usize> = None;
        for &c in &sorted[..count] {
            if let Some(rep) = prev_rep
                && same_pct(s, rep, c)
            {
                groups[num_groups - 1].insert(c);
            } else {
                groups[num_groups] = ClubSet::singleton(c);
                num_groups += 1;
                prev_rep = Some(c);
            }
        }

        Self {
            order: [0; MAX_TEAMS],
            order_len: 0,
            groups,
            num_groups,
            head_group: 0,
            total_size: count,
        }
    }

    pub fn ensure<R: TieResolver>(
        &mut self,
        depth: usize,
        proc: &Procedure,
        kind: TieKind,
        label: &str,
        env: &mut TieEnv<'_, R>,
    ) {
        while self.order_len < depth && self.head_group < self.num_groups {
            if let Some(ft) = env.focus_team
                && (kind == TieKind::Seeding || kind == TieKind::WildCard)
                && self.slice().contains(&ft)
            {
                return;
            }
            let group = self.groups[self.head_group];
            let winner = if group.len() == 1 {
                group.first().unwrap()
            } else {
                let is_last_focus_slot = env.focus_team.is_some()
                    && (kind == TieKind::Seeding || kind == TieKind::WildCard)
                    && self.order_len + 1 == depth;
                let prev = env.only_focus_matters;
                if is_last_focus_slot {
                    env.only_focus_matters = true;
                }
                let w = env.pick_winner(group, proc, kind, label);
                env.only_focus_matters = prev;
                w
            };
            self.record_winner(winner);
        }
    }

    #[inline]
    pub fn record_winner(&mut self, winner: usize) {
        self.order[self.order_len] = winner;
        self.order_len += 1;
        self.groups[self.head_group].remove(winner);
        if self.groups[self.head_group].is_empty() {
            self.head_group += 1;
        }
    }

    #[inline]
    pub fn position_of(&self, team: usize) -> Option<usize> {
        self.order[..self.order_len].iter().position(|&t| t == team)
    }

    #[inline]
    pub fn slice(&self) -> &[usize] {
        &self.order[..self.order_len]
    }
}

#[inline]
fn same_pct(s: &SeasonState, a: usize, b: usize) -> bool {
    let da = s.pct_den(a);
    let db = s.pct_den(b);
    if da == 0 || db == 0 {
        return da == db;
    }
    s.pct_num(a) * db == s.pct_num(b) * da
}
