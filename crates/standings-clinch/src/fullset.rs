//! The check on what a list writes.
//!
//! A complete list is written as every way that is impossible and cannot be widened: the full set of what its kept
//! ways cover. The merge that makes it (`implicants::prime_implicants`) is a set operation, and nothing asks a merged
//! way again, so every run checks what the merge gave, by a routine that shares nothing with it and has no limit:
//!
//! 1. the written ways and the kept ways cover the same results: each way of the one lies inside the union of the
//!    other;
//! 2. no written way lies inside another;
//! 3. for any two written ways and any game, the way that takes both ways' results for that game and only their
//!    common results for every other game lies inside one written way.
//!
//! (2) and (3) are what makes a set of ways the full set. Take the smallest way that lies inside the union of the
//! written ways and inside none of them. It holds more than one combination of results, since each combination lies
//! in a written way, so it can be split in two at one game. Each half is smaller and therefore lies inside a written
//! way, and the step of (3) for those two written ways and that game gives a way that holds both halves. By (3) that
//! way lies inside a written way, and the whole with it: there is no such smallest way. So every way inside the
//! union lies inside a written way, and by (2) none of the written ways lies inside another: they are the ways that
//! cannot be widened, each once.
//!
//! Every pair of written ways is looked at on a list of up to about 3,000 ways, which costs less than the merge
//! (0.07 s for 1,711 ways). Beyond that the cost grows much faster than the count of pairs, because ever more pairs
//! merge into a way that has to be looked up among the written ways: 104 s for 13,261 ways, and by a timed part of
//! it about five and a half hours for the largest list known (47,243 ways). So a larger list is checked in a run on
//! `PAIRS_IN_A_RUN` of its pairs, spread evenly over all of them, and every pair is for the gate, which can take
//! its time (`gate check --every-pair`).
//!
//! An incomplete list is not merged. Its written ways are its kept ways, without those that lie inside another, and
//! the check is that they are: every written way is a kept way, every kept way lies inside a written way, and no
//! written way lies inside another.
//!
//! The kept ways are taken as the list holds them, before anything is left out. A way that allows a game no result
//! is an error wherever it stands.

use crate::implicants::{Cube, MASK_ANY, covers, games_set, meets};

/// The pairs of written ways that (3) looks at in a run: every pair of a list of up to 3,162 ways, and this many
/// pairs of a larger one.
pub const PAIRS_IN_A_RUN: usize = 5_000_000;

/// The check of a list's written ways against its kept ways. `written` are the ways as they were read back from
/// the conditions of the output, `kept` the ways as the list holds them. (3) looks at `most_pairs` pairs at most.
pub fn check_written(written: &[Cube], kept: &[Cube], complete: bool, most_pairs: usize) -> Result<(), String> {
    no_empty_way(written)?;
    no_empty_way(kept)?;
    if !complete {
        // Not merged: the kept ways, each once, but for those that lie inside another.
        if let Some(way) = written.iter().find(|way| !kept.contains(way)) {
            return Err(format!("an incomplete list wrote the way {}, which is none of its kept ways", show(way)));
        }
        if let Some(way) = kept.iter().find(|way| !written.iter().any(|w| covers(w, way))) {
            return Err(format!("an incomplete list did not write its kept way {}", show(way)));
        }
        let twice = written.iter().enumerate().find(|&(i, way)| written.iter().enumerate().any(|(j, other)| j != i && covers(other, way)));
        return match twice {
            Some((_, way)) => Err(format!("the way {} lies inside another written way, or is written twice", show(way))),
            None => Ok(()),
        };
    }
    let all_written: Vec<&[u8]> = written.iter().map(Vec::as_slice).collect();
    let all_kept: Vec<&[u8]> = kept.iter().map(Vec::as_slice).collect();
    if let Some(way) = kept.iter().find(|way| !inside_union(way, &all_written)) {
        return Err(format!("the kept way {} is not inside the written ways", show(way)));
    }
    if let Some(way) = written.iter().find(|way| !inside_union(way, &all_kept)) {
        return Err(format!("the written way {} is not inside the kept ways", show(way)));
    }
    check_full(written, most_pairs)
}

