use std::collections::BTreeMap;

use crate::procedure::{LazyOrder, RulesModule, StepDecision, TieEnv, TieResolver, select_rules};
use crate::season::{InputError, SeasonIndex, SeasonState, prepare_season};
use crate::types::{
    ClinchTarget, ClubSet, MAX_TEAMS, RecordWLT, STANDINGS_VERSION, StandingsInput,
    StandingsOutput, TeamStanding, TieKind, TieReason, TraceEntry, UnresolvedTie,
};

pub struct SeedingResult {
    pub division_orders: Vec<Vec<usize>>,
    pub conference_orders: Vec<Vec<usize>>,
    pub seeds: Vec<Vec<usize>>,
    pub division_winner: ClubSet,
}

pub fn compute_seeding<R: TieResolver>(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    resolver: &mut R,
    mut trace: Option<&mut Vec<TraceEntry>>,
    full: bool,
) -> SeedingResult {
    let mut env = TieEnv::new(idx, s, rules, resolver, trace.as_deref_mut(), None, None);
    let mut division_winner = ClubSet::EMPTY;
    let mut seeds = Vec::with_capacity(idx.conference_names.len());
    let mut conference_orders = Vec::with_capacity(idx.conference_names.len());

    let need_labels = env.trace.is_some();

    for (c, conf) in idx.conference_names.iter().enumerate() {
        let mut winners = ClubSet::EMPTY;
        for &d in &idx.divs_of_conf[c] {
            env.ensure_division(d, 1, TieKind::DivisionTitle);
            let w = env.div_orders[d].order[0];
            division_winner.insert(w);
            winners.insert(w);
        }

        let seed_label = if need_labels {
            format!("{conf} division winners")
        } else {
            String::new()
        };
        let mut top = LazyOrder::new(winners, s);
        top.ensure(
            winners.len(),
            &rules.wild_card,
            TieKind::Seeding,
            &seed_label,
            &mut env,
        );

        let rest_clubs = ClubSet(idx.conf_teams[c].0 & !division_winner.0);
        let mut rest = LazyOrder::new(rest_clubs, s);
        let wc_label = if need_labels {
            format!("{conf} wild card")
        } else {
            String::new()
        };
        rest.ensure(
            rules.wild_cards,
            &rules.wild_card,
            TieKind::WildCard,
            &wc_label,
            &mut env,
        );
        if full {
            let co_label = if need_labels {
                format!("{conf} conference order")
            } else {
                String::new()
            };
            rest.ensure(
                rest.total_size,
                &rules.wild_card,
                TieKind::ConferenceOrder,
                &co_label,
                &mut env,
            );
        }

        let mut conf_seeds = Vec::with_capacity(top.order_len + rules.wild_cards);
        conf_seeds.extend_from_slice(top.slice());
        let wc_take = rest.order_len.min(rules.wild_cards);
        conf_seeds.extend_from_slice(&rest.slice()[..wc_take]);
        seeds.push(conf_seeds);

        let mut conf_order = Vec::with_capacity(top.order_len + rest.order_len);
        conf_order.extend_from_slice(top.slice());
        conf_order.extend_from_slice(rest.slice());
        conference_orders.push(conf_order);
    }

    if full {
        for d in 0..idx.div_teams.len() {
            let len = idx.div_teams[d].len();
            env.ensure_division(d, len, TieKind::DivisionOrder);
        }
    }

    let division_orders = (0..idx.div_teams.len())
        .map(|d| env.div_orders[d].slice().to_vec())
        .collect();

    SeedingResult {
        division_orders,
        conference_orders,
        seeds,
        division_winner,
    }
}

struct StandingsResolver<'a> {
    unresolved: &'a mut Vec<UnresolvedTie>,
}

