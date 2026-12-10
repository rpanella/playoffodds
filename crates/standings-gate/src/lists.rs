//! Compares an engine's lists and statuses for a week with the expected data in `data/weeks/<week>.expected.json.gz`.
//!
//! The expected lists come from the TypeScript engine. Lists are compared as sets of results, not way by way: two
//! engines may print the same set differently. A reference list that TypeScript did not finish must lie inside the
//! engine's list; where the prototype of the rebuild finished such a list, that list is kept too (`other`), marked as
//! having no independent source.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use serde_json::value::RawValue;
use standings_clinch::GameCondition;
use standings_clinch::earlier::results_to_mask;
use standings_clinch::implicants::{MASK_ANY, MASK_AWAY, MASK_HOME, MASK_TIE};
use standings_clinch::scenarios::wording_fits;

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

/// An output of the engine, read strictly: a JSON document in which no object has a field twice. The engine writes
/// none, and a reader that keeps the last of two would act on the one and never see the other: a fault that is
/// reported, and after it a second, empty list of faults.
pub fn strict_output(text: &str) -> Result<Value, String> {
    serde_json::from_str::<NoFieldTwice>(text).map(|doc| doc.0).map_err(|e| e.to_string())
}

struct NoFieldTwice(Value);

impl<'de> Deserialize<'de> for NoFieldTwice {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AnyValue;

        impl<'de> Visitor<'de> for AnyValue {
            type Value = Value;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(Value::Bool(v))
            }

            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(Value::from(v))
            }

            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(Value::from(v))
            }

            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(Value::from(v))
            }

            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(Value::String(v.to_string()))
            }

            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                let mut items = Vec::new();
                while let Some(NoFieldTwice(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Value::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
                let mut fields = serde_json::Map::new();
                while let Some(name) = map.next_key::<String>()? {
                    let NoFieldTwice(value) = map.next_value()?;
                    if fields.contains_key(&name) {
                        return Err(A::Error::custom(format!("the field `{name}` is written twice")));
                    }
                    fields.insert(name, value);
                }
                Ok(Value::Object(fields))
            }
        }

        deserializer.deserialize_any(AnyValue).map(NoFieldTwice)
    }
}

/// A way as this engine writes one: a list of plain conditions, each an object with none of the fields of the
/// other kinds (not even an empty one), for a game of the week that the way names once, with at least one result
/// and wording that says what the results say. Anything else is refused: a way that is read loosely can stand
/// for other results than it says, or for none.
pub fn plain_way(season: &Season, way: &Value) -> Result<Cube, String> {
    let mut cube = vec![MASK_ANY; season.week.len()];
    for c in way.as_array().ok_or("a way that is not a list of conditions")? {
        let fields = c.as_object().ok_or_else(|| format!("a condition that is not an object: {c}"))?;
        if ["kind", "min_half_wins", "games"].iter().any(|other_kind| fields.contains_key(*other_kind)) {
            return Err(format!("a condition that is not a plain one: {c}"));
        }
        let condition: GameCondition = serde_json::from_value(c.clone()).map_err(|e| format!("a condition that cannot be read ({e}): {c}"))?;
        if !wording_fits(&season.idx, &condition) {
            return Err(format!("a condition whose wording does not say what its results say: {c}"));
        }
        let v = position(season, &condition.game)?;
        if cube[v] != MASK_ANY {
            return Err(format!("a way that names game {} twice", condition.game));
        }
        cube[v] = results_to_mask(&condition.results);
        if cube[v] == 0 {
            return Err(format!("a condition without a result: {c}"));
        }
    }
    Ok(cube)
}

/// The faults an output reports on itself. A `faults` that is not a list of texts is an error: read loosely, it
/// would count as none.
pub fn faults_of(output: &Value) -> Result<Vec<String>, String> {
    match output.get("faults") {
        None => Ok(Vec::new()),
        Some(Value::Array(faults)) => {
            faults.iter().map(|fault| fault.as_str().map(str::to_string).ok_or_else(|| format!("a fault that is not a text: {fault}"))).collect()
        }
        Some(other) => Err(format!("`faults` is not a list: {other}")),
    }
}