/// (2) and (3) on a set of ways: whether it is the full set of the results it covers. (3) looks at every pair of
/// ways where there are no more than `most_pairs` of them, and otherwise at that many, taken at even steps through
/// all pairs in a fixed order: the same pairs for the same list.
pub fn check_full(written: &[Cube], most_pairs: usize) -> Result<(), String> {
    no_empty_way(written)?;
    // From the way with the fewest conditions: a way lies only inside ways with no more conditions than its own.
    let mut by_conditions: Vec<&Cube> = written.iter().collect();
    by_conditions.sort_by_key(|way| games_set(way));
    let conditions: Vec<usize> = by_conditions.iter().map(|way| games_set(way)).collect();
    let no_more_than = |count: usize| conditions.partition_point(|&c| c <= count);

    for (i, way) in by_conditions.iter().enumerate() {
        let wide_enough = &by_conditions[..no_more_than(conditions[i])];
        if wide_enough.iter().enumerate().any(|(j, other)| j != i && covers(other, way)) {
            return Err(format!("the way {} lies inside another written way, or is written twice", show(way)));
        }
    }

    let n = by_conditions.len();
    let w = by_conditions.first().map_or(0, |way| way.len());
    let check_pair = |a: &[u8], b: &[u8]| -> Result<(), String> {
        // With no common result in two games there is nothing to merge; with none in one game, only that game.
        let mut apart = 0usize;
        let mut apart_at = 0usize;
        for v in 0..w {
            if (a[v] & b[v]) == 0 {
                apart += 1;
                apart_at = v;
                if apart > 1 {
                    return Ok(());
                }
            }
        }
        let games = if apart == 1 { apart_at..apart_at + 1 } else { 0..w };
        for v in games {
            let either = a[v] | b[v];
            if either == a[v] || either == b[v] {
                // The merged way lies inside the one of the two that has both ways' results for this game.
                continue;
            }
            let merged: Cube = (0..w).map(|i| if i == v { either } else { a[i] & b[i] }).collect();
            let wide_enough = &by_conditions[..no_more_than(games_set(&merged))];
            if !wide_enough.iter().any(|other| covers(other, &merged)) {
                return Err(format!(
                    "the ways {} and {} merge into {}, which lies inside no written way",
                    show(a),
                    show(b),
                    show(&merged)
                ));
            }
        }
        Ok(())
    };
    let pairs = (n as u64) * (n.saturating_sub(1) as u64) / 2;
    let wanted = (most_pairs as u64).min(pairs);
    // A pair is looked at each time the wanted pairs, counted up pair by pair, fill the count of all pairs.
    let mut filled = 0u64;
    for i in 0..n {
        for j in i + 1..n {
            filled += wanted;
            if filled >= pairs {
                filled -= pairs;
                check_pair(by_conditions[i].as_slice(), by_conditions[j].as_slice())?;
            }
        }
    }
    Ok(())
}

fn no_empty_way(ways: &[Cube]) -> Result<(), String> {
    match ways.iter().find(|way| way.iter().any(|&m| (m & MASK_ANY) == 0)) {
        Some(way) => Err(format!("the way {} allows a game no result", show(way))),
        None => Ok(()),
    }
}

/// Whether every combination of results inside `way` lies inside one of `cubes`. One cube that meets the way
/// covers the part of the way inside it; what is left of the way outside that cube is at most one way for each
/// game, and each of those is looked at with the cubes that are left.
fn inside_union(way: &[u8], cubes: &[&[u8]]) -> bool {
    let meeting: Vec<&[u8]> = cubes.iter().copied().filter(|cube| meets(cube, way)).collect();
    let Some(&first) = meeting.first() else {
        return false;
    };
    if meeting.iter().any(|cube| covers(cube, way)) {
        return true;
    }
    let mut rest = way.to_vec();
    for v in 0..way.len() {
        let outside = rest[v] & !first[v];
        if outside != 0 {
            let inside = rest[v] & first[v];
            rest[v] = outside;
            if !inside_union(&rest, &meeting[1..]) {
                return false;
            }
            rest[v] = inside;
        }
    }
    true
}