impl TieResolver for StandingsResolver<'_> {
    fn decide(
        &mut self,
        clubs: ClubSet,
        reason: TieReason,
        _kind: TieKind,
        label: &str,
        idx: &SeasonIndex,
    ) -> usize {
        let club_ids: Vec<String> = clubs.iter().map(|c| idx.team_ids[c].clone()).collect();
        self.unresolved.push(UnresolvedTie {
            context: label.to_string(),
            clubs: club_ids,
            reason,
        });
        clubs
            .iter()
            .min_by(|&a, &b| idx.team_ids[a].cmp(&idx.team_ids[b]))
            .unwrap()
    }
}

pub fn compute_standings(
    input: &StandingsInput,
    with_trace: bool,
) -> Result<StandingsOutput, InputError> {
    let rules = select_rules(&input.league, input.season).map_err(InputError)?;
    let (idx, s) = prepare_season(input, Some(rules.conferences))?;

    let mut unresolved = Vec::new();
    let mut trace = if with_trace { Some(Vec::new()) } else { None };
    let mut resolver = StandingsResolver {
        unresolved: &mut unresolved,
    };

    let seeding = compute_seeding(&idx, &s, rules, &mut resolver, trace.as_mut(), true);

    let mut seed_of = [None; MAX_TEAMS];
    for list in &seeding.seeds {
        for (i, &t) in list.iter().enumerate() {
            seed_of[t] = Some(i + 1);
        }
    }
    let mut div_rank = [0usize; MAX_TEAMS];
    for order in &seeding.division_orders {
        for (i, &t) in order.iter().enumerate() {
            div_rank[t] = i + 1;
        }
    }
    let mut conf_rank = [0usize; MAX_TEAMS];
    for order in &seeding.conference_orders {
        for (i, &t) in order.iter().enumerate() {
            conf_rank[t] = i + 1;
        }
    }

    let teams = (0..idx.n)
        .map(|t| {
            let den = s.pct_den(t);
            let pct = if den == 0 {
                0.0
            } else {
                ((s.pct_num(t) as f64 / den as f64) * 1000.0).round() / 1000.0
            };
            TeamStanding {
                id: idx.team_ids[t].clone(),
                conference: idx.conference_names[idx.conf_of[t]].clone(),
                division: idx.division_names[idx.div_of[t]].clone(),
                record: RecordWLT {
                    w: i32::from(s.w[t]),
                    l: i32::from(s.l[t]),
                    t: i32::from(s.t[t]),
                },
                pct,
                division_record: RecordWLT {
                    w: i32::from(s.dw[t]),
                    l: i32::from(s.dl[t]),
                    t: i32::from(s.dt[t]),
                },
                conference_record: RecordWLT {
                    w: i32::from(s.cw[t]),
                    l: i32::from(s.cl[t]),
                    t: i32::from(s.ct[t]),
                },
                points_for: s.pf[t],
                points_against: s.pa[t],
                division_rank: div_rank[t],
                conference_rank: conf_rank[t],
                division_winner: seeding.division_winner.contains(t),
                seed: seed_of[t],
            }
        })
        .collect();

    let mut seeds = BTreeMap::new();
    for (c, conf) in idx.conference_names.iter().enumerate() {
        seeds.insert(
            conf.clone(),
            seeding.seeds[c]
                .iter()
                .map(|&t| idx.team_ids[t].clone())
                .collect(),
        );
    }

    Ok(StandingsOutput {
        schema: "standings-output/1".to_string(),
        engine_version: STANDINGS_VERSION.to_string(),
        rules_id: rules.id.to_string(),
        league: input.league.clone(),
        season: input.season,
        as_of: input.as_of.clone(),
        teams,
        seeds,
        unresolved,
        trace,
    })
}