/// What two runs of the engine on one input say of the lists, compared as written.
#[derive(Default)]
pub struct RepeatReport {
    pub lists: usize,
    /// Complete in both runs, and so compared byte for byte.
    pub compared: usize,
    /// Of those, the lists that are the same bytes.
    pub same: usize,
    /// Not finished by the first run only, by the second only, and by neither. What such a list holds depends on
    /// how far its run got; where the other run finished the list, its ways have to lie inside that list.
    pub first_stopped: usize,
    pub second_stopped: usize,
    pub both_stopped: usize,
    pub differences: Vec<String>,
}

impl RepeatReport {
    pub fn failed(&self) -> bool {
        !self.differences.is_empty()
    }
}

/// What a run that went on from a stopped run kept of it.
#[derive(Default)]
pub struct ResumeReport {
    /// The lists the stop found unfinished; of those, the lists that held a way by then; and of those, the lists
    /// that went on from what they held and were finished as the run that was never stopped finished them. Only
    /// the last show that a list goes on from what it held: a list without a way starts again, and a list that is
    /// not finished, or has no finished list to be held against, shows nothing yet.
    pub unfinished: usize,
    pub with_ways: usize,
    pub finished_from_ways: usize,
    pub differences: Vec<String>,
}

/// Holds the output of a run that went on against the output of the stopped run it started from, each as the text
/// the engine printed. A list the stopped run had finished is carried whole: it is written the same. A list the
/// stop found unfinished keeps what it held: each of its ways lies inside the ways of the same list in the run that
/// went on, whether that run finished the list or not, so that no way that was written is gone from the next
/// output; and where it held a way, the run that went on has to say that it started the list from earlier ways
/// (`earlier_ways`), or it started the list again. A fault that the stopped run reports is a finding, and so is a
/// list that the run that went on does not have.
///
/// `whole` is the output of the run that was never stopped. It is not compared here (`compare_runs` does that); it
/// decides which lists count as having gone on: those that the run that went on finished and wrote as the whole run
/// wrote them, finished. The stopped run has to have the lists the week is expected to have, each once, and the run
/// that went on the same lists.
pub fn compare_resumed(season: &Season, expected: &Expected, stopped: &str, went_on: &str, whole: &str, report: &mut ResumeReport) -> Result<(), String> {
    let name = &season.name;
    let ((before, faults), (after, _), (reference, _)) = (lists_as_written(season, stopped)?, lists_as_written(season, went_on)?, lists_as_written(season, whole)?);
    for fault in faults {
        report.differences.push(format!("{name}: the stopped run reports a fault: {fault}"));
    }
    let mut of_after: HashMap<&str, &ListAsWritten> = HashMap::new();
    for list in &after {
        if of_after.insert(list.key.as_str(), list).is_some() {
            return Err(format!("{name}: the run that went on has the list {} twice", list.key));
        }
    }
    let of_reference: HashMap<&str, &ListAsWritten> = reference.iter().map(|list| (list.key.as_str(), list)).collect();
    // The two runs were handed the same statuses, so they have the same lists, each once. A stopped run with a list
    // twice or a list missing is not the run the other went on from, and nothing is counted on it.
    let mut seen: HashSet<&str> = HashSet::new();
    for list in &before {
        if !seen.insert(list.key.as_str()) {
            return Err(format!("{name}: the stopped run has the list {} twice", list.key));
        }
    }
    for list in after.iter().filter(|list| !seen.contains(list.key.as_str())) {
        report.differences.push(format!("{name} {}: a list of the run that went on that the stopped run does not have", list.key));
    }
    // And they are the week's lists: one that all the runs leave out would be compared nowhere.
    for list in expected.lists.iter().filter(|list| !seen.contains(list.key.as_str())) {
        report.differences.push(format!("{name} {}: a list the week is expected to have, which the stopped run does not have", list.key));
    }
    for x in &before {
        let Some(&y) = of_after.get(x.key.as_str()) else {
            report.differences.push(format!("{name} {}: a list of the stopped run that the run that went on does not have", x.key));
            continue;
        };
        let (ways_x, ways_y) = match (&x.ways, &y.ways) {
            (Ok(ways_x), Ok(ways_y)) => (ways_x, ways_y),
            (Err(why), _) | (_, Err(why)) => {
                report.differences.push(format!("{name} {}: {why}", x.key));
                continue;
            }
        };
        if x.complete {
            if !y.complete || x.ways_text.get() != y.ways_text.get() {
                report.differences.push(format!("{name} {}: finished by the stopped run, and not written the same by the run that went on", x.key));
            }
            continue;
        }
        report.unfinished += 1;
        if !ways_x.is_empty() {
            report.with_ways += 1;
            if y.earlier_ways == 0 {
                report.differences.push(format!("{name} {}: the stopped run held ways of the list, and the run that went on did not start it from them", x.key));
            }
            let as_the_whole_run = of_reference.get(x.key.as_str()).is_some_and(|w| w.complete && y.complete && w.ways_text.get() == y.ways_text.get());
            report.finished_from_ways += usize::from(y.earlier_ways > 0 && as_the_whole_run);
        }
        if !all_inside(ways_x, ways_y) {
            report.differences.push(format!("{name} {}: a way the stopped run had written is not inside the list of the run that went on", x.key));
        }
    }
    Ok(())
}

