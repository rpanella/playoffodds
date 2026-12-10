//! The region test: looks for proof that a region which a list found possible is not.
//!
//! A list stops asking about a region of results once it has found that every combination of results inside it
//! leaves the question open: for each there is a completion of the season in which the team is not decided as the
//! list's ways would have it. A region that is wrong costs the list the ways inside it, and the list still counts as
//! complete. The output does not show its regions, so a run writes a sample of them when asked
//! (`standings scenarios --regions N`), and this test takes combinations of results inside each one.
//!
//! A list accepts a region by a search over the week's games with the games after the week fixed as one completion
//! has them, and in no other way. The region is written with those later results, and the claim is that they leave
//! the question open for every combination inside the region. Here nothing is searched: each combination, with
//! those later results, is one completion of the season, and it goes through the seeding code. One that is decided
//! makes the region wrong. The engine's search prunes; this test does not, which is what it is for.
//!
//! A region is read as strictly as the engine writes one: its conditions as those of a way, its later results with
//! a letter for each game the season counts, a result for every game after the week and for no other, and no other
//! field. A region without later results is refused: there is nothing to hold it to.
//!
//! A run that was asked for regions writes them for every list, also an empty sample, and says how many each list
//! was asked for; an output without that is an error here and not a pass. A list writes a sample of its regions,
//! as many as it was asked for and never more; one that wrote fewer wrote every region it found. Such a list, if
//! it is complete, has every combination of the week's results inside one of its ways or one of its regions: it
//! stopped asking only when nothing was left. One that has not is a finding: a complete list without a region
//! whose ways leave results open, or one that lost ways. And an output that has lists and no combination to look
//! at, as a run without time gives, has shown nothing: that is a finding as well.
//!
//! The combinations looked at in a region: all of them where the region holds few; otherwise a number drawn at
//! random, each once (and made up in order where the draws keep repeating), and beside them one for every game in
//! which the region allows a tie beside another result, with that game tied. Ties are where the rules are hardest
//! and a random draw reaches them least.
//!
//! It calls the seeding code only: no search and no solver. It says nothing of a region it found no fault in beyond
//! the combinations it looked at.

use serde_json::Value;
use standings_clinch::implicants::{Cube, MASK_ANY, MASK_TIE};
use standings_core::ClinchTarget;

use crate::check::{Ctx, random_in};
use crate::lists::{all_inside, plain_way};
use crate::{Rng, Season};

pub struct RegionOptions {
    /// Combinations of results drawn inside each region, at least one. Where the region holds no more than three
    /// times as many, all of them are looked at.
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
    /// Combinations of results that went through the seeding code with the later results of their region.
    pub points: usize,
    /// Those that leave the question open, as the region says.
    pub possible: usize,
    /// Those that the seeding code finds decided.
    pub wrong: usize,
    /// Complete lists that wrote every region they found, and whose ways and regions leave results of the week
    /// outside both.
    pub uncovered: usize,
    /// Outputs that have lists and no combination to look at.
    pub nothing_looked_at: usize,
    /// One line per wrong combination, per such list and per such output.
    pub findings: Vec<String>,
}

impl RegionReport {
    pub fn failed(&self) -> bool {
        self.wrong + self.uncovered + self.nothing_looked_at > 0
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
    // How many regions each list was asked for. The run says so itself: a saved output was made with its own
    // number, whatever the gate would ask for now.
    let asked = match output.get("regions_asked") {
        Some(Value::Number(count)) if count.as_u64().is_some_and(|count| count > 0) => count.as_u64().unwrap_or(0) as usize,
        Some(other) => return Err(format!("{}: `regions_asked` is not a number of regions: {other}", season.name)),
        None => return Err(format!("{}: the output does not say how many regions each list was asked for: the run was not asked for them", season.name)),
    };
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
        let complete = sc.get("complete").and_then(Value::as_bool).ok_or_else(|| format!("{name}: a list without a complete flag"))?;
        if regions.len() > asked {
            return Err(format!("{name}: {} regions written, and each list was asked for {asked}", regions.len()));
        }
        let mut region_cubes: Vec<Cube> = Vec::with_capacity(regions.len());
        for region in regions {
            let fields = region.as_object().ok_or_else(|| format!("{name}: a region that is not written as one"))?;
            if let Some(other) = fields.keys().find(|field| !["conditions", "later"].contains(&field.as_str())) {
                return Err(format!("{name}: a region with a field `{other}`"));
            }
            let conditions = fields.get("conditions").ok_or_else(|| format!("{name}: a region without conditions"))?;
            let cube = plain_way(season, conditions).map_err(|why| format!("{name}: a region with {why}"))?;
            let later = fields.get("later").ok_or_else(|| format!("{name}: a region without the later results it holds with"))?;
            let later = later.as_str().ok_or_else(|| format!("{name}: a region with later results that are not text"))?;
            let later_state = cx.with_later(later).map_err(|why| format!("{name}: a region with {why}"))?;
            report.regions += 1;
            region_cubes.push(cube.clone());
            // Each combination, with the later results of the region, is one completion: it goes through the
            // seeding code.
            for point in points_inside(&cube, opts.points, &mut rng) {
                report.points += 1;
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
        }
        // A complete list has every combination of the week's results inside a way or inside a region. Where the
        // list wrote every region it found, that can be seen.
        if complete && regions.len() < asked {
            let mut cover = region_cubes;
            for way in sc["alternatives"].as_array().ok_or_else(|| format!("{name}: a list without ways"))? {
                cover.push(plain_way(season, way).map_err(|why| format!("{name}: {why}"))?);
            }
            if !all_inside(&[vec![MASK_ANY; cx.week.len()]], &cover) {
                report.uncovered += 1;
                report.findings.push(format!(
                    "NOT COVERED {name}: the list is complete and wrote every region it found ({}), and its ways and regions leave results of the week outside both",
                    regions.len()
                ));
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
