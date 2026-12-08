//! The region test: looks for proof that a region which a list found possible is not.
//!
//! A list stops asking about a region of results once it has found that every combination of results inside it
//! leaves the question open: for each there is a completion of the season in which the team is not decided as the
//! list's ways would have it. A region that is wrong costs the list the ways inside it, and the list still counts as
//! complete. The output does not show its regions, so a run writes a sample of them when asked
//! (`standings scenarios --regions N`), and this test takes combinations of results inside each one.
//!
//! A list accepts a region in one of two ways, and each is tested for what it claims.
//!
//! - By a search over the week's games with the games after the week fixed as one completion has them. The region
//!   is then written with those later results, and the claim is that they leave the question open for every
//!   combination inside the region. Here nothing is searched: each combination, with those later results, is one
//!   completion of the season, and it goes through the seeding code. One that is decided makes the region wrong.
//!   The engine's search prunes; this test does not, which is what it is for.
//! - By counting points alone, where each combination may need other later results. The region is written as
//!   one found by points, and the test looks for a completion from each combination. Found and replayed through the
//!   seeding code, the combination is possible, as the region says. Where there is none, the region is wrong: that
//!   is proven only when every completion was put through the seeding code, which is done where the games after
//!   the week are few. Where they are many, two searches that both say so make the combination a suspect, as with
//!   the checker's probes: the searches prune by one routine, so they can be wrong together (`Ctx::settled`).
//!   Otherwise the combination is counted as undecided.
//!
//! A region has to say which of the two it is. One that names no later results and is not marked as found by points
//! is refused, and so is one that is both: read loosely, a region that lost its later results would get the weaker
//! of the two tests and pass it. The conditions of a region are read as strictly as those of a way.
//!
//! A run that was asked for regions writes them for every list, also an empty sample, so an output without them is
//! an error here and not a pass. A complete list whose ways leave results open has found at least one region; one
//! that wrote none is a finding. And an output that has lists and no combination to look at, as a run without time
//! gives, has shown nothing: that is a finding as well.
//!
//! The combinations looked at in a region: all of them where the region holds few; otherwise a number drawn at
//! random, each once (and made up in order where the draws keep repeating), and beside them one for every game in
//! which the region allows a tie beside another result, with that game tied. Ties are where the rules are hardest
//! and a random draw reaches them least. A combination that only goes through the seeding code costs little, so a
//! region with later results has twenty times as many looked at.
//!
//! Like the checker, it calls the searches and the seeding code only, never the solver, and every budget is a node
//! count. It says nothing of a region it found no fault in beyond the combinations it looked at.

use serde_json::Value;
use standings_clinch::implicants::MASK_TIE;
use standings_core::ClinchTarget;

use crate::check::{Ctx, Settled, random_in};
use crate::lists::plain_way;
use crate::{Rng, Season};

/// For each combination that would be searched from, so many are put through the seeding code in a region that
/// came with its later results.
const REPLAYS_FOR_A_SEARCH: usize = 20;

pub struct RegionOptions {
    /// Combinations of results drawn inside each region, at least one; twenty times as many in a region that came
    /// with its later results. Where the region holds no more than three times as many, all of them are looked at.
    pub points: usize,
    pub seed: u64,
    /// Only this team's lists.
    pub team: Option<String>,
}

#[derive(Default, Debug)]
pub struct RegionReport {
    /// Lists that wrote regions.
    pub lists: usize,
    pub regions: usize,
    /// Regions that came with the later results they hold with. The others were found by counting points.
    pub with_later: usize,
    pub points: usize,
    /// Combinations that went through the seeding code with the later results of their region, out of `points`.
    pub replayed: usize,
    /// Combinations with a completion that leaves the question open, as the region says.
    pub possible: usize,
    /// Combinations the searches could not settle within their budget.
    pub undecided: usize,
    /// Combinations inside a region that the seeding code finds decided: with the later results of the region,
    /// or, for a region without them, with every completion there is.
    pub wrong: usize,
    /// Combinations inside a region for which two searches say that every completion is decided.
    pub suspects: usize,
    /// Complete lists whose ways leave results open and that wrote no region.
    pub without: usize,
    /// Outputs that have lists and no combination to look at.
    pub nothing_looked_at: usize,
    /// One line per wrong combination, per suspect, per such list and per such output.
    pub findings: Vec<String>,
}