fn show(way: &[u8]) -> String {
    let conditions: Vec<String> = way
        .iter()
        .enumerate()
        .filter(|&(_, &m)| (m & MASK_ANY) != MASK_ANY)
        .map(|(v, &m)| {
            let results: String =
                [(1u8, 'h'), (2, 'a'), (4, 't')].into_iter().filter(|&(bit, _)| (m & bit) != 0).map(|(_, letter)| letter).collect();
            format!("{v}={results}")
        })
        .collect();
    if conditions.is_empty() { "of every result".to_string() } else { conditions.join(",") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::implicants::{MASK_AWAY, MASK_HOME, MASK_TIE, prime_implicants};

    const H: u8 = MASK_HOME;
    const A: u8 = MASK_AWAY;
    const T: u8 = MASK_TIE;
    const X: u8 = MASK_ANY;

    /// Every way over `w` games whose every combination lies inside `kept` and that cannot be widened: by trying
    /// every way there is.
    fn full_set_by_trying_all(kept: &[Cube], w: usize) -> Vec<Cube> {
        let decided = |combination: &[u8]| kept.iter().any(|way| covers(way, combination));
        let inside = |way: &[u8]| {
            let mut combination = vec![0u8; w];
            fn every(way: &[u8], v: usize, combination: &mut Vec<u8>, decided: &dyn Fn(&[u8]) -> bool) -> bool {
                if v == way.len() {
                    return decided(combination);
                }
                [1u8, 2, 4].into_iter().filter(|bit| (way[v] & bit) != 0).all(|bit| {
                    combination[v] = bit;
                    every(way, v + 1, combination, decided)
                })
            }
            every(way, 0, &mut combination, &decided)
        };
        let mut ways: Vec<Cube> = Vec::new();
        let mut way = vec![1u8; w];
        loop {
            if inside(&way) {
                let widened = (0..w).any(|v| {
                    [1u8, 2, 4].into_iter().filter(|bit| (way[v] & bit) == 0).any(|bit| {
                        let mut wider = way.clone();
                        wider[v] |= bit;
                        inside(&wider)
                    })
                });
                if !widened {
                    ways.push(way.clone());
                }
            }
            let mut v = 0;
            while v < w && way[v] == 7 {
                way[v] = 1;
                v += 1;
            }
            if v == w {
                break;
            }
            way[v] += 1;
        }
        ways
    }

    fn sorted(mut ways: Vec<Cube>) -> Vec<Cube> {
        ways.sort();
        ways
    }

    #[test]
    fn the_merge_gives_the_full_set_and_the_check_passes_it() {
        // Lists of a few ways over four games, the merged ways against every way there is.
        let lists: Vec<Vec<Cube>> = vec![
            vec![vec![H, X, X, X], vec![A, H, X, X], vec![T, H, X, X]],
            vec![vec![H, H, X, X], vec![A, A, X, X], vec![X, T, H, X], vec![T, X, X, A]],
            vec![vec![H, A | T, X, H], vec![A | T, A, T, X], vec![H, H, H, H], vec![X, X, A, T]],
            vec![vec![H, H, H, H], vec![H, H, H, A], vec![H, H, H, T], vec![A, A, X, X], vec![H, A, X, X], vec![T, A, X, X]],
        ];
        for kept in &lists {
            let written = prime_implicants(kept);
            assert_eq!(sorted(written.clone()), sorted(full_set_by_trying_all(kept, 4)), "the merge of {kept:?}");
            assert_eq!(check_written(&written, kept, true, usize::MAX), Ok(()), "the check of {kept:?}");
        }
    }

    #[test]
    fn the_check_refuses_what_is_not_the_full_set() {
        let kept: Vec<Cube> = vec![vec![H, H, X], vec![A, H, X], vec![T, H, X], vec![H, A, T]];
        let written = prime_implicants(&kept);
        assert_eq!(check_written(&written, &kept, true, usize::MAX), Ok(()));

        // A way too few: the kept ways are not all inside the written ones.
        let mut too_few = written.clone();
        too_few.pop();
        assert!(check_written(&too_few, &kept, true, usize::MAX).is_err());
        // A way too many: one that the kept ways do not cover.
        let mut too_many = written.clone();
        too_many.push(vec![A, A, A]);
        assert!(check_written(&too_many, &kept, true, usize::MAX).is_err());
        // The kept ways themselves: they cover the same results, but three of them merge into a way that is not there.
        assert!(check_written(&kept, &kept, true, usize::MAX).unwrap_err().contains("merge into"));
        // A way inside another.
        let mut with_a_part = written.clone();
        with_a_part.push(vec![H, H, H]);
        assert!(check_written(&with_a_part, &kept, true, usize::MAX).unwrap_err().contains("inside another"));
        // A way that allows a game no result.
        let mut with_an_empty_way = written.clone();
        with_an_empty_way.push(vec![H, 0, X]);
        assert!(check_written(&with_an_empty_way, &kept, true, usize::MAX).unwrap_err().contains("no result"));

        // An incomplete list is written as it is held: every kept way, each once, but for those inside another.
        assert_eq!(check_written(&kept, &kept, false, usize::MAX), Ok(()));
        assert!(check_written(&written, &kept, false, usize::MAX).is_err());
        let two: Vec<Cube> = vec![vec![H, X, X], vec![A, X, X]];
        let twice: Vec<Cube> = vec![vec![H, X, X], vec![H, X, X]];
        assert!(check_written(&twice, &two, false, usize::MAX).unwrap_err().contains("did not write"));
        let mut with_a_part = two.clone();
        with_a_part.push(vec![H, H, X]);
        assert_eq!(check_written(&two, &with_a_part, false, usize::MAX), Ok(()), "a kept way inside another is left out");
        assert!(check_written(&with_a_part, &with_a_part, false, usize::MAX).unwrap_err().contains("inside another"));

        // A sample of the pairs can miss what every pair finds. Two of these three ways merge into a way that is
        // not there; a sample of one pair looks at the last pair only.
        let merging_first: Vec<Cube> = vec![vec![H, H, X], vec![A, H, X], vec![T, A, X]];
        let merging_last: Vec<Cube> = vec![vec![T, A, X], vec![H, H, X], vec![A, H, X]];
        assert!(check_full(&merging_first, usize::MAX).is_err() && check_full(&merging_last, usize::MAX).is_err());
        assert_eq!(check_full(&merging_first, 1), Ok(()));
        assert!(check_full(&merging_last, 1).is_err());
        assert!(check_full(&merging_first, 3).is_err(), "as many as there are is every pair");

        // A kept way that allows a game no result is an error, also where another kept way would hide it.
        let with_an_empty_kept_way: Vec<Cube> = vec![vec![H, X, X], vec![0, X, X]];
        for complete in [false, true] {
            let written: Vec<Cube> = vec![vec![H, X, X]];
            assert!(check_written(&written, &with_an_empty_kept_way, complete, usize::MAX).unwrap_err().contains("no result"));
        }
    }
}
