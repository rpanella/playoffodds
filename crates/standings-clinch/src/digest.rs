//! The digest of an input: what an output says it was made from, so that an earlier output is used only together
//! with that input (`earlier`).
//!
//! The ways of an output are proven on the results of one season as the engine read it. The carry checks that the
//! input an earlier output comes with still stands in the current one; that says nothing about the output unless
//! the output was made from that input. So an output names its input by a digest, and the carry compares it.
//!
//! The digest is SHA-256 over every field the engine reads of the input, in the order given, each written so that
//! no two inputs give the same bytes: a text with its length before it, a number in eight bytes, an absent value
//! apart from every present one. Fields the engine does not read are not in it, and neither is the spelling of
//! the file. It is written out here, without a crate for it, and tested on the standard's own examples.

use standings_core::types::{GameInput, GameStatus, SeasonType, TeamInput};
use standings_core::StandingsInput;

/// The digest of an input, as 64 hexadecimal digits.
pub fn input_digest(input: &StandingsInput) -> String {
    // Each struct is taken apart by name: a field that is added to one does not compile until it is written here.
    let StandingsInput { schema, league, season, as_of, teams, games } = input;
    let mut bytes: Vec<u8> = Vec::with_capacity(64 + 96 * (teams.len() + games.len()));
    text(&mut bytes, "standings input, digest 1");
    optional(&mut bytes, schema.as_deref(), text);
    text(&mut bytes, league);
    number(&mut bytes, i64::from(*season));
    optional(&mut bytes, as_of.as_deref(), text);
    number(&mut bytes, teams.len() as i64);
    for TeamInput { id, name, conference, division } in teams {
        text(&mut bytes, id);
        optional(&mut bytes, name.as_deref(), text);
        text(&mut bytes, conference);
        text(&mut bytes, division);
    }
    number(&mut bytes, games.len() as i64);
    for GameInput { id, week, start, season_type, home, away, neutral, status, home_score, away_score } in games {
        text(&mut bytes, id);
        optional(&mut bytes, week.map(i64::from), number);
        optional(&mut bytes, start.as_deref(), text);
        bytes.push(match season_type {
            SeasonType::Regular => 0,
            SeasonType::Postseason => 1,
        });
        text(&mut bytes, home);
        text(&mut bytes, away);
        optional(&mut bytes, neutral.map(i64::from), number);
        bytes.push(match status {
            GameStatus::Final => 0,
            GameStatus::Scheduled => 1,
            GameStatus::Canceled => 2,
        });
        optional(&mut bytes, home_score.map(i64::from), number);
        optional(&mut bytes, away_score.map(i64::from), number);
    }
    sha256(&bytes).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn number(bytes: &mut Vec<u8>, value: i64) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn text(bytes: &mut Vec<u8>, value: &str) {
    number(bytes, value.len() as i64);
    bytes.extend_from_slice(value.as_bytes());
}

fn optional<T>(bytes: &mut Vec<u8>, value: Option<T>, write: fn(&mut Vec<u8>, T)) {
    match value {
        None => bytes.push(0),
        Some(value) => {
            bytes.push(1);
            write(bytes, value);
        }
    }
}

const ROUND: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// SHA-256 (FIPS 180-4) of a message that is all in memory.
fn sha256(message: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut padded = message.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&(message.len() as u64 * 8).to_be_bytes());
    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (word, four) in w.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes([four[0], four[1], four[2], four[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let choice = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(choice).wrapping_add(ROUND[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(majority);
            (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
        }
        for (kept, now) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *kept = kept.wrapping_add(now);
        }
    }
    let mut digest = [0u8; 32];
    for (four, word) in digest.chunks_exact_mut(4).zip(state) {
        four.copy_from_slice(&word.to_be_bytes());
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(message: &[u8]) -> String {
        sha256(message).iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The examples of the standard, and messages around the lengths where the padding takes another block.
    #[test]
    fn the_digest_is_sha_256() {
        assert_eq!(hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
        assert_eq!(hex(&[b'a'; 55]), "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318");
        assert_eq!(hex(&[b'a'; 56]), "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a");
        assert_eq!(hex(&[b'a'; 64]), "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb");
        let thousand: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(hex(&thousand), "4e4c294b331f7a2099a379bec34b9f9fc03dc46ab465d998f4d683da53487e6d");
    }

    fn input() -> StandingsInput {
        let team = |id: &str, division: &str| TeamInput { id: id.to_string(), name: None, conference: "C".to_string(), division: division.to_string() };
        let game = |id: &str, home: &str, away: &str| GameInput {
            id: id.to_string(),
            week: Some(1),
            start: None,
            season_type: SeasonType::Regular,
            home: home.to_string(),
            away: away.to_string(),
            neutral: None,
            status: GameStatus::Final,
            home_score: Some(20),
            away_score: Some(17),
        };
        StandingsInput {
            schema: None,
            league: "nfl".to_string(),
            season: 2026,
            as_of: None,
            teams: vec![team("a", "D"), team("b", "D"), team("c", "E")],
            games: vec![game("g1", "a", "b"), game("g2", "b", "c")],
        }
    }

    /// Every field the engine reads is in the digest: a change to any one of them is another digest, a value that
    /// is absent is not the same as one that is empty or nought, and text cannot move from one field to the next.
    #[test]
    fn every_field_of_an_input_is_in_its_digest() {
        let base = input();
        let changes: Vec<(&str, fn(&mut StandingsInput))> = vec![
            ("schema", |i| i.schema = Some(String::new())),
            ("league", |i| i.league = "nfl2".to_string()),
            ("season", |i| i.season = 2025),
            ("as_of", |i| i.as_of = Some("2026-12-01T00:00:00Z".to_string())),
            ("a team more", |i| {
                let more = TeamInput { id: "d".to_string(), ..i.teams[0].clone() };
                i.teams.push(more)
            }),
            ("the order of the teams", |i| i.teams.swap(0, 1)),
            ("a team's id", |i| i.teams[0].id = "x".to_string()),
            ("a team's name", |i| i.teams[0].name = Some("A".to_string())),
            ("a team's conference", |i| i.teams[2].conference = "B".to_string()),
            ("a team's division", |i| i.teams[2].division = "D".to_string()),
            ("text from one field to the next", |i| {
                i.teams[0].conference = "CD".to_string();
                i.teams[0].division = String::new()
            }),
            ("a game less", |i| {
                i.games.pop();
            }),
            ("the order of the games", |i| i.games.swap(0, 1)),
            ("a game's id", |i| i.games[0].id = "g0".to_string()),
            ("a game's week", |i| i.games[0].week = None),
            ("a game's week, nought", |i| i.games[0].week = Some(0)),
            ("a game's start", |i| i.games[0].start = Some("2026-09-10T17:00:00Z".to_string())),
            ("a game's season type", |i| i.games[0].season_type = SeasonType::Postseason),
            ("home and away", |i| {
                let game = &mut i.games[0];
                std::mem::swap(&mut game.home, &mut game.away)
            }),
            ("a game's neutral site", |i| i.games[0].neutral = Some(false)),
            ("a game's status", |i| i.games[0].status = GameStatus::Scheduled),
            ("a reversed result", |i| {
                let game = &mut i.games[0];
                std::mem::swap(&mut game.home_score, &mut game.away_score)
            }),
            ("a score", |i| i.games[1].away_score = Some(16)),
            ("no score", |i| i.games[1].away_score = None),
        ];
        let mut seen = vec![("the input itself", input_digest(&base))];
        // The digest of this input as two encoders written apart from this code give it. What is written of an
        // input, and in which order, is fixed with it: a change there would make every kept pair of an input and
        // an output one that does not belong together.
        assert_eq!(seen[0].1, "4d1d3f4de853b6c0ee48645f64656d1686091ca0ddacbfeca544df9e1e0390d8");
        assert_eq!(seen[0].1, input_digest(&base.clone()));
        for (what, change) in changes {
            let mut changed = base.clone();
            change(&mut changed);
            let digest = input_digest(&changed);
            if let Some((other, _)) = seen.iter().find(|(_, earlier)| *earlier == digest) {
                panic!("{what} has the digest of {other}");
            }
            seen.push((what, digest));
        }
    }
}