/// A list as an output has it: its ways as the text the engine wrote, and as the results they stand for, or why
/// they cannot be read as ways of this engine.
struct ListAsWritten {
    key: String,
    complete: bool,
    /// How many ways of earlier runs the list started from, as the run says; none where it says nothing.
    earlier_ways: usize,
    ways_text: Box<RawValue>,
    ways: Result<Vec<Cube>, String>,
}

/// The lists of an output, in its order, and the faults it reports. The output is the text the engine printed.
fn lists_as_written(season: &Season, output: &str) -> Result<(Vec<ListAsWritten>, Vec<String>), String> {
    type Fields = HashMap<String, Box<RawValue>>;
    let name = &season.name;
    let of_run = |why: String| format!("{name}: {why}");
    // No field twice anywhere, so the fields taken below are the only ones of their names.
    let faults = faults_of(&strict_output(output).map_err(&of_run)?).map_err(&of_run)?;
    let output: Fields = serde_json::from_str(output).map_err(|e| of_run(e.to_string()))?;
    let scenarios = output.get("scenarios").ok_or_else(|| of_run("the output has no scenarios".to_string()))?;
    let scenarios: Vec<Fields> = serde_json::from_str(scenarios.get()).map_err(|e| of_run(e.to_string()))?;
    let mut lists = Vec::with_capacity(scenarios.len());
    for mut list in scenarios {
        let text = |field: &str| -> Result<String, String> {
            let raw = list.get(field).ok_or_else(|| of_run(format!("a list without `{field}`")))?;
            serde_json::from_str(raw.get()).map_err(|_| of_run(format!("a list whose `{field}` is not a text")))
        };
        let key = format!("{} {} {}", text("team")?, text("target")?, text("outcome")?);
        let complete = list.get("complete").ok_or_else(|| of_run(format!("{key}: a list without a complete flag")))?;
        let complete: bool = serde_json::from_str(complete.get()).map_err(|_| of_run(format!("{key}: a complete flag that is not true or false")))?;
        let ways_text = list.remove("alternatives").ok_or_else(|| of_run(format!("{key}: a list without ways")))?;
        let ways = serde_json::from_str::<Vec<Value>>(ways_text.get())
            .map_err(|_| "ways that are not a list".to_string())
            .and_then(|ways| ways.iter().map(|way| plain_way(season, way)).collect());
        let earlier_ways = match list.get("earlier_ways") {
            Some(count) => serde_json::from_str(count.get()).map_err(|_| of_run(format!("{key}: `earlier_ways` is not a count")))?,
            None => 0,
        };
        lists.push(ListAsWritten { key, complete, earlier_ways, ways_text, ways });
    }
    Ok((lists, faults))
}

