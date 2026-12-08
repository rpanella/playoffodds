//! The checker: looks for proof that a `scenarios` output is wrong, without trusting any proof of the engine.
//!
//! For every way of every list it looks for a counterexample: a completion of the season, with this week's results
//! inside the way, in which the team is not decided as the way claims. A counterexample is replayed through the
//! seeding code, so it stands on its own: the way is false. Finding none proves nothing.
//!
//! For a complete list it also probes results just outside the ways. Where the searches agree that everything is
//! decided there too, the list may be missing a way. That side rests on the searches and is reported as a suspect.
//!
//! Only the searches and the seeding code are called, never the solver, and every budget is a node count.

use serde_json::Value;
use standings_clinch::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_clinch::points_bnb::{exact_combinatorial_search, exact_combinatorial_search_game_only};
use standings_clinch::SCENARIO_METHOD;
use standings_clinch::fullset::{PAIRS_IN_A_RUN, check_full, check_proof_records};
use standings_clinch::scenarios::wording_fits;
use standings_clinch::status_search::status_first_search;
use standings_core::{ClinchTarget, Outcome, SeasonState, verify_completion};

use crate::{Rng, Season, letter_of, mask_of};

pub struct CheckOptions {
    /// Ways looked at in each list (0: all of them). A sample is spread over the list.
    pub max_ways: usize,
    /// Results probed outside the ways of each complete list (0: next to every condition of every way).
    pub max_probes: usize,
    pub seed: u64,
    /// Only this team's lists.
    pub team: Option<String>,
    /// Every pair of ways of a complete list is looked at for the full set, however many there are; otherwise as
    /// many as the engine looks at in a run.
    pub every_pair: bool,
}

#[derive(Default)]
pub struct CheckReport {
    pub lists: usize,
    pub complete_lists: usize,
    pub ways: usize,
    pub ways_checked: usize,
    pub false_lists: usize,
    pub false_ways: usize,
    pub probes: usize,
    pub suspect_lists: usize,
    pub suspects: usize,
    /// Lists of this engine that are not written as it writes them: a complete list that is not the full set of
    /// its ways, a condition whose wording does not say what its results say, a condition of another kind, a way
    /// that names a game twice, or records of how the ways were proven (which ways rest on the solver, which kept
    /// ways have to be proven again) that cannot be read or do not fit together.
    pub badly_written: usize,
    /// One line per false way (with the whole completion that refutes it), per suspect and per list that is badly
    /// written.
    pub findings: Vec<String>,
}

impl CheckReport {
    pub fn failed(&self) -> bool {
        self.false_ways + self.suspects + self.badly_written > 0
    }
}

/// Search nodes for one try at a counterexample inside a way, for one try at a single result set, and for
/// settling that a single result set holds none.
const WAY_NODES: usize = 60_000;
pub(crate) const POINT_NODES: usize = 6_000;
const DECIDED_NODES: usize = 150_000;
/// With at most this many games after the week, a combination of the week's results is settled by putting every
/// completion through the seeding code.
const MOST_LATER_FOR_ALL: usize = 7;

struct AtLeast {
    min_half_wins: i64,
    /// Position in the week, and the results that count as a win for the condition.
    games: Vec<(usize, u8)>,
}

struct Way {
    cube: Vec<u8>,
    at_least: Vec<AtLeast>,
}

fn half_wins(al: &AtLeast, pt: &[u8]) -> i64 {
    al.games
        .iter()
        .map(|&(v, win)| {
            if (pt[v] & win) != 0 {
                2
            } else if pt[v] == MASK_TIE {
                1
            } else {
                0
            }
        })
        .sum()
}

fn way_holds(w: &Way, pt: &[u8]) -> bool {
    pt.iter().zip(&w.cube).all(|(p, c)| (p & c) != 0) && w.at_least.iter().all(|al| half_wins(al, pt) >= al.min_half_wins)
}

