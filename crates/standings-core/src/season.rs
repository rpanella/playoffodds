use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::DateTime;

use crate::types::{
    ClubSet, GameStatus, MAX_TEAMS, Outcome, SeasonType, StandingsInput,
};

#[derive(Debug, Clone)]
pub struct InputError(pub String);

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InputError {}

/// Static alignment and regular-season schedule for one league-season.
#[derive(Debug, Clone)]
pub struct SeasonIndex {
    pub n: usize,
    pub team_ids: Vec<String>,
    pub team_index: HashMap<String, usize>,
    pub conference_names: Vec<String>,
    pub division_names: Vec<String>,
    pub conf_of: [usize; MAX_TEAMS],
    pub div_of: [usize; MAX_TEAMS],
    pub conf_teams: Vec<ClubSet>,
    pub div_teams: Vec<ClubSet>,
    pub divs_of_conf: Vec<Vec<usize>>,
    /// Scheduled opponent bitmask over the full regular season (played or not).
    pub scheduled_opp_mask: [u64; MAX_TEAMS],
    pub scheduled_games_count: [u16; MAX_TEAMS],
    pub scheduled_div_games_count: [u16; MAX_TEAMS],
    pub scheduled_conf_games_count: [u16; MAX_TEAMS],

    pub game_ids: Vec<String>,
    pub game_index: HashMap<String, usize>,
    pub game_weeks: Vec<Option<i32>>,
    pub game_starts: Vec<Option<String>>,
    pub home: Vec<usize>,
    pub away: Vec<usize>,
    pub division_game: Vec<bool>,
    pub conference_game: Vec<bool>,
    pub team_games: Vec<Vec<usize>>,
}

