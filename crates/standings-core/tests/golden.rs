use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::Deserialize;
use standings_core::{StandingsInput, compute_standings};

#[derive(Debug, Deserialize)]
struct Expected {
    #[allow(dead_code)]
    season: i32,
    seeds: BTreeMap<String, Vec<String>>,
    records: BTreeMap<String, String>,
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/standings/fixtures/nfl/golden")
}

#[test]
fn reproduces_all_2020_to_2025_official_nfl_seeds_and_records() {
    let dir = fixture_dir();
    for season in 2020..=2025 {
        let input_raw = fs::read_to_string(dir.join(format!("{season}.input.json")))
            .expect("read golden input");
        let expected_raw = fs::read_to_string(dir.join(format!("{season}.expected.json")))
            .expect("read golden expected");

        let input: StandingsInput = serde_json::from_str(&input_raw).expect("parse input");
        let expected: Expected = serde_json::from_str(&expected_raw).expect("parse expected");

        let out = compute_standings(&input, false).expect("compute standings");
        assert_eq!(out.rules_id, "nfl@2020");
        assert_eq!(out.seeds, expected.seeds, "season {season} seeds mismatch");
        assert!(
            out.unresolved.is_empty(),
            "season {season} had unexpected unresolved ties: {:?}",
            out.unresolved
        );

        for (team_id, exp_rec) in &expected.records {
            let t = out
                .teams
                .iter()
                .find(|x| &x.id == team_id)
                .unwrap_or_else(|| panic!("missing team {team_id} in {season}"));
            let actual = format!("{}-{}-{}", t.record.w, t.record.l, t.record.t);
            assert_eq!(&actual, exp_rec, "season {season} record mismatch for {team_id}");
        }
    }
}