/// Fast single-team target check computing only the divisions and ties that can affect `team`.
#[inline]
pub fn team_reaches<R: TieResolver>(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    resolver: &mut R,
    team: usize,
    target: ClinchTarget,
    decisions: Option<&mut Vec<StepDecision>>,
) -> bool {
    let mut env = TieEnv::new(idx, s, rules, resolver, None, decisions, Some(team));
    let own_div = idx.div_of[team];
    env.ensure_division(own_div, 1, TieKind::DivisionTitle);
    let won_division = env.div_orders[own_div].order[0] == team;

    match target {
        ClinchTarget::Division => return won_division,
        ClinchTarget::Playoffs if won_division => return true,
        ClinchTarget::TopSeed if !won_division => return false,
        _ => {}
    }

    let c = idx.conf_of[team];
    let mut winners = ClubSet::EMPTY;
    for &d in &idx.divs_of_conf[c] {
        env.ensure_division(d, 1, TieKind::DivisionTitle);
        winners.insert(env.div_orders[d].order[0]);
    }

    if target == ClinchTarget::TopSeed {
        let mut top = LazyOrder::new(winners, s);
        top.ensure(1, &rules.wild_card, TieKind::Seeding, "", &mut env);
        return top.order[0] == team;
    }

    let rest_clubs = ClubSet(idx.conf_teams[c].0 & !winners.0);
    let mut rest = LazyOrder::new(rest_clubs, s);
    rest.ensure(
        rules.wild_cards,
        &rules.wild_card,
        TieKind::WildCard,
        "",
        &mut env,
    );
    rest.slice().contains(&team)
}

struct ChoiceResolver<'a> {
    team: usize,
    favor_team: bool,
    choices: &'a mut Vec<(usize, usize)>,
    depth: usize,
}

impl TieResolver for ChoiceResolver<'_> {
    #[inline]
    fn decide(
        &mut self,
        clubs: ClubSet,
        _reason: TieReason,
        _kind: TieKind,
        _label: &str,
        _idx: &SeasonIndex,
    ) -> usize {
        let mut ordered = [0usize; MAX_TEAMS];
        let mut len = 0usize;
        if self.favor_team && clubs.contains(self.team) {
            ordered[len] = self.team;
            len += 1;
        }
        for c in clubs.iter() {
            if c != self.team {
                ordered[len] = c;
                len += 1;
            }
        }
        if !self.favor_team && clubs.contains(self.team) {
            ordered[len] = self.team;
            len += 1;
        }

        if self.depth == self.choices.len() {
            self.choices.push((0, len));
        }
        let pick = self.choices[self.depth].0;
        self.depth += 1;
        ordered[pick]
    }
}

/// Evaluates a complete season state `s` against `(team, target)`, exploring every resolution of
/// unknowable steps (scores/touchdowns/coin toss):
/// - `want_make = true, all_ties = false`: true iff SOME resolution puts `team` into `target`.
/// - `want_make = false, all_ties = false`: true iff SOME resolution leaves `team` OUT of `target`.
/// - `all_ties = true`: true iff EVERY resolution achieves `want_make`.
///
/// When returning `false` and `decisions_out` is `Some`, appends the deterministic `StepDecision`
/// trace explaining why `s` failed (for CEGAR cut extraction).
pub fn verify_completion(
    idx: &SeasonIndex,
    s: &SeasonState,
    rules: &RulesModule,
    team: usize,
    target: ClinchTarget,
    want_make: bool,
    all_ties: bool,
    mut decisions_out: Option<&mut Vec<StepDecision>>,
) -> bool {
    let mut choices: Vec<(usize, usize)> = Vec::new();
    let favor_team = want_make != all_ties;

    loop {
        let depth = {
            let mut resolver = ChoiceResolver {
                team,
                favor_team,
                choices: &mut choices,
                depth: 0,
            };
            let reached = team_reaches(
                idx,
                s,
                rules,
                &mut resolver,
                team,
                target,
                decisions_out.as_deref_mut(),
            );
            let matched = reached == want_make;
            if !all_ties && matched {
                return true;
            }
            if all_ties && !matched {
                return false;
            }
            resolver.depth
        };

        choices.truncate(depth);
        while let Some(&(pick, arity)) = choices.last() {
            if pick + 1 == arity {
                choices.pop();
            } else {
                break;
            }
        }
        let Some(last) = choices.last_mut() else {
            break;
        };
        last.0 += 1;
    }

    all_ties
}
