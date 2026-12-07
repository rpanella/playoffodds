//! Compares an engine's lists and statuses for a week with the expected data in `data/weeks/<week>.expected.json.gz`.
//!
//! The expected lists come from the TypeScript engine. Lists are compared as sets of results, not way by way: two
//! engines may print the same set differently. A reference list that TypeScript did not finish must lie inside the
//! engine's list; where the prototype of the rebuild finished such a list, that list is kept too (`other`), marked as
//! having no independent source.

use serde_json::Value;
use standings_clinch::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};

use crate::{Season, data_dir, read_text};

pub type Cube = Vec<u8>;

pub struct ExpectedList {
    pub key: String,
    pub complete: bool,
    pub ways: Vec<Cube>,
    /// A complete list from another source, for a list the reference did not finish.
    pub other: Option<Vec<Cube>>,
}

pub struct ExpectedStatus {
    pub key: String,
    pub status: String,
    /// None where the reference ran out of time.
    pub controls_destiny: Option<bool>,
}

pub struct Expected {
    pub lists: Vec<ExpectedList>,
    pub statuses: Vec<ExpectedStatus>,
}

#[derive(Default)]
pub struct ListReport {
    pub lists: usize,
    /// Complete in both, and the same set of results.
    pub equal: usize,
    /// The engine did not finish a list the reference has; what it found lies inside it.
    pub engine_partial: usize,
    /// The engine finished a list the reference did not; the reference lies inside it.
    pub reference_partial: usize,
    /// Neither finished.
    pub both_partial: usize,
    pub statuses: usize,
    /// "Controls its own destiny" answers the reference has and the engine gave no answer for.
    pub destiny_unanswered: usize,
    pub mismatches: Vec<String>,
}

impl ListReport {
    pub fn failed(&self) -> bool {
        !self.mismatches.is_empty()
    }
}

fn position(season: &Season, id: &str) -> Result<usize, String> {
    let g = season.idx.game_index.get(id).ok_or_else(|| format!("unknown game {id}"))?;
    season.week.iter().position(|wg| wg == g).ok_or_else(|| format!("game {id} is not one of this week's"))
}

/// A way written as `game=ht,game=a`: for each game named, the results allowed (home, away, tie).
fn parse_way(season: &Season, text: &str) -> Result<Cube, String> {
    let mut cube = vec![MASK_ANY; season.week.len()];
    for part in text.split(',').filter(|p| !p.is_empty()) {
        let (id, letters) = part.split_once('=').ok_or_else(|| format!("{part} is not game=results"))?;
        let mut m = 0;
        for l in letters.chars() {
            m |= match l {
                'h' => MASK_HOME,
                'a' => MASK_AWAY,
                't' => MASK_TIE,
                other => return Err(format!("unknown result {other} for game {id}")),
            };
        }
        if m == 0 {
            return Err(format!("no result for game {id}"));
        }
        cube[position(season, id)?] &= m;
    }
    Ok(cube)
}

pub fn load_expected(season: &Season) -> Result<Expected, String> {
    let path = data_dir().join("weeks").join(format!("{}.expected.json.gz", season.name));
    let doc: Value = serde_json::from_str(&read_text(&path)?).map_err(|e| format!("{}: {e}", path.display()))?;
    let ways = |v: &Value| -> Result<Vec<Cube>, String> {
        v.as_array().ok_or("ways are not a list")?.iter().map(|w| parse_way(season, w.as_str().unwrap_or(""))).collect()
    };
    let mut lists = Vec::new();
    for l in doc["lists"].as_array().ok_or("no lists in the expected data")? {
        lists.push(ExpectedList {
            key: l["key"].as_str().ok_or("a list without a key")?.to_string(),
            complete: l["complete"].as_bool().ok_or("a list without a complete flag")?,
            ways: ways(&l["ways"])?,
            other: if l["other"].is_null() { None } else { Some(ways(&l["other"])?) },
        });
    }
    let mut statuses = Vec::new();
    for s in doc["statuses"].as_array().ok_or("no statuses in the expected data")? {
        statuses.push(ExpectedStatus {
            key: s["key"].as_str().ok_or("a status without a key")?.to_string(),
            status: s["status"].as_str().ok_or("a status without a value")?.to_string(),
            controls_destiny: s["controls_destiny"].as_bool(),
        });
    }
    Ok(Expected { lists, statuses })
}