pub(crate) fn mask_of_results(v: &Value) -> Result<u8, String> {
    let mut m = 0;
    for r in v.as_array().ok_or("a condition without results")? {
        m |= match r.as_str() {
            Some("home") => MASK_HOME,
            Some("away") => MASK_AWAY,
            Some("tie") => MASK_TIE,
            other => return Err(format!("unknown result {other:?}")),
        };
    }
    if m == 0 {
        return Err("a condition with no result".to_string());
    }
    Ok(m)
}

/// What one combination of the week's results comes to (`Ctx::settled`).
pub(crate) enum Settled {
    /// A completion from it leaves the question open: found and replayed through the seeding code.
    Possible,
    /// Every completion from it is decided: each was put through the seeding code.
    Decided,
    /// Two searches say that every completion is decided. They share their pruning, so this is no proof.
    SearchesSayDecided,
    Undecided,
}

pub(crate) struct Ctx<'a> {
    pub(crate) season: &'a Season,
    pub(crate) week: Vec<usize>,
}

impl<'a> Ctx<'a> {
    /// The season with the week of an output: the games the output's ways are about. They have to be the games of
    /// the season's week, in its order. An output that leaves one out would have every way and every region
    /// looked at without that game, whatever they say of it.
    pub(crate) fn of(season: &'a Season, output: &Value) -> Result<Self, String> {
        let games = output["games"].as_array().ok_or("the output has no games")?;
        let mut week = Vec::with_capacity(games.len());
        for g in games {
            let id = g.as_str().ok_or("a game that is not an id")?;
            week.push(*season.idx.game_index.get(id).ok_or_else(|| format!("the output names game {id}, which the input does not have"))?);
        }
        if week != season.week {
            return Err(format!("{}: the games of the output are not the games of the input's week", season.name));
        }
        Ok(Ctx { season, week })
    }

    /// Whether the completion is a real counterexample with this week's results inside `cube`.
    fn replays(&self, w: &[Outcome], team: usize, target: ClinchTarget, want_make: bool, cube: &[u8]) -> bool {
        let (idx, baseline) = (&self.season.idx, &self.season.baseline);
        let mut s = baseline.clone();
        for g in 0..idx.game_ids.len() {
            if baseline.result[g] != Outcome::Unplayed {
                continue;
            }
            if w[g] == Outcome::Unplayed {
                return false;
            }
            s.apply(idx, g, w[g], None);
        }
        if self.week.iter().zip(cube).any(|(&g, &m)| (mask_of(w[g]) & m) == 0) {
            return false;
        }
        verify_completion(idx, &s, self.season.rules, team, target, want_make, false, None)
    }

    /// A completion with this week's results inside `cube` in which the team reaches (`want_make`) or misses the
    /// target. None when no search finds one within `nodes`.
    pub(crate) fn counterexample(&self, team: usize, target: ClinchTarget, want_make: bool, cube: &[u8], nodes: usize) -> Option<Vec<Outcome>> {
        let (idx, baseline, rules) = (&self.season.idx, &self.season.baseline, self.season.rules);
        for conditional in [true, false] {
            if let Some((true, Some(w))) = status_first_search(
                idx, baseline, rules, team, target, want_make, false, false, conditional, &self.week, cube, nodes, None,
            ) && self.replays(&w, team, target, want_make, cube)
            {
                return Some(w);
            }
        }
        if let Some((true, Some(w))) =
            exact_combinatorial_search(idx, baseline, rules, team, target, want_make, false, &self.week, cube, nodes, None)
            && self.replays(&w, team, target, want_make, cube)
        {
            return Some(w);
        }
        None
    }

    /// Whether the searches agree that every completion from this single result set is decided: none found, and one
    /// search says there is none while the other does not object.
    pub(crate) fn looks_decided(&self, team: usize, target: ClinchTarget, want_make: bool, pt: &[u8]) -> bool {
        if self.counterexample(team, target, want_make, pt, POINT_NODES).is_some() {
            return false;
        }
        let (idx, baseline, rules) = (&self.season.idx, &self.season.baseline, self.season.rules);
        let a = status_first_search(idx, baseline, rules, team, target, want_make, false, false, true, &self.week, pt, DECIDED_NODES, None);
        let b = exact_combinatorial_search(idx, baseline, rules, team, target, want_make, false, &self.week, pt, DECIDED_NODES, None);
        matches!(a, Some((false, _))) && !matches!(b, Some((true, _))) || matches!(b, Some((false, _))) && !matches!(a, Some((true, _)))
    }