impl SeasonIndex {
    pub fn build(
        input: &StandingsInput,
        allowed_conferences: Option<&[&str]>,
    ) -> Result<Self, InputError> {
        let n = input.teams.len();
        if n == 0 || n > MAX_TEAMS {
            return Err(InputError(format!(
                "supported team count is 1..={MAX_TEAMS}, got {n}"
            )));
        }

        let mut team_ids = Vec::with_capacity(n);
        let mut team_index = HashMap::with_capacity(n);
        for (i, t) in input.teams.iter().enumerate() {
            if team_index.contains_key(&t.id) {
                return Err(InputError(format!("duplicate team id: {}", t.id)));
            }
            team_ids.push(t.id.clone());
            team_index.insert(t.id.clone(), i);
        }

        let conference_names: Vec<String> = input
            .teams
            .iter()
            .map(|t| t.conference.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let division_names: Vec<String> = input
            .teams
            .iter()
            .map(|t| t.division.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        if let Some(allowed) = allowed_conferences {
            for c in &conference_names {
                if !allowed.contains(&c.as_str()) {
                    return Err(InputError(format!("unknown conference: {c}")));
                }
            }
        }

        let mut conf_of = [0usize; MAX_TEAMS];
        let mut div_of = [0usize; MAX_TEAMS];
        let mut conf_teams = vec![ClubSet::EMPTY; conference_names.len()];
        let mut div_teams = vec![ClubSet::EMPTY; division_names.len()];
        let mut div_conf: HashMap<usize, usize> = HashMap::new();

        for (i, t) in input.teams.iter().enumerate() {
            let c = conference_names.binary_search(&t.conference).unwrap();
            let d = division_names.binary_search(&t.division).unwrap();
            if let Some(&prev_c) = div_conf.get(&d)
                && prev_c != c
            {
                return Err(InputError(format!(
                    "division {} spans more than one conference",
                    t.division
                )));
            }
            div_conf.insert(d, c);
            conf_of[i] = c;
            div_of[i] = d;
            conf_teams[c].insert(i);
            div_teams[d].insert(i);
        }

        let mut divs_of_conf = vec![Vec::new(); conference_names.len()];
        let mut sorted_divs: Vec<(usize, usize)> = div_conf.into_iter().collect();
        sorted_divs.sort_by_key(|&(d, _)| d);
        for (d, c) in sorted_divs {
            divs_of_conf[c].push(d);
        }

        let mut seen_games = HashSet::with_capacity(input.games.len());
        for g in &input.games {
            if g.id.is_empty() {
                return Err(InputError(
                    "every game needs a non-empty string id".to_string(),
                ));
            }
            if !seen_games.insert(&g.id) {
                return Err(InputError(format!("duplicate game id: {}", g.id)));
            }
        }

        let regular: Vec<_> = input
            .games
            .iter()
            .filter(|g| g.season_type == SeasonType::Regular && g.status != GameStatus::Canceled)
            .collect();

        let g_len = regular.len();
        let mut game_ids = Vec::with_capacity(g_len);
        let mut game_index = HashMap::with_capacity(g_len);
        let mut game_weeks = Vec::with_capacity(g_len);
        let mut game_starts = Vec::with_capacity(g_len);
        let mut home = Vec::with_capacity(g_len);
        let mut away = Vec::with_capacity(g_len);
        let mut division_game = Vec::with_capacity(g_len);
        let mut conference_game = Vec::with_capacity(g_len);
        let mut team_games = vec![Vec::new(); n];
        let mut scheduled_opp_mask = [0u64; MAX_TEAMS];
        let mut scheduled_games_count = [0u16; MAX_TEAMS];
        let mut scheduled_div_games_count = [0u16; MAX_TEAMS];
        let mut scheduled_conf_games_count = [0u16; MAX_TEAMS];
        let mut meetings = vec![0u32; n * n];

        for (i, g) in regular.into_iter().enumerate() {
            let Some(&h) = team_index.get(&g.home) else {
                return Err(InputError(format!(
                    "game {} references an unknown team",
                    g.id
                )));
            };
            let Some(&a) = team_index.get(&g.away) else {
                return Err(InputError(format!(
                    "game {} references an unknown team",
                    g.id
                )));
            };
            if h == a {
                return Err(InputError(format!(
                    "game {} has the same team on both sides",
                    g.id
                )));
            }
            // The seeding code counts the games between two clubs in a byte (`SeasonState::h2h_w` and the two
            // beside it), and a release build wraps such a counter without a word. With no more clubs than
            // `MAX_TEAMS` this also keeps a club's games, at most 63 times 255, within its sixteen-bit counters.
            let pair = h.min(a) * n + h.max(a);
            meetings[pair] += 1;
            if meetings[pair] > u32::from(u8::MAX) {
                return Err(InputError(format!(
                    "{} and {} meet more than {} times",
                    g.home,
                    g.away,
                    u8::MAX
                )));
            }
            let is_div = div_of[h] == div_of[a];
            let is_conf = conf_of[h] == conf_of[a];

            game_ids.push(g.id.clone());
            game_index.insert(g.id.clone(), i);
            game_weeks.push(g.week);
            game_starts.push(g.start.clone());
            home.push(h);
            away.push(a);
            division_game.push(is_div);
            conference_game.push(is_conf);
            team_games[h].push(i);
            team_games[a].push(i);

            scheduled_opp_mask[h] |= 1u64 << a;
            scheduled_opp_mask[a] |= 1u64 << h;
            scheduled_games_count[h] += 1;
            scheduled_games_count[a] += 1;
            if is_div {
                scheduled_div_games_count[h] += 1;
                scheduled_div_games_count[a] += 1;
            }
            if is_conf {
                scheduled_conf_games_count[h] += 1;
                scheduled_conf_games_count[a] += 1;
            }
        }

        Ok(Self {
            n,
            team_ids,
            team_index,
            conference_names,
            division_names,
            conf_of,
            div_of,
            conf_teams,
            div_teams,
            divs_of_conf,
            scheduled_opp_mask,
            scheduled_games_count,
            scheduled_div_games_count,
            scheduled_conf_games_count,
            game_ids,
            game_index,
            game_weeks,
            game_starts,
            home,
            away,
            division_game,
            conference_game,
            team_games,
        })
    }

    #[inline]
    pub fn opponent(&self, g: usize, team: usize) -> usize {
        let h = self.home[g];
        if h == team { self.away[g] } else { h }
    }
}

/// Mutable state of one season world with O(1) bitmask and aggregate updates.
#[derive(Debug, Clone)]
pub struct SeasonState {
    pub n: usize,
    pub result: Vec<Outcome>,
    pub home_score: Vec<i16>,
    pub away_score: Vec<i16>,

    pub w: [i16; MAX_TEAMS],
    pub l: [i16; MAX_TEAMS],
    pub t: [i16; MAX_TEAMS],
    pub dw: [i16; MAX_TEAMS],
    pub dl: [i16; MAX_TEAMS],
    pub dt: [i16; MAX_TEAMS],
    pub cw: [i16; MAX_TEAMS],
    pub cl: [i16; MAX_TEAMS],
    pub ct: [i16; MAX_TEAMS],

    /// h2h_w[a * MAX_TEAMS + b]: wins of `a` over `b`.
    pub h2h_w: Vec<u8>,
    /// h2h_t[a * MAX_TEAMS + b]: ties between `a` and `b` (symmetric).
    pub h2h_t: Vec<u8>,
    /// played_opp_count[a * MAX_TEAMS + b]: played games between `a` and `b` (symmetric).
    pub played_opp_count: Vec<u8>,
    /// Bitmask of opponents played at least once so far.
    pub played_opp_mask: [u64; MAX_TEAMS],
    /// Bitmask of opponents defeated at least once so far.
    pub beaten_mask: [u64; MAX_TEAMS],

    pub pf: [i32; MAX_TEAMS],
    pub pa: [i32; MAX_TEAMS],
    /// Count of applied games without real scores (simulated / projected).
    pub unscored: u32,
}

impl SeasonState {
    pub fn new(idx: &SeasonIndex) -> Self {
        let g = idx.game_ids.len();
        Self {
            n: idx.n,
            result: vec![Outcome::Unplayed; g],
            home_score: vec![-1; g],
            away_score: vec![-1; g],
            w: [0; MAX_TEAMS],
            l: [0; MAX_TEAMS],
            t: [0; MAX_TEAMS],
            dw: [0; MAX_TEAMS],
            dl: [0; MAX_TEAMS],
            dt: [0; MAX_TEAMS],
            cw: [0; MAX_TEAMS],
            cl: [0; MAX_TEAMS],
            ct: [0; MAX_TEAMS],
            h2h_w: vec![0; MAX_TEAMS * MAX_TEAMS],
            h2h_t: vec![0; MAX_TEAMS * MAX_TEAMS],
            played_opp_count: vec![0; MAX_TEAMS * MAX_TEAMS],
            played_opp_mask: [0; MAX_TEAMS],
            beaten_mask: [0; MAX_TEAMS],
            pf: [0; MAX_TEAMS],
            pa: [0; MAX_TEAMS],
            unscored: 0,
        }
    }

    pub fn copy_from(&mut self, other: &Self) {
        self.n = other.n;
        self.result.copy_from_slice(&other.result);
        self.home_score.copy_from_slice(&other.home_score);
        self.away_score.copy_from_slice(&other.away_score);
        self.w = other.w;
        self.l = other.l;
        self.t = other.t;
        self.dw = other.dw;
        self.dl = other.dl;
        self.dt = other.dt;
        self.cw = other.cw;
        self.cl = other.cl;
        self.ct = other.ct;
        self.h2h_w.copy_from_slice(&other.h2h_w);
        self.h2h_t.copy_from_slice(&other.h2h_t);
        self.played_opp_count.copy_from_slice(&other.played_opp_count);
        self.played_opp_mask = other.played_opp_mask;
        self.beaten_mask = other.beaten_mask;
        self.pf = other.pf;
        self.pa = other.pa;
        self.unscored = other.unscored;
    }

    #[inline]
    pub fn apply(&mut self, idx: &SeasonIndex, g: usize, outcome: Outcome, scores: Option<(i16, i16)>) {
        debug_assert_eq!(self.result[g], Outcome::Unplayed);
        debug_assert_ne!(outcome, Outcome::Unplayed);

        let h = idx.home[g];
        let a = idx.away[g];
        let is_div = idx.division_game[g];
        let is_conf = idx.conference_game[g];
        let ha = h * MAX_TEAMS + a;
        let ah = a * MAX_TEAMS + h;

        self.result[g] = outcome;
        if self.played_opp_count[ha] == 0 {
            self.played_opp_mask[h] |= 1u64 << a;
            self.played_opp_mask[a] |= 1u64 << h;
        }
        self.played_opp_count[ha] += 1;
        self.played_opp_count[ah] += 1;

        match outcome {
            Outcome::HomeWin => {
                self.w[h] += 1;
                self.l[a] += 1;
                if self.h2h_w[ha] == 0 {
                    self.beaten_mask[h] |= 1u64 << a;
                }
                self.h2h_w[ha] += 1;
                if is_div {
                    self.dw[h] += 1;
                    self.dl[a] += 1;
                }
                if is_conf {
                    self.cw[h] += 1;
                    self.cl[a] += 1;
                }
            }
            Outcome::AwayWin => {
                self.w[a] += 1;
                self.l[h] += 1;
                if self.h2h_w[ah] == 0 {
                    self.beaten_mask[a] |= 1u64 << h;
                }
                self.h2h_w[ah] += 1;
                if is_div {
                    self.dw[a] += 1;
                    self.dl[h] += 1;
                }
                if is_conf {
                    self.cw[a] += 1;
                    self.cl[h] += 1;
                }
            }
            Outcome::Tie => {
                self.t[h] += 1;
                self.t[a] += 1;
                self.h2h_t[ha] += 1;
                self.h2h_t[ah] += 1;
                if is_div {
                    self.dt[h] += 1;
                    self.dt[a] += 1;
                }
                if is_conf {
                    self.ct[h] += 1;
                    self.ct[a] += 1;
                }
            }
            Outcome::Unplayed => unreachable!(),
        }

        if let Some((hs, as_)) = scores {
            self.home_score[g] = hs;
            self.away_score[g] = as_;
            self.pf[h] += i32::from(hs);
            self.pa[h] += i32::from(as_);
            self.pf[a] += i32::from(as_);
            self.pa[a] += i32::from(hs);
        } else {
            self.unscored += 1;
        }
    }

    #[inline]
    pub fn unapply(&mut self, idx: &SeasonIndex, g: usize) {
        let outcome = self.result[g];
        debug_assert_ne!(outcome, Outcome::Unplayed);
        debug_assert!(self.home_score[g] < 0, "cannot unapply scored final game");

        let h = idx.home[g];
        let a = idx.away[g];
        let is_div = idx.division_game[g];
        let is_conf = idx.conference_game[g];
        let ha = h * MAX_TEAMS + a;
        let ah = a * MAX_TEAMS + h;

        self.played_opp_count[ha] -= 1;
        self.played_opp_count[ah] -= 1;
        if self.played_opp_count[ha] == 0 {
            self.played_opp_mask[h] &= !(1u64 << a);
            self.played_opp_mask[a] &= !(1u64 << h);
        }

        match outcome {
            Outcome::HomeWin => {
                self.w[h] -= 1;
                self.l[a] -= 1;
                self.h2h_w[ha] -= 1;
                if self.h2h_w[ha] == 0 {
                    self.beaten_mask[h] &= !(1u64 << a);
                }
                if is_div {
                    self.dw[h] -= 1;
                    self.dl[a] -= 1;
                }
                if is_conf {
                    self.cw[h] -= 1;
                    self.cl[a] -= 1;
                }
            }
            Outcome::AwayWin => {
                self.w[a] -= 1;
                self.l[h] -= 1;
                self.h2h_w[ah] -= 1;
                if self.h2h_w[ah] == 0 {
                    self.beaten_mask[a] &= !(1u64 << h);
                }
                if is_div {
                    self.dw[a] -= 1;
                    self.dl[h] -= 1;
                }
                if is_conf {
                    self.cw[a] -= 1;
                    self.cl[h] -= 1;
                }
            }
            Outcome::Tie => {
                self.t[h] -= 1;
                self.t[a] -= 1;
                self.h2h_t[ha] -= 1;
                self.h2h_t[ah] -= 1;
                if is_div {
                    self.dt[h] -= 1;
                    self.dt[a] -= 1;
                }
                if is_conf {
                    self.ct[h] -= 1;
                    self.ct[a] -= 1;
                }
            }
            Outcome::Unplayed => unreachable!(),
        }

        self.result[g] = Outcome::Unplayed;
        self.unscored -= 1;
    }

    #[inline]
    pub const fn scores_complete(&self) -> bool {
        self.unscored == 0
    }

    /// Winning percentage numerator: 2W + T.
    #[inline]
    pub const fn pct_num(&self, team: usize) -> i64 {
        2 * (self.w[team] as i64) + (self.t[team] as i64)
    }

    /// Winning percentage denominator: 2(W + L + T).
    #[inline]
    pub const fn pct_den(&self, team: usize) -> i64 {
        2 * ((self.w[team] + self.l[team] + self.t[team]) as i64)
    }

    #[inline]
    pub fn game_net(&self, idx: &SeasonIndex, g: usize, team: usize) -> Option<i32> {
        let hs = self.home_score[g];
        if hs < 0 {
            return None;
        }
        let as_ = self.away_score[g];
        let diff = i32::from(hs) - i32::from(as_);
        Some(if idx.home[g] == team { diff } else { -diff })
    }
}

pub fn parse_rfc3339_millis(s: &str) -> Result<i64, InputError> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.timestamp_millis())
        .map_err(|_| InputError(format!("bad timestamp: {s}")))
}