fn mask_of_results(v: &Value) -> Result<u8, String> {
    let mut m = 0;
    for r in v.as_array().ok_or("a condition without results")? {
        m |= match r.as_str() {
            Some("home") => MASK_HOME,
            Some("away") => MASK_AWAY,
            Some("tie") => MASK_TIE,
            other => return Err(format!("unknown result {other:?}")),
        };
    }
    Ok(m)
}

/// The plain ways an engine's way stands for. An "at least k of n" condition (the engine before the rebuild writes
/// them) is spelled out as every combination of its games that reaches the count.
fn way_cubes(season: &Season, way: &Value) -> Result<Vec<Cube>, String> {
    let mut cubes = vec![vec![MASK_ANY; season.week.len()]];
    for c in way.as_array().ok_or("a way that is not a list of conditions")? {
        if c.get("kind").and_then(Value::as_str) == Some("at_least") {
            let need = c["min_half_wins"].as_i64().ok_or("an at-least condition without a count")?;
            let mut games = Vec::new();
            for g in c["games"].as_array().ok_or("an at-least condition without games")? {
                games.push((position(season, g["game"].as_str().unwrap_or(""))?, mask_of_results(&g["results"])?));
            }
            let mut next = Vec::new();
            for base in &cubes {
                spell_out(base, &games, 0, 0, need, &mut next);
            }
            cubes = next;
        } else {
            let v = position(season, c["game"].as_str().unwrap_or(""))?;
            let m = mask_of_results(&c["results"])?;
            for cube in &mut cubes {
                cube[v] &= m;
            }
            cubes.retain(|cube| cube[v] != 0);
        }
    }
    Ok(cubes)
}

/// Every setting of `games[i..]` (won: 2 half-wins, tied: 1, lost: 0) that brings `half` up to `need`.
fn spell_out(cube: &Cube, games: &[(usize, u8)], i: usize, half: i64, need: i64, out: &mut Vec<Cube>) {
    if i == games.len() {
        if half >= need {
            out.push(cube.clone());
        }
        return;
    }
    let (v, win) = games[i];
    let loss = (MASK_HOME | MASK_AWAY) & !win;
    for (m, h) in [(win, 2), (MASK_TIE, 1), (loss, 0)] {
        if (cube[v] & m) != 0 {
            let mut next = cube.clone();
            next[v] &= m;
            spell_out(&next, games, i + 1, half + h, need, out);
        }
    }
}

/// Whether every result set of `cube` lies in some way of `cover`. Exact, by splitting on a game where the first
/// overlapping way is narrower.
pub fn inside(cube: &[u8], cover: &[&Cube]) -> bool {
    let meeting: Vec<&Cube> = cover.iter().copied().filter(|x| x.iter().zip(cube).all(|(a, b)| (a & b) != 0)).collect();
    if meeting.is_empty() {
        return false;
    }
    if meeting.iter().any(|x| x.iter().zip(cube).all(|(a, b)| (b & !a) == 0)) {
        return true;
    }
    let x = meeting[0];
    let v = (0..cube.len()).find(|&v| (cube[v] & !x[v]) != 0).expect("a way that does not contain the cube is narrower somewhere");
    for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
        if (cube[v] & bit) != 0 {
            let mut part = cube.to_vec();
            part[v] = bit;
            if !inside(&part, &meeting) {
                return false;
            }
        }
    }
    true
}

