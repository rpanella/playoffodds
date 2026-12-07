use crate::season::{SeasonIndex, SeasonState};
use crate::types::{ClubSet, MAX_TEAMS, TieReason};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepNeeds {
    Scores,
    Touchdowns,
    Coin,
}

impl StepNeeds {
    pub const fn reason(self) -> TieReason {
        match self {
            Self::Scores => TieReason::NoScores,
            Self::Touchdowns => TieReason::NoTouchdowns,
            Self::Coin => TieReason::CoinToss,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepId {
    HeadToHead,
    HeadToHeadSweep,
    DivisionRecord,
    ConferenceRecord,
    CommonGames { minimum: u16 },
    StrengthOfVictory,
    StrengthOfSchedule,
    CombinedRankingConference,
    CombinedRankingAll,
    NetPointsCommon,
    NetPointsConference,
    NetPointsAll,
    NetTouchdowns,
    CoinToss,
}

impl StepId {
    pub fn id_str(self) -> &'static str {
        match self {
            Self::HeadToHead => "head_to_head",
            Self::HeadToHeadSweep => "head_to_head_sweep",
            Self::DivisionRecord => "division_record",
            Self::ConferenceRecord => "conference_record",
            Self::CommonGames { minimum: 0 } => "common_games",
            Self::CommonGames { minimum: 4 } => "common_games_min_4",
            Self::CommonGames { .. } => "common_games_min",
            Self::StrengthOfVictory => "strength_of_victory",
            Self::StrengthOfSchedule => "strength_of_schedule",
            Self::CombinedRankingConference => "combined_ranking_conference",
            Self::CombinedRankingAll => "combined_ranking_all",
            Self::NetPointsCommon => "net_points_common",
            Self::NetPointsConference => "net_points_conference",
            Self::NetPointsAll => "net_points_all",
            Self::NetTouchdowns => "net_touchdowns",
            Self::CoinToss => "coin_toss",
        }
    }

    pub const fn needs(self) -> Option<StepNeeds> {
        match self {
            Self::CombinedRankingConference
            | Self::CombinedRankingAll
            | Self::NetPointsCommon
            | Self::NetPointsConference
            | Self::NetPointsAll => Some(StepNeeds::Scores),
            Self::NetTouchdowns => Some(StepNeeds::Touchdowns),
            Self::CoinToss => Some(StepNeeds::Coin),
            _ => None,
        }
    }

    /// Evaluates one deterministic tiebreak step on `clubs`, returning the surviving subset.
    /// Zero heap allocations.
    pub fn apply(self, clubs: ClubSet, idx: &SeasonIndex, s: &SeasonState) -> ClubSet {
        match self {
            Self::HeadToHead => apply_head_to_head(clubs, s),
            Self::HeadToHeadSweep => apply_head_to_head_sweep(clubs, s),
            Self::DivisionRecord => apply_division_record(clubs, s),
            Self::ConferenceRecord => apply_conference_record(clubs, s),
            Self::CommonGames { minimum } => apply_common_games(clubs, minimum, s),
            Self::StrengthOfVictory => apply_sov(clubs, s),
            Self::StrengthOfSchedule => apply_sos(clubs, s),
            Self::CombinedRankingConference => {
                let first = clubs.first().unwrap();
                let pool = idx.conf_teams[idx.conf_of[first]];
                apply_combined_ranking(clubs, pool, s)
            }
            Self::CombinedRankingAll => {
                let all = if idx.n == 64 { !0u64 } else { (1u64 << idx.n) - 1 };
                apply_combined_ranking(clubs, ClubSet(all), s)
            }
            Self::NetPointsCommon => apply_net_points_common(clubs, idx, s),
            Self::NetPointsConference => apply_net_points_conference(clubs, idx, s),
            Self::NetPointsAll => apply_net_points_all(clubs, s),
            Self::NetTouchdowns | Self::CoinToss => clubs,
        }
    }
}

#[inline]
fn best_ratio(clubs: ClubSet, num: &[i64; MAX_TEAMS], den: &[i64; MAX_TEAMS]) -> ClubSet {
    for c in clubs.iter() {
        if den[c] == 0 {
            return clubs;
        }
    }
    let mut best = clubs.first().unwrap();
    for c in clubs.iter().skip(1) {
        if i128::from(num[c]) * i128::from(den[best]) > i128::from(num[best]) * i128::from(den[c]) {
            best = c;
        }
    }
    let mut out = ClubSet::EMPTY;
    let bn = i128::from(num[best]);
    let bd = i128::from(den[best]);
    for c in clubs.iter() {
        if i128::from(num[c]) * bd == bn * i128::from(den[c]) {
            out.insert(c);
        }
    }
    out
}

#[inline]
fn best_value(clubs: ClubSet, val: &[i64; MAX_TEAMS], higher_is_better: bool) -> ClubSet {
    let first = clubs.first().unwrap();
    let mut target = val[first];
    for c in clubs.iter().skip(1) {
        if higher_is_better {
            if val[c] > target {
                target = val[c];
            }
        } else if val[c] < target {
            target = val[c];
        }
    }
    let mut out = ClubSet::EMPTY;
    for c in clubs.iter() {
        if val[c] == target {
            out.insert(c);
        }
    }
    out
}

#[inline]
pub fn common_opponents_played(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let mut common = !0u64;
    for c in clubs.iter() {
        common &= s.played_opp_mask[c];
    }
    ClubSet(common)
}

fn apply_head_to_head(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let mut num = [0i64; MAX_TEAMS];
    let mut den = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        let mut w = 0i64;
        let mut l = 0i64;
        let mut t = 0i64;
        for o in clubs.iter() {
            if o == c {
                continue;
            }
            w += i64::from(s.h2h_w[c * MAX_TEAMS + o]);
            l += i64::from(s.h2h_w[o * MAX_TEAMS + c]);
            t += i64::from(s.h2h_t[c * MAX_TEAMS + o]);
        }
        num[c] = 2 * w + t;
        den[c] = 2 * (w + l + t);
    }
    best_ratio(clubs, &num, &den)
}

fn apply_head_to_head_sweep(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let swept_by = |c: usize, o: usize| -> bool {
        let co = c * MAX_TEAMS + o;
        let oc = o * MAX_TEAMS + c;
        s.h2h_w[co] > 0 && s.h2h_w[oc] == 0 && s.h2h_t[co] == 0
    };

    let mut sweepers = ClubSet::EMPTY;
    for c in clubs.iter() {
        if clubs.iter().all(|o| o == c || swept_by(c, o)) {
            sweepers.insert(c);
        }
    }
    if sweepers.len() == 1 {
        return sweepers;
    }

    let mut swept = ClubSet::EMPTY;
    for c in clubs.iter() {
        if clubs.iter().all(|o| o == c || swept_by(o, c)) {
            swept.insert(c);
        }
    }
    if swept.is_empty() || swept.len() == clubs.len() {
        return clubs;
    }
    ClubSet(clubs.0 & !swept.0)
}

fn apply_division_record(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let mut num = [0i64; MAX_TEAMS];
    let mut den = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        num[c] = 2 * i64::from(s.dw[c]) + i64::from(s.dt[c]);
        den[c] = 2 * i64::from(s.dw[c] + s.dl[c] + s.dt[c]);
    }
    best_ratio(clubs, &num, &den)
}

