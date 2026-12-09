//! Checks of the scenario engine that stand apart from it. Each one compares what the engine claims with the
//! seeding code of `standings-core`, which is the reference for what a finished season means.
//!
//! The data they run on is in `data/`: the 39 benchmark weeks (`weeks/`, seasons as they stood before a week) and
//! small seasons for ties that real weeks rarely produce (`seasons/`). More small seasons are made at random
//! (`random.rs`).

pub mod asks;
pub mod check;
pub mod regions;
pub mod lists;
pub mod random;
pub mod rows;

use std::io::Read;
use std::path::{Path, PathBuf};

use standings_clinch::implicants::{MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_clinch::scenarios::select_this_week;
use standings_core::{
    Outcome, RulesModule, SeasonIndex, SeasonState, StandingsInput, prepare_season, select_rules,
};

/// A season as it stands, with the games of the week the engine would list.
pub struct Season {
    pub name: String,
    pub rules: &'static RulesModule,
    pub idx: SeasonIndex,
    pub baseline: SeasonState,
    pub week: Vec<usize>,
    /// The digest of the input the season was read from (`input_digest`).
    pub digest: String,
}

impl Season {
    pub fn load(name: &str, path: &Path) -> Result<Self, String> {
        Self::from_input(name, &read_input(path)?)
    }

    pub fn from_input(name: &str, input: &StandingsInput) -> Result<Self, String> {
        let rules = select_rules(&input.league, input.season)?;
        let (idx, baseline) =
            prepare_season(input, Some(rules.conferences)).map_err(|e| format!("{name}: {}", e.0))?;
        let (_, week, _) = select_this_week(&idx, &baseline).map_err(|e| format!("{name}: {}", e.0))?;
        Ok(Self { name: name.to_string(), rules, idx, baseline, week, digest: standings_clinch::input_digest(input) })
    }

    /// Whether a scenarios output was made from this season's input, as the output itself says. A check of an
    /// output against another season would pass or fail by what that season makes of the ways, and say nothing
    /// of the run that wrote them.
    pub fn made(&self, output: &serde_json::Value) -> Result<(), String> {
        match output["input_digest"].as_str().filter(|digest| !digest.is_empty()) {
            None => Err(format!("{}: the output does not say which input it was made from", self.name)),
            Some(digest) if digest != self.digest => Err(format!("{}: the output was not made from this season's input", self.name)),
            Some(_) => Ok(()),
        }
    }

    pub fn open_games(&self) -> Vec<usize> {
        (0..self.idx.game_ids.len()).filter(|&g| self.baseline.result[g] == Outcome::Unplayed).collect()
    }
}

pub fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data")
}

/// The stems of the files in `data/<folder>` that end in `suffix`, sorted.
pub fn data_names(folder: &str, suffix: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(data_dir().join(folder))
        .map(|dir| {
            dir.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(suffix)).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The input file of a benchmark week (`2023w15`) or a small season by name, or the path itself.
pub fn input_path(name: &str) -> Result<PathBuf, String> {
    let week = data_dir().join("weeks").join(format!("{name}.input.json.gz"));
    let small = data_dir().join("seasons").join(format!("{name}.input.json"));
    if week.exists() {
        Ok(week)
    } else if small.exists() {
        Ok(small)
    } else if Path::new(name).exists() {
        Ok(PathBuf::from(name))
    } else {
        Err(format!("no week, small season or file named {name}"))
    }
}

/// The seed of a random small season named `random-<seed>`.
pub fn random_seed(name: &str) -> Option<u64> {
    name.strip_prefix("random-").and_then(|seed| seed.parse().ok())
}

/// The input of a benchmark week, a small season by name, a random small season, or an input file by path.
pub fn load_input(name: &str) -> Result<StandingsInput, String> {
    match random_seed(name) {
        Some(seed) => Ok(random::random_input(seed)),
        None => read_input(&input_path(name)?),
    }
}

/// A benchmark week, a small season by name, a random small season (`random-<seed>`), or an input file by path.
pub fn load_season(name: &str) -> Result<Season, String> {
    if let Some(seed) = random_seed(name) {
        return Season::from_input(name, &random::random_input(seed));
    }
    let path = input_path(name)?;
    let stem = Path::new(name).file_name().and_then(|n| n.to_str()).unwrap_or(name);
    Season::load(stem.split('.').next().unwrap_or(stem), &path)
}

/// Reads a JSON file, gunzipping one whose name ends in `.gz`.
pub fn read_text(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if path.extension().is_some_and(|e| e == "gz") {
        let mut text = String::new();
        flate2::read::GzDecoder::new(&bytes[..])
            .read_to_string(&mut text)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(text)
    } else {
        String::from_utf8(bytes).map_err(|e| format!("{}: {e}", path.display()))
    }
}

pub fn read_input(path: &Path) -> Result<StandingsInput, String> {
    serde_json::from_str(&read_text(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn mask_of(outcome: Outcome) -> u8 {
    match outcome {
        Outcome::HomeWin => MASK_HOME,
        Outcome::AwayWin => MASK_AWAY,
        Outcome::Tie => MASK_TIE,
        Outcome::Unplayed => 0,
    }
}

pub fn letter_of(outcome: Outcome) -> char {
    match outcome {
        Outcome::HomeWin => 'h',
        Outcome::AwayWin => 'a',
        Outcome::Tie => 't',
        Outcome::Unplayed => '?',
    }
}

/// A completion written as `game=h,game=a,game=t` (home, away, tie): a result for every game of the season, with
/// `Unplayed` for the games it does not name.
pub fn parse_results(idx: &SeasonIndex, text: &str) -> Result<Vec<Outcome>, String> {
    let mut results = vec![Outcome::Unplayed; idx.game_ids.len()];
    for part in text.split(',').filter(|p| !p.is_empty()) {
        let (id, r) = part.split_once('=').ok_or_else(|| format!("{part} is not game=result"))?;
        let g = *idx.game_index.get(id).ok_or_else(|| format!("unknown game {id}"))?;
        results[g] = match r {
            "h" => Outcome::HomeWin,
            "a" => Outcome::AwayWin,
            "t" => Outcome::Tie,
            other => return Err(format!("unknown result {other} for game {id}")),
        };
    }
    Ok(results)
}

/// A small fixed random generator, so every run of a check draws the same samples.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 11) % n
    }
}