impl RegionReport {
    pub fn failed(&self) -> bool {
        self.wrong + self.suspects + self.without + self.nothing_looked_at > 0
    }
}

/// The combinations of results to look at inside `region`: every one where the region holds no more than three
/// times `count`; otherwise `count` drawn at random, each once, and one more for every game in which the region
/// allows a tie beside another result, drawn with that game tied.
fn points_inside(region: &[u8], count: usize, rng: &mut Rng) -> Vec<Vec<u8>> {
    let allowed: Vec<Vec<u8>> = region.iter().map(|&m| [1u8, 2, 4].into_iter().filter(|bit| (m & bit) != 0).collect()).collect();
    let mut all = 1usize;
    for results in &allowed {
        all = all.saturating_mul(results.len());
    }
    if all <= count.saturating_mul(3) {
        let mut points = vec![Vec::with_capacity(region.len())];
        for results in &allowed {
            points = points
                .into_iter()
                .flat_map(|point: Vec<u8>| {
                    results.iter().map(move |&bit| {
                        let mut longer = point.clone();
                        longer.push(bit);
                        longer
                    })
                })
                .collect();
        }
        return points;
    }
    let mut points: Vec<Vec<u8>> = Vec::with_capacity(count + region.len());
    for (v, &m) in region.iter().enumerate() {
        if (m & MASK_TIE) != 0 && m != MASK_TIE {
            let mut tied = random_in(region, rng);
            tied[v] = MASK_TIE;
            if !points.contains(&tied) {
                points.push(tied);
            }
        }
    }
    let wanted = points.len() + count;
    for _ in 0..count.saturating_mul(20) {
        if points.len() >= wanted {
            break;
        }
        let point = random_in(region, rng);
        if !points.contains(&point) {
            points.push(point);
        }
    }
    // Where the draws kept repeating, the count is made up from the combinations in their order. The region holds
    // more than three times `count`, so there are enough.
    let mut place = vec![0usize; region.len()];
    while points.len() < wanted {
        let point: Vec<u8> = place.iter().zip(&allowed).map(|(&at, results)| results[at]).collect();
        if !points.contains(&point) {
            points.push(point);
        }
        // The next combination, or none.
        let Some(v) = (0..region.len()).find(|&v| place[v] + 1 < allowed[v].len()) else {
            break;
        };
        place[v] += 1;
        place[..v].fill(0);
    }
    points
}