    /// What one combination of the week's results comes to: whether some completion from it leaves the question
    /// open. A completion that does is found and replayed, by a short search or by a longer one. Where the games
    /// after the week are few, every completion is put through the seeding code, and "none" is then proven. Where
    /// they are many, two searches can both say "none"; they are written apart but prune by one routine, so their
    /// agreement is not a proof and is reported as what it is.
    pub(crate) fn settled(&self, team: usize, target: ClinchTarget, want_make: bool, pt: &[u8]) -> Settled {
        if self.counterexample(team, target, want_make, pt, POINT_NODES).is_some() {
            return Settled::Possible;
        }
        let (idx, baseline, rules) = (&self.season.idx, &self.season.baseline, self.season.rules);
        let later: Vec<usize> = self.season.open_games().into_iter().filter(|g| !self.week.contains(g)).collect();
        if later.len() <= MOST_LATER_FOR_ALL {
            let results = [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie];
            let mut at_the_point = baseline.clone();
            for (&g, &m) in self.week.iter().zip(pt) {
                let result = results.into_iter().find(|&r| mask_of(r) == m).expect("one result for each game of the week");
                at_the_point.apply(idx, g, result, None);
            }
            let open = (0..3usize.pow(later.len() as u32)).any(|mut code| {
                let mut state = at_the_point.clone();
                for &g in &later {
                    state.apply(idx, g, results[code % 3], None);
                    code /= 3;
                }
                verify_completion(idx, &state, rules, team, target, want_make, false, None)
            });
            return if open { Settled::Possible } else { Settled::Decided };
        }
        let a = status_first_search(idx, baseline, rules, team, target, want_make, false, false, true, &self.week, pt, DECIDED_NODES, None);
        let b = exact_combinatorial_search_game_only(idx, baseline, rules, team, target, want_make, false, &self.week, pt, DECIDED_NODES, None);
        // A completion that the longer searches found counts like any other, once it is replayed.
        for found in [&a, &b] {
            if let Some((true, Some(w))) = found
                && self.replays(w, team, target, want_make, pt)
            {
                return Settled::Possible;
            }
        }
        if matches!(a, Some((false, _))) && matches!(b, Some((false, _))) { Settled::SearchesSayDecided } else { Settled::Undecided }
    }

    /// The season with the games after the week settled as a region's `later` has them: a letter for each game the
    /// season counts (the regular-season games of the input that were not cancelled), in the input's order (`H`,
    /// `A`, `T`, and `-` for a game of the week or one played before it). Every game that is open after the week
    /// has to have a result there, and no other game may have one.
    pub(crate) fn with_later(&self, later: &str) -> Result<SeasonState, String> {
        let (idx, baseline) = (&self.season.idx, &self.season.baseline);
        let letters: Vec<char> = later.chars().collect();
        if letters.len() != idx.game_ids.len() {
            return Err(format!("later results for {} games, and the season counts {}", letters.len(), idx.game_ids.len()));
        }
        let mut state = baseline.clone();
        for (g, &letter) in letters.iter().enumerate() {
            let open_later = baseline.result[g] == Outcome::Unplayed && !self.week.contains(&g);
            let result = match letter {
                'H' => Outcome::HomeWin,
                'A' => Outcome::AwayWin,
                'T' => Outcome::Tie,
                '-' if !open_later => continue,
                '-' => return Err(format!("later results that leave game {} open", idx.game_ids[g])),
                other => return Err(format!("later results with the letter {other:?}")),
            };
            if !open_later {
                return Err(format!("later results for game {}, which is of the week or was played before it", idx.game_ids[g]));
            }
            state.apply(idx, g, result, None);
        }
        Ok(state)
    }

