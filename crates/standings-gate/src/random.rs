//! Random small seasons for the row test.
//!
//! Real weeks rarely produce the ties in which a row of the model or a correction row goes wrong: several clubs
//! level for a place, or level in a way the rules cannot break. A small league with few games produces them all the
//! time. A season is made from its seed alone, so `random-<seed>` names it for good, as long as this file stays as
//! it is; a season that showed a fault is also stored under `data/seasons/`.
//!
//! Seeds from 1,000,000 make a second kind of season: more ties, and open games between two NFC clubs, which
//! matter to an AFC club only through the strength of victory or of schedule of the clubs it has played.
//!
//! Seeds from 2,000,000 make a third kind: the second kind on a schedule that has what every NFL schedule has, a
//! game between any two clubs of a division. Only on such a schedule does the solver's model have the rows written
//! to make it faster (`schedule_is_regular` in `question_model.rs`); the first two kinds mostly test the lean model.

use standings_core::{GameInput, GameStatus, SeasonType, StandingsInput, TeamInput};

use crate::Rng;

/// A small league that ties often: four AFC divisions of two to four clubs, a few NFC clubs as outside opponents,
/// three to seven games a club, and two to six games still open, the first of them this week. Some pairs of clubs
/// are twins: every game of one is repeated for the other with the same result, so that only the open games can
/// separate them and many of their ties are ones the rules cannot break.
pub fn random_input(seed: u64) -> StandingsInput {
    let second_kind = seed >= 1_000_000;
    let third_kind = seed >= 2_000_000;
    let mut rng = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5EED);
    let mut teams = Vec::new();
    let mut div_of = Vec::new();
    for (d, div) in ["East", "North", "South", "West"].into_iter().enumerate() {
        for k in 0..2 + rng.below(3) {
            teams.push(TeamInput {
                id: format!("{}{k}", div.chars().next().unwrap()),
                name: None,
                conference: "AFC".to_string(),
                division: format!("AFC {div}"),
            });
            div_of.push(d);
        }
    }
    let afc = teams.len();
    for k in 0..2 + rng.below(2) {
        teams.push(TeamInput { id: format!("x{k}"), name: None, conference: "NFC".to_string(), division: "NFC East".to_string() });
        div_of.push(9);
    }
    let n = teams.len();

    // Twins: the first two clubs of a division, or two clubs of different divisions.
    let mut twin: Vec<Option<usize>> = vec![None; n];
    for d in 0..4 {
        let members: Vec<usize> = (0..afc).filter(|&t| div_of[t] == d).collect();
        if rng.below(2) == 0 {
            twin[members[0]] = Some(members[1]);
            twin[members[1]] = Some(members[0]);
        }
    }
    for _ in 0..rng.below(3) {
        let (a, b) = (rng.below(afc as u64) as usize, rng.below(afc as u64) as usize);
        if a != b && div_of[a] != div_of[b] && twin[a].is_none() && twin[b].is_none() {
            twin[a] = Some(b);
            twin[b] = Some(a);
        }
    }

    let per_team = 3 + rng.below(5) as usize;
    let mut count = vec![0usize; n];
    let mut games: Vec<GameInput> = Vec::new();
    let tie_one_in = if second_kind { [3, 6, 16] } else { [8, 16, 40] }[rng.below(3) as usize];
    let add = |games: &mut Vec<GameInput>, count: &mut Vec<usize>, h: usize, a: usize, result: u64| {
        let (hs, aw) = match result {
            0 => (17, 17),
            1 => (24, 17),
            _ => (17, 24),
        };
        count[h] += 1;
        count[a] += 1;
        games.push(GameInput {
            id: format!("g{}", games.len()),
            week: Some(1),
            start: None,
            season_type: SeasonType::Regular,
            home: teams[h].id.clone(),
            away: teams[a].id.clone(),
            neutral: None,
            status: GameStatus::Final,
            home_score: Some(hs),
            away_score: Some(aw),
        });
    };
    if third_kind {
        // Every two clubs of a division meet once: twins tie, and a game of a twin is repeated for the other.
        for a in 0..n {
            for b in a + 1..n {
                if div_of[a] != div_of[b] {
                    continue;
                }
                let result = if rng.below(tie_one_in) == 0 { 0 } else { 1 + rng.below(2) };
                if twin[a] == Some(b) {
                    add(&mut games, &mut count, a, b, 0);
                    continue;
                }
                let homes: Vec<usize> = std::iter::once(a).chain(twin[a]).collect();
                let aways: Vec<usize> = std::iter::once(b).chain(twin[b]).collect();
                for &hh in &homes {
                    for &aa in &aways {
                        if hh != aa {
                            add(&mut games, &mut count, hh, aa, result);
                        }
                    }
                }
            }
        }
    }
    for _ in 0..4000 {
        if (0..afc).all(|t| count[t] >= per_team) {
            break;
        }
        let h = rng.below(n as u64) as usize;
        if count[h] >= per_team {
            continue;
        }
        let kind = rng.below(10);
        let pool: Vec<usize> = (0..n)
            .filter(|&a| a != h && count[a] <= per_team)
            .filter(|&a| match kind {
                0..=3 => teams[a].division == teams[h].division,
                4..=7 => teams[a].conference == teams[h].conference,
                _ => true,
            })
            .collect();
        if pool.is_empty() {
            continue;
        }
        let a = pool[rng.below(pool.len() as u64) as usize];
        let result = if rng.below(tie_one_in) == 0 { 0 } else { 1 + rng.below(2) };
        if twin[h] == Some(a) {
            // Twins against each other: a tie, or a win each.
            if result == 0 {
                add(&mut games, &mut count, h, a, 0);
            } else {
                add(&mut games, &mut count, h, a, 1);
                add(&mut games, &mut count, a, h, 1);
            }
            continue;
        }
        let homes: Vec<usize> = std::iter::once(h).chain(twin[h]).collect();
        let aways: Vec<usize> = std::iter::once(a).chain(twin[a]).collect();
        for &hh in &homes {
            for &aa in &aways {
                if hh != aa {
                    add(&mut games, &mut count, hh, aa, result);
                }
            }
        }
    }
    if second_kind {
        // One of some twin pairs trades a win and a loss for two ties. The two keep the same record in every kind
        // of game, but one of them has beaten fewer clubs, or none: the ties that strength of victory decides.
        for b in 0..afc {
            let Some(a) = twin[b] else { continue };
            if a < b || rng.below(2) == 0 {
                continue;
            }
            let id = &teams[b].id;
            let won = |g: &GameInput| {
                (g.home == *id && g.home_score > g.away_score) || (g.away == *id && g.away_score > g.home_score)
            };
            let lost = |g: &GameInput| {
                (g.home == *id && g.home_score < g.away_score) || (g.away == *id && g.away_score < g.home_score)
            };
            let other = &teams[a].id;
            let apart = |g: &GameInput| g.home != *other && g.away != *other;
            let win = games.iter().position(|g| won(g) && apart(g));
            let loss = games.iter().position(|g| lost(g) && apart(g));
            if let (Some(win), Some(loss)) = (win, loss) {
                for g in [win, loss] {
                    games[g].home_score = Some(17);
                    games[g].away_score = Some(17);
                }
            }
        }
    }
    let n_open = (2 + rng.below(5) as usize).min(games.len());
    let n_week = 1 + rng.below(n_open.min(4) as u64) as usize;
    let mut opened = 0;
    for _ in 0..1000 {
        if opened == n_open {
            break;
        }
        let g = rng.below(games.len() as u64) as usize;
        let is_afc = |id: &str| !id.starts_with('x');
        if games[g].status != GameStatus::Final {
            continue;
        }
        if !(is_afc(&games[g].home) || is_afc(&games[g].away)) && !(second_kind && rng.below(2) == 0) {
            continue;
        }
        games[g].status = GameStatus::Scheduled;
        games[g].home_score = None;
        games[g].away_score = None;
        games[g].week = Some(if opened < n_week { 2 } else { 3 });
        opened += 1;
    }
    StandingsInput { schema: Some("standings-input/1".to_string()), league: "nfl".to_string(), season: 2024, as_of: None, teams, games }
}
