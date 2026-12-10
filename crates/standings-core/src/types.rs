use serde::{Deserialize, Serialize};

pub const STANDINGS_VERSION: &str = "0.2.0-rust";
pub const MAX_TEAMS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Outcome {
    Unplayed = 0,
    HomeWin = 1,
    AwayWin = 2,
    Tie = 3,
}

impl Outcome {
    #[inline]
    pub fn from_scores(home_score: i32, away_score: i32) -> Self {
        if home_score > away_score {
            Self::HomeWin
        } else if home_score < away_score {
            Self::AwayWin
        } else {
            Self::Tie
        }
    }

    #[inline]
    pub fn from_home_points(pts: u8) -> Self {
        match pts {
            2 => Self::HomeWin,
            1 => Self::Tie,
            0 => Self::AwayWin,
            _ => panic!("invalid home points {pts}"),
        }
    }

    #[inline]
    pub fn home_points(self) -> i32 {
        match self {
            Self::HomeWin => 2,
            Self::Tie => 1,
            Self::AwayWin => 0,
            Self::Unplayed => panic!("unplayed game has no points"),
        }
    }
}

/// Stack-allocated bitset of up to 64 teams, iterating in ascending team-index order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ClubSet(pub u64);

impl ClubSet {
    pub const EMPTY: Self = Self(0);

    #[inline]
    pub const fn singleton(team: usize) -> Self {
        Self(1u64 << team)
    }

    #[inline]
    pub fn from_slice(teams: &[usize]) -> Self {
        let mut m = 0u64;
        for &t in teams {
            debug_assert!(t < MAX_TEAMS);
            m |= 1u64 << t;
        }
        Self(m)
    }

    #[inline]
    pub const fn insert(&mut self, team: usize) {
        self.0 |= 1u64 << team;
    }

    #[inline]
    pub const fn remove(&mut self, team: usize) {
        self.0 &= !(1u64 << team);
    }

    #[inline]
    pub const fn contains(self, team: usize) -> bool {
        (self.0 & (1u64 << team)) != 0
    }

    #[inline]
    pub const fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn first(self) -> Option<usize> {
        if self.0 == 0 {
            None
        } else {
            Some(self.0.trailing_zeros() as usize)
        }
    }

    #[inline]
    pub const fn iter(self) -> ClubIter {
        ClubIter(self.0)
    }
}

pub struct ClubIter(u64);

impl Iterator for ClubIter {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.0 == 0 {
            None
        } else {
            let t = self.0.trailing_zeros() as usize;
            self.0 &= self.0 - 1;
            Some(t)
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.0.count_ones() as usize;
        (n, Some(n))
    }
}

impl ExactSizeIterator for ClubIter {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameStatus {
    Final,
    Scheduled,
    Canceled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeasonType {
    Regular,
    Postseason,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamInput {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub conference: String,
    pub division: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameInput {
    pub id: String,
    #[serde(default)]
    pub week: Option<i32>,
    #[serde(default)]
    pub start: Option<String>,
    pub season_type: SeasonType,
    pub home: String,
    pub away: String,
    #[serde(default)]
    pub neutral: Option<bool>,
    pub status: GameStatus,
    #[serde(default)]
    pub home_score: Option<i32>,
    #[serde(default)]
    pub away_score: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StandingsInput {
    #[serde(default)]
    pub schema: Option<String>,
    pub league: String,
    pub season: i32,
    #[serde(default)]
    pub as_of: Option<String>,
    pub teams: Vec<TeamInput>,
    pub games: Vec<GameInput>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TieReason {
    CoinToss,
    NoScores,
    NoTouchdowns,
    OpenGames,
}

impl TieReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CoinToss => "coin_toss",
            Self::NoScores => "no_scores",
            Self::NoTouchdowns => "no_touchdowns",
            Self::OpenGames => "open_games",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TieKind {
    DivisionTitle,
    DivisionOrder,
    Seeding,
    WildCard,
    ConferenceOrder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedTie {
    pub context: String,
    pub clubs: Vec<String>,
    pub reason: TieReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEntry {
    pub context: String,
    pub clubs: Vec<String>,
    pub step: String,
    pub survivors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordWLT {
    pub w: i32,
    pub l: i32,
    pub t: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamStanding {
    pub id: String,
    pub conference: String,
    pub division: String,
    pub record: RecordWLT,
    pub pct: f64,
    pub division_record: RecordWLT,
    pub conference_record: RecordWLT,
    pub points_for: i32,
    pub points_against: i32,
    pub division_rank: usize,
    pub conference_rank: usize,
    pub division_winner: bool,
    pub seed: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandingsOutput {
    pub schema: String,
    pub engine_version: String,
    pub rules_id: String,
    pub league: String,
    pub season: i32,
    pub as_of: Option<String>,
    pub teams: Vec<TeamStanding>,
    pub seeds: std::collections::BTreeMap<String, Vec<String>>,
    pub unresolved: Vec<UnresolvedTie>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<Vec<TraceEntry>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClinchTarget {
    Playoffs,
    Division,
    TopSeed,
}