    /// Whether the one completion made of these later results and this combination of the week's results leaves the
    /// question open. Nothing is searched: the completion goes through the seeding code.
    pub(crate) fn open_with(&self, later: &SeasonState, team: usize, target: ClinchTarget, want_make: bool, pt: &[u8]) -> bool {
        let idx = &self.season.idx;
        let mut state = later.clone();
        for (&g, &m) in self.week.iter().zip(pt) {
            let result = [Outcome::HomeWin, Outcome::AwayWin, Outcome::Tie].into_iter().find(|&r| mask_of(r) == m).expect("one result for each game of the week");
            state.apply(idx, g, result, None);
        }
        verify_completion(idx, &state, self.season.rules, team, target, want_make, false, None)
    }

    pub(crate) fn show_week(&self, pt: &[u8]) -> String {
        let letter = |m: u8| match m {
            MASK_HOME => 'h',
            MASK_AWAY => 'a',
            MASK_TIE => 't',
            _ => '?',
        };
        let parts: Vec<String> =
            self.week.iter().zip(pt).map(|(&g, &m)| format!("{}={}", self.season.idx.game_ids[g], letter(m))).collect();
        parts.join(",")
    }

    fn show_completion(&self, w: &[Outcome]) -> String {
        let (idx, baseline) = (&self.season.idx, &self.season.baseline);
        let parts: Vec<String> = (0..idx.game_ids.len())
            .filter(|&g| baseline.result[g] == Outcome::Unplayed)
            .map(|g| format!("{}={}", idx.game_ids[g], letter_of(w[g])))
            .collect();
        parts.join(",")
    }
}

/// A random single result set inside `cube`. Ties are rare in real results but the lists condition on them, so
/// where a tie is allowed beside a win or a loss, it is the result one time in eight.
pub(crate) fn random_in(cube: &[u8], rng: &mut Rng) -> Vec<u8> {
    cube.iter()
        .map(|&m| {
            let no_tie: Vec<u8> = [MASK_HOME, MASK_AWAY].into_iter().filter(|b| (m & b) != 0).collect();
            let tie_allowed = (m & MASK_TIE) != 0;
            if no_tie.is_empty() || (tie_allowed && rng.below(8) == 0) {
                MASK_TIE
            } else {
                no_tie[rng.below(no_tie.len() as u64) as usize]
            }
        })
        .collect()
}

/// `count` indices out of `n`, spread evenly (all of them when `count` is 0 or at least `n`).
fn spread(n: usize, count: usize) -> Vec<usize> {
    if count == 0 || count >= n {
        (0..n).collect()
    } else {
        (0..count).map(|i| i * n / count).collect()
    }
}