/// Compares the list part of two outputs for one input, each as the text the engine printed: the lists in their
/// order, and for each list its complete flag and its ways.
///
/// Both outputs are read strictly first: no field twice, and every way of every list a way as this engine writes
/// one (`plain_way`). A complete list is the same bytes whatever the order of work and the number of workers, so two
/// complete lists that are not written the same are a finding. A list that one run did not finish depends on how
/// far that run got, and is not compared in that way; but what it holds is proven, so each of its ways has to lie
/// inside the list the other run finished. A list that the week is not expected to have is a finding and is not
/// compared. Where the week is expected to have lists and none of them is complete in both runs, nothing was
/// compared, and that is a finding too, as are a fault that either run reports and runs that do not have the
/// same lists in the same order. How a way was proven and the counts of a run are not part of it.
pub fn compare_runs(season: &Season, expected: &Expected, first: &str, second: &str, report: &mut RepeatReport) -> Result<(), String> {
    let name = &season.name;
    let ((a, faults_a), (b, faults_b)) = (lists_as_written(season, first)?, lists_as_written(season, second)?);
    for (which, faults) in [("first", &faults_a), ("second", &faults_b)] {
        for fault in faults {
            report.differences.push(format!("{name}: the {which} run reports a fault: {fault}"));
        }
    }
    let compared_before = report.compared;
    if a.iter().map(|l| &l.key).ne(b.iter().map(|l| &l.key)) {
        report.differences.push(format!("{name}: the two runs do not have the same lists in the same order ({} and {})", a.len(), b.len()));
    }
    // A list the week is not expected to have counts for nothing.
    let is_expected = |key: &str| expected.lists.iter().any(|list| list.key == key);
    let mut unexpected: Vec<&str> = a.iter().chain(&b).map(|list| list.key.as_str()).filter(|key| !is_expected(key)).collect();
    unexpected.sort_unstable();
    unexpected.dedup();
    for key in unexpected {
        report.differences.push(format!("{name} {key}: a list the week is not expected to have"));
    }
    // The lists that both runs have are compared whatever else the runs differ in.
    let mut of_second: HashMap<&str, &ListAsWritten> = HashMap::new();
    for list in &b {
        if of_second.insert(list.key.as_str(), list).is_some() {
            return Err(format!("{name}: the second run has the list {} twice", list.key));
        }
    }
    for x in &a {
        let Some(&y) = of_second.get(x.key.as_str()).filter(|_| is_expected(&x.key)) else {
            continue;
        };
        report.lists += 1;
        let (ways_x, ways_y) = match (&x.ways, &y.ways) {
            (Ok(ways_x), Ok(ways_y)) => (ways_x, ways_y),
            (Err(why), _) | (_, Err(why)) => {
                report.differences.push(format!("{name} {}: {why}", x.key));
                continue;
            }
        };
        match (x.complete, y.complete) {
            (true, true) => {
                report.compared += 1;
                if x.ways_text.get() == y.ways_text.get() {
                    report.same += 1;
                } else {
                    report.differences.push(format!(
                        "{name} {}: complete in both runs, but not written the same ({} and {} ways)",
                        x.key,
                        ways_x.len(),
                        ways_y.len()
                    ));
                }
            }
            (false, false) => report.both_stopped += 1,
            (first_complete, _) => {
                let (stopped, finished, which) = if first_complete { (ways_y, ways_x, "second") } else { (ways_x, ways_y, "first") };
                if first_complete {
                    report.second_stopped += 1;
                } else {
                    report.first_stopped += 1;
                }
                if !all_inside(stopped, finished) {
                    report.differences.push(format!(
                        "{name} {}: the {which} run did not finish the list, and it has a way outside the list the other run finished",
                        x.key
                    ));
                }
            }
        }
    }
    if !expected.lists.is_empty() && report.compared == compared_before {
        report.differences.push(format!("{name}: the week is expected to have lists, and none is complete in both runs: nothing was compared"));
    }
    Ok(())
}