fn apply_conference_record(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let mut num = [0i64; MAX_TEAMS];
    let mut den = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        num[c] = 2 * i64::from(s.cw[c]) + i64::from(s.ct[c]);
        den[c] = 2 * i64::from(s.cw[c] + s.cl[c] + s.ct[c]);
    }
    best_ratio(clubs, &num, &den)
}

fn apply_common_games(clubs: ClubSet, minimum: u16, s: &SeasonState) -> ClubSet {
    let common = common_opponents_played(clubs, s);
    let mut num = [0i64; MAX_TEAMS];
    let mut den = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        let mut w = 0i64;
        let mut l = 0i64;
        let mut t = 0i64;
        for o in common.iter() {
            w += i64::from(s.h2h_w[c * MAX_TEAMS + o]);
            l += i64::from(s.h2h_w[o * MAX_TEAMS + c]);
            t += i64::from(s.h2h_t[c * MAX_TEAMS + o]);
        }
        let games = w + l + t;
        if games < i64::from(minimum) {
            return clubs;
        }
        num[c] = 2 * w + t;
        den[c] = 2 * games;
    }
    best_ratio(clubs, &num, &den)
}

fn apply_sov(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let mut num = [0i64; MAX_TEAMS];
    let mut den = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        let mut a = 0i64;
        let mut b = 0i64;
        for o in ClubSet(s.beaten_mask[c]).iter() {
            let wins = i64::from(s.h2h_w[c * MAX_TEAMS + o]);
            a += wins * s.pct_num(o);
            b += wins * s.pct_den(o);
        }
        num[c] = a;
        den[c] = if b == 0 { 1 } else { b };
    }
    best_ratio(clubs, &num, &den)
}

fn apply_sos(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let mut num = [0i64; MAX_TEAMS];
    let mut den = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        let mut a = 0i64;
        let mut b = 0i64;
        for o in ClubSet(s.played_opp_mask[c]).iter() {
            let games = i64::from(s.played_opp_count[c * MAX_TEAMS + o]);
            a += games * s.pct_num(o);
            b += games * s.pct_den(o);
        }
        num[c] = a;
        den[c] = b;
    }
    best_ratio(clubs, &num, &den)
}

fn apply_combined_ranking(clubs: ClubSet, pool: ClubSet, s: &SeasonState) -> ClubSet {
    let mut val = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        let mut scored_rank = 1i64;
        let mut allowed_rank = 1i64;
        let pfc = s.pf[c];
        let pac = s.pa[c];
        for o in pool.iter() {
            if s.pf[o] > pfc {
                scored_rank += 1;
            }
            if s.pa[o] < pac {
                allowed_rank += 1;
            }
        }
        val[c] = scored_rank + allowed_rank;
    }
    best_value(clubs, &val, false)
}

fn apply_net_points_common(clubs: ClubSet, idx: &SeasonIndex, s: &SeasonState) -> ClubSet {
    let common = common_opponents_played(clubs, s);
    let mut val = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        let mut net = 0i64;
        for &g in &idx.team_games[c] {
            if s.result[g] == crate::types::Outcome::Unplayed {
                continue;
            }
            if common.contains(idx.opponent(g, c)) {
                net += i64::from(s.game_net(idx, g, c).unwrap_or(0));
            }
        }
        val[c] = net;
    }
    best_value(clubs, &val, true)
}

fn apply_net_points_conference(clubs: ClubSet, idx: &SeasonIndex, s: &SeasonState) -> ClubSet {
    let mut val = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        let mut net = 0i64;
        for &g in &idx.team_games[c] {
            if s.result[g] == crate::types::Outcome::Unplayed || !idx.conference_game[g] {
                continue;
            }
            net += i64::from(s.game_net(idx, g, c).unwrap_or(0));
        }
        val[c] = net;
    }
    best_value(clubs, &val, true)
}

fn apply_net_points_all(clubs: ClubSet, s: &SeasonState) -> ClubSet {
    let mut val = [0i64; MAX_TEAMS];
    for c in clubs.iter() {
        val[c] = i64::from(s.pf[c] - s.pa[c]);
    }
    best_value(clubs, &val, true)
}