pub fn check_regions(season: &Season, output: &Value, opts: &RegionOptions) -> Result<RegionReport, String> {
    if opts.points == 0 {
        return Err("the region test needs at least one combination of results a region".to_string());
    }
    let idx = &season.idx;
    if let Some(only) = opts.team.as_ref().filter(|only| !idx.team_index.contains_key(only.as_str())) {
        return Err(format!("{}: no team {only}", season.name));
    }
    let cx = Ctx::of(season, output)?;
    let mut rng = Rng::new(opts.seed);
    let mut report = RegionReport::default();
    for sc in output["scenarios"].as_array().ok_or("the output has no scenarios")? {
        let team_id = sc["team"].as_str().ok_or("a list without a team")?;
        if opts.team.as_ref().is_some_and(|only| only != team_id) {
            continue;
        }
        // A run that was asked writes the field for every list. Without it there is nothing to look at, which is
        // not the same as nothing found.
        let regions = match sc.get("regions") {
            Some(Value::Array(regions)) => regions,
            Some(other) => return Err(format!("{} {team_id}: regions that are not a list: {other}", season.name)),
            None => return Err(format!("{} {team_id}: a list without regions: the run was not asked for them", season.name)),
        };
        let team = *idx.team_index.get(team_id).ok_or_else(|| format!("unknown team {team_id}"))?;
        let target_name = sc["target"].as_str().unwrap_or("");
        let target = match target_name {
            "playoffs" => ClinchTarget::Playoffs,
            "division" => ClinchTarget::Division,
            "top_seed" => ClinchTarget::TopSeed,
            other => return Err(format!("unknown target {other}")),
        };
        let outcome = sc["outcome"].as_str().unwrap_or("");
        // What leaves an elimination list's question open is a completion that gets the team in; a clinch list's,
        // one that leaves it out.
        let want_make = match outcome {
            "eliminate" => true,
            "clinch" => false,
            other => return Err(format!("unknown outcome {other}")),
        };
        let name = format!("{} {team_id} {target_name} {outcome}", season.name);
        report.lists += 1;
        // A complete list has every combination of results inside a way or inside a region. So one whose ways
        // leave results open (it is not the one way without conditions) has found a region.
        let every_result_decided = sc["alternatives"].as_array().is_some_and(|ways| ways.iter().any(|way| way.as_array().is_some_and(Vec::is_empty)));
        if sc["complete"] == true && !every_result_decided && regions.is_empty() {
            report.without += 1;
            report.findings.push(format!("NO REGION {name}: the list is complete, its ways leave results open, and it wrote no region"));
        }
        for region in regions {
            let fields = region.as_object().ok_or_else(|| format!("{name}: a region that is not written as one"))?;
            if let Some(other) = fields.keys().find(|field| !["conditions", "later", "by_points"].contains(&field.as_str())) {
                return Err(format!("{name}: a region with a field `{other}`"));
            }
            let conditions = fields.get("conditions").ok_or_else(|| format!("{name}: a region without conditions"))?;
            let cube = plain_way(season, conditions).map_err(|why| format!("{name}: a region with {why}"))?;
            // What the region holds with: later results, or counting points. One of the two, as the engine writes it.
            let by_points = match fields.get("by_points") {
                None => false,
                Some(Value::Bool(true)) => true,
                Some(other) => return Err(format!("{name}: a region with `by_points` written as {other}")),
            };
            if by_points == fields.contains_key("later") {
                return Err(format!(
                    "{name}: a region has to name the later results it holds with or be marked as found by points, and this one {}",
                    if by_points { "does both" } else { "does neither" }
                ));
            }
            report.regions += 1;
            // A region that came with its later results: each combination, with them, goes through the seeding code.
            if let Some(later) = fields.get("later") {
                let later = later.as_str().ok_or_else(|| format!("{name}: a region with later results that are not text"))?;
                let later_state = cx.with_later(later).map_err(|why| format!("{name}: a region with {why}"))?;
                report.with_later += 1;
                for point in points_inside(&cube, opts.points.saturating_mul(REPLAYS_FOR_A_SEARCH), &mut rng) {
                    report.points += 1;
                    report.replayed += 1;
                    if cx.open_with(&later_state, team, target, want_make, &point) {
                        report.possible += 1;
                    } else {
                        report.wrong += 1;
                        report.findings.push(format!(
                            "WRONG REGION {name}: the list found the region {} possible with later results that decide the question at {} (later results {later})",
                            cx.show_week(&cube),
                            cx.show_week(&point)
                        ));
                    }
                }
                continue;
            }
            for point in points_inside(&cube, opts.points, &mut rng) {
                report.points += 1;
                match cx.settled(team, target, want_make, &point) {
                    Settled::Possible => report.possible += 1,
                    Settled::Decided => {
                        report.wrong += 1;
                        report.findings.push(format!(
                            "WRONG REGION {name}: the list found the region {} possible, and every completion is decided at {}",
                            cx.show_week(&cube),
                            cx.show_week(&point)
                        ));
                    }
                    Settled::SearchesSayDecided => {
                        report.suspects += 1;
                        report.findings.push(format!(
                            "SUSPECT REGION {name}: the list found the region {} possible, and two searches find every completion decided at {}",
                            cx.show_week(&cube),
                            cx.show_week(&point)
                        ));
                    }
                    Settled::Undecided => report.undecided += 1,
                }
            }
        }
    }
    if report.lists > 0 && report.points == 0 {
        report.nothing_looked_at += 1;
        report.findings.push(format!("NOTHING LOOKED AT {}: {} lists and no combination of results inside a region", season.name, report.lists));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sample is as large as it is asked to be, also where random draws keep giving the same combinations: ten
    /// games with a home win or a tie each, where a tie is drawn one time in eight.
    #[test]
    fn the_sample_is_filled_to_its_count() {
        let region = vec![1u8 | 4; 10];
        let mut rng = Rng::new(1);
        let points = points_inside(&region, 341, &mut rng);
        assert!(points.len() > 341 && points.len() <= 341 + 10, "the draws, and beside them up to one for the tie of each game: {}", points.len());
        let mut distinct = points.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), points.len(), "each once");
        assert!(points.iter().all(|point| point.iter().all(|&result| result == 1 || result == 4)));
        // A region that holds no more than three times the count is looked at whole.
        assert_eq!(points_inside(&region, 342, &mut rng).len(), 1024);
    }
}