pub fn check_output(season: &Season, output: &Value, opts: &CheckOptions) -> Result<CheckReport, String> {
    let idx = &season.idx;
    let cx = Ctx::of(season, output)?;
    let pos = |id: &str| -> Result<usize, String> {
        let g = idx.game_index.get(id).ok_or_else(|| format!("unknown game {id}"))?;
        cx.week.iter().position(|wg| wg == g).ok_or_else(|| format!("a way names game {id}, which is not one of this week's"))
    };
    let mut rng = Rng::new(opts.seed);
    let mut report = CheckReport::default();

    for sc in output["scenarios"].as_array().ok_or("the output has no scenarios")? {
        let team_id = sc["team"].as_str().ok_or("a list without a team")?;
        if opts.team.as_ref().is_some_and(|only| only != team_id) {
            continue;
        }
        let team = *idx.team_index.get(team_id).ok_or_else(|| format!("unknown team {team_id}"))?;
        let target_name = sc["target"].as_str().unwrap_or("");
        let target = match target_name {
            "playoffs" => ClinchTarget::Playoffs,
            "division" => ClinchTarget::Division,
            "top_seed" => ClinchTarget::TopSeed,
            other => return Err(format!("unknown target {other}")),
        };
        let outcome = sc["outcome"].as_str().unwrap_or("");
        // An elimination way is false if some completion gets the team in; a clinch way if one leaves it out.
        let want_make = match outcome {
            "eliminate" => true,
            "clinch" => false,
            other => return Err(format!("unknown outcome {other}")),
        };
        let complete = sc["complete"].as_bool().ok_or("a list without a complete flag")?;
        let alternatives = sc["alternatives"].as_array().ok_or("a list without ways")?;
        let name = format!("{} {team_id} {target_name} {outcome}", season.name);
        report.lists += 1;
        report.complete_lists += usize::from(complete);

        // What this engine writes is held to more than what any engine writes: plain conditions only, whose wording
        // says what their results say.
        let of_this_engine = output["method"].as_str() == Some(SCENARIO_METHOD);
        let mut badly_written: Option<String> = None;
        let mut ways: Vec<Way> = Vec::with_capacity(alternatives.len());
        for alt in alternatives {
            let mut w = Way { cube: vec![MASK_ANY; cx.week.len()], at_least: Vec::new() };
            for c in alt.as_array().ok_or("a way that is not a list of conditions")? {
                if of_this_engine && badly_written.is_none() {
                    let plain = c.get("kind").is_none() && c.get("min_half_wins").is_none() && c.get("games").is_none();
                    let fits = serde_json::from_value(c.clone()).is_ok_and(|condition| wording_fits(idx, &condition));
                    if !plain {
                        badly_written = Some(format!("GROUPED {name}: a condition that is not a plain one: {c}"));
                    } else if !fits {
                        badly_written = Some(format!("WORDING {name}: a condition whose wording does not say what its results say: {c}"));
                    }
                }
                if c.get("kind").and_then(Value::as_str) == Some("at_least") {
                    let mut games = Vec::new();
                    for g in c["games"].as_array().ok_or("an at-least condition without games")? {
                        games.push((pos(g["game"].as_str().unwrap_or(""))?, mask_of_results(&g["results"])?));
                    }
                    w.at_least.push(AtLeast { min_half_wins: c["min_half_wins"].as_i64().ok_or("an at-least condition without a count")?, games });
                } else {
                    let v = pos(c["game"].as_str().unwrap_or(""))?;
                    if of_this_engine && badly_written.is_none() && w.cube[v] != MASK_ANY {
                        badly_written = Some(format!("TWICE {name}: a way that names a game twice: {alt}"));
                    }
                    w.cube[v] &= mask_of_results(&c["results"])?;
                    if w.cube[v] == 0 {
                        return Err(format!("{name}: a way with no result left for a game"));
                    }
                }
            }
            ways.push(w);
        }
        report.ways += ways.len();

        // 0. A complete list of this engine is every way that cannot be widened: no way lies inside another, and
        // no two ways merge into a way that is not there (`fullset.rs`).
        if of_this_engine && complete && badly_written.is_none() {
            let cubes: Vec<Vec<u8>> = ways.iter().map(|w| w.cube.clone()).collect();
            if let Err(why) = check_full(&cubes, if opts.every_pair { usize::MAX } else { PAIRS_IN_A_RUN }) {
                badly_written = Some(format!("NOT FULL {name}: {why}"));
            }
        }
        // 0b. What a list of this engine says of how its ways were proven: whether it rests on the solver, a flag
        // beside each way where it does, and the ways it holds, those a search proved and those a search has to
        // prove again. A reader acts on these, so they are read as strictly as the ways and have to fit
        // together (`check_proof_records`).
        if of_this_engine && badly_written.is_none() {
            let records = || -> Result<(), String> {
                let by_solver = match sc.get("by_solver") {
                    None => false,
                    Some(flag) => flag.as_bool().ok_or("`by_solver` is not true or false")?,
                };
                let mut flags: Vec<bool> = Vec::new();
                if let Some(given) = sc.get("ways_by_solver") {
                    for flag in given.as_array().ok_or("`ways_by_solver` is not a list")? {
                        flags.push(flag.as_bool().ok_or_else(|| format!("a flag that is not true or false: {flag}"))?);
                    }
                }
                let kept_ways = |field: &str| -> Result<Vec<Vec<u8>>, String> {
                    let mut kept_ways: Vec<Vec<u8>> = Vec::new();
                    let Some(given) = sc.get(field) else {
                        return Ok(kept_ways);
                    };
                    for way in given.as_array().ok_or_else(|| format!("`{field}` is not a list"))? {
                        let mut cube = vec![MASK_ANY; cx.week.len()];
                        for c in way.as_array().ok_or("a kept way that is not a list of conditions")? {
                            let plain = c.get("kind").is_none() && c.get("min_half_wins").is_none() && c.get("games").is_none();
                            if !plain || !serde_json::from_value(c.clone()).is_ok_and(|condition| wording_fits(idx, &condition)) {
                                return Err(format!("a kept way with a condition that is not a plain one, or whose wording does not say what its results say: {c}"));
                            }
                            let v = pos(c["game"].as_str().unwrap_or(""))?;
                            if cube[v] != MASK_ANY {
                                return Err(format!("a kept way that names a game twice: {way}"));
                            }
                            cube[v] = mask_of_results(&c["results"])?;
                        }
                        kept_ways.push(cube);
                    }
                    Ok(kept_ways)
                };
                let cubes: Vec<Vec<u8>> = ways.iter().map(|w| w.cube.clone()).collect();
                check_proof_records(&cubes, complete, by_solver, &flags, &kept_ways("solver_kept")?, &kept_ways("search_kept")?)
            };
            if let Err(why) = records() {
                badly_written = Some(format!("FLAGS {name}: {why}"));
            }
        }
        if let Some(finding) = badly_written {
            report.badly_written += 1;
            report.findings.push(finding);
        }

        // 1. A counterexample inside a way.
        let mut list_false = false;
        for k in spread(ways.len(), opts.max_ways) {
            let w = &ways[k];
            report.ways_checked += 1;
            let mut cubes: Vec<Vec<u8>> = Vec::new();
            if w.at_least.is_empty() {
                cubes.push(w.cube.clone());
            } else {
                // Settings of the at-least games that meet every count; each is a plain way inside this one. Those
                // that only just meet a count are kept more often.
                let mut tries = 0;
                while cubes.len() < 24 && tries < 4_000 {
                    tries += 1;
                    let mut c = w.cube.clone();
                    for al in &w.at_least {
                        for &(v, _) in &al.games {
                            let allowed: Vec<u8> = [MASK_HOME, MASK_AWAY, MASK_TIE].into_iter().filter(|b| (c[v] & b) != 0).collect();
                            if allowed.len() > 1 {
                                c[v] = allowed[rng.below(allowed.len() as u64) as usize];
                            }
                        }
                    }
                    if w.at_least.iter().all(|al| half_wins(al, &c) >= al.min_half_wins) {
                        let slack: i64 = w.at_least.iter().map(|al| half_wins(al, &c) - al.min_half_wins).sum();
                        if slack <= 1 || rng.below(4) == 0 {
                            cubes.push(c);
                        }
                    }
                }
            }
            for c in &cubes {
                if let Some(found) = cx.counterexample(team, target, want_make, c, WAY_NODES) {
                    list_false = true;
                    report.false_ways += 1;
                    report.findings.push(format!("FALSE {name} way {k}: {}", cx.show_completion(&found)));
                    break;
                }
            }
        }
        report.false_lists += usize::from(list_false);

        // 2. For a complete list: results just outside the ways, and random results, that look decided anyway.
        if complete && !list_false {
            let mut points: Vec<Vec<u8>> = Vec::new();
            for w in &ways {
                for v in 0..cx.week.len() {
                    if w.cube[v] == MASK_ANY {
                        continue;
                    }
                    for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
                        if (w.cube[v] & bit) == 0 {
                            let mut pt = random_in(&w.cube, &mut rng);
                            pt[v] = bit;
                            points.push(pt);
                        }
                    }
                }
            }
            for _ in 0..24 {
                points.push(random_in(&vec![MASK_ANY; cx.week.len()], &mut rng));
            }
            points.retain(|pt| !ways.iter().any(|w| way_holds(w, pt)));
            let mut list_suspects = 0;
            for i in spread(points.len(), opts.max_probes) {
                report.probes += 1;
                if list_suspects < 3 && cx.looks_decided(team, target, want_make, &points[i]) {
                    list_suspects += 1;
                    report.findings.push(format!("SUSPECT {name}: outside every way, yet decided: {}", cx.show_week(&points[i])));
                }
            }
            report.suspects += list_suspects;
            report.suspect_lists += usize::from(list_suspects > 0);
        }
    }
    Ok(report)
}