/// Whether every way of `a` lies inside the ways of `b`.
pub fn all_inside(a: &[Cube], b: &[Cube]) -> bool {
    let cover: Vec<&Cube> = b.iter().collect();
    a.iter().all(|c| inside(c, &cover))
}

pub fn compare_lists(season: &Season, expected: &Expected, output: &Value, report: &mut ListReport) -> Result<(), String> {
    let mut engine: Vec<(String, bool, Vec<Cube>)> = Vec::new();
    for sc in output["scenarios"].as_array().ok_or("the output has no scenarios")? {
        let key = format!(
            "{} {} {}",
            sc["team"].as_str().unwrap_or("?"),
            sc["target"].as_str().unwrap_or("?"),
            sc["outcome"].as_str().unwrap_or("?")
        );
        let mut cubes = Vec::new();
        for way in sc["alternatives"].as_array().ok_or("a list without ways")? {
            cubes.extend(way_cubes(season, way)?);
        }
        engine.push((key, sc["complete"].as_bool().ok_or("a list without a complete flag")?, cubes));
    }
    for e in &expected.lists {
        if !engine.iter().any(|(k, _, _)| *k == e.key) {
            report.mismatches.push(format!("{} {}: the engine has no such list", season.name, e.key));
        }
    }
    for (key, complete, ways) in &engine {
        report.lists += 1;
        let Some(e) = expected.lists.iter().find(|e| e.key == *key) else {
            report.mismatches.push(format!("{} {key}: a list the reference does not have", season.name));
            continue;
        };
        let mut wrong = |what: &str| report.mismatches.push(format!("{} {key}: {what}", season.name));
        match (e.complete, *complete) {
            (true, true) => {
                if all_inside(ways, &e.ways) && all_inside(&e.ways, ways) {
                    report.equal += 1;
                } else {
                    wrong("complete in both, but not the same results");
                }
            }
            (true, false) => {
                if all_inside(ways, &e.ways) {
                    report.engine_partial += 1;
                } else {
                    wrong("the engine's unfinished list has a way outside the reference");
                }
            }
            (false, true) => {
                if !all_inside(&e.ways, ways) {
                    wrong("the engine's complete list misses a way of the unfinished reference");
                } else if e.other.as_ref().is_some_and(|o| !(all_inside(ways, o) && all_inside(o, ways))) {
                    wrong("complete, but not the results of the other complete list on record");
                } else {
                    report.reference_partial += 1;
                }
            }
            (false, false) => {
                if e.other.as_ref().is_some_and(|o| !all_inside(ways, o)) {
                    wrong("the engine's unfinished list has a way outside the complete list on record");
                } else {
                    report.both_partial += 1;
                }
            }
        }
    }
    Ok(())
}

pub fn compare_statuses(season: &Season, expected: &Expected, output: &Value, report: &mut ListReport) -> Result<(), String> {
    let statuses = output["statuses"].as_array().ok_or("the output has no statuses")?;
    if statuses.len() != expected.statuses.len() {
        report.mismatches.push(format!("{}: {} statuses, the reference has {}", season.name, statuses.len(), expected.statuses.len()));
    }
    for s in statuses {
        let key = format!("{} {}", s["team"].as_str().unwrap_or("?"), s["target"].as_str().unwrap_or("?"));
        report.statuses += 1;
        let Some(e) = expected.statuses.iter().find(|e| e.key == key) else {
            report.mismatches.push(format!("{} {key}: a status the reference does not have", season.name));
            continue;
        };
        let status = s["status"].as_str().unwrap_or("?");
        if status != e.status {
            report.mismatches.push(format!("{} {key}: {status}, the reference says {}", season.name, e.status));
            continue;
        }
        match (e.controls_destiny, s["controls_destiny"].as_bool()) {
            (Some(want), Some(got)) if want != got => {
                report.mismatches.push(format!("{} {key}: controls destiny {got}, the reference says {want}", season.name));
            }
            (Some(_), None) => report.destiny_unanswered += 1,
            _ => {}
        }
    }
    Ok(())
}