pub fn prepare_season(
    input: &StandingsInput,
    allowed_conferences: Option<&[&str]>,
) -> Result<(SeasonIndex, SeasonState), InputError> {
    let idx = SeasonIndex::build(input, allowed_conferences)?;
    let mut baseline = SeasonState::new(&idx);

    let cutoff = match &input.as_of {
        Some(s) => Some(parse_rfc3339_millis(s)?),
        None => None,
    };

    for g in &input.games {
        if g.season_type != SeasonType::Regular || g.status != GameStatus::Final {
            continue;
        }
        if let Some(cut) = cutoff {
            let Some(start) = &g.start else {
                return Err(InputError(format!(
                    "game {} has no start time but as_of was given",
                    g.id
                )));
            };
            if parse_rfc3339_millis(start)? >= cut {
                continue;
            }
        }
        let (Some(hs), Some(as_)) = (g.home_score, g.away_score) else {
            return Err(InputError(format!(
                "final game {} needs non-negative integer scores",
                g.id
            )));
        };
        if hs < 0 || as_ < 0 || hs > i32::from(i16::MAX) || as_ > i32::from(i16::MAX) {
            return Err(InputError(format!(
                "final game {} needs non-negative integer scores",
                g.id
            )));
        }
        let gi = idx.game_index[&g.id];
        baseline.apply(&idx, gi, Outcome::from_scores(hs, as_), Some((hs as i16, as_ as i16)));
    }

    Ok((idx, baseline))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{GameInput, GameStatus, SeasonType, StandingsInput, TeamInput};

    /// Two clubs can meet as often as the seeding code can count, and a season in which they meet once more is
    /// refused, whichever of the two is at home.
    #[test]
    fn a_season_with_more_meetings_than_can_be_counted_is_refused() {
        let team = |id: &str| TeamInput { id: id.to_string(), name: None, conference: "C".to_string(), division: "D".to_string() };
        let season = |meetings: usize| StandingsInput {
            schema: None,
            league: "nfl".to_string(),
            season: 2026,
            as_of: None,
            teams: vec![team("a"), team("b"), team("c")],
            games: (0..meetings)
                .map(|i| {
                    let (home, away) = if i % 2 == 0 { ("a", "b") } else { ("b", "a") };
                    GameInput {
                        id: format!("g{i}"),
                        week: Some(1),
                        start: None,
                        season_type: SeasonType::Regular,
                        home: home.to_string(),
                        away: away.to_string(),
                        neutral: None,
                        status: GameStatus::Final,
                        home_score: Some(3),
                        away_score: Some(0),
                    }
                })
                .collect(),
        };
        let (_, state) = prepare_season(&season(255), None).unwrap();
        assert_eq!((state.w[0], state.w[1], state.played_opp_count[1]), (128, 127, 255));
        let refused = prepare_season(&season(256), None).unwrap_err();
        assert!(refused.0.contains("meet more than 255 times"), "{}", refused.0);
    }
}
