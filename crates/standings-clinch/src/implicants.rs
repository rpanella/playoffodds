//! Fast prime-implicant merging and irredundant cover over 3-outcome game cubes.
//! Each game mask uses bit 0 = HomeWin (1), bit 1 = AwayWin (2), bit 2 = Tie (4), ANY = 7.

use std::collections::HashSet;
use std::time::Instant;

pub const MASK_HOME: u8 = 1;
pub const MASK_AWAY: u8 = 2;
pub const MASK_TIE: u8 = 4;
pub const MASK_ANY: u8 = 7;

pub type Cube = Vec<u8>;

#[inline]
pub fn covers(a: &[u8], b: &[u8]) -> bool {
    debug_assert_eq!(a.len(), b.len());
    for i in 0..a.len() {
        if (b[i] & !a[i]) != 0 {
            return false;
        }
    }
    true
}

#[inline]
pub fn meets(a: &[u8], b: &[u8]) -> bool {
    debug_assert_eq!(a.len(), b.len());
    for i in 0..a.len() {
        if (a[i] & b[i]) == 0 {
            return false;
        }
    }
    true
}

#[inline]
pub fn games_set(c: &[u8]) -> usize {
    c.iter().filter(|&&m| m != MASK_ANY).count()
}

#[inline]
pub fn allowed_count(m: u8) -> u32 {
    (m & MASK_ANY).count_ones()
}

pub fn absorb(cubes: &[Cube]) -> Vec<Cube> {
    let mut ranked: Vec<(usize, u32, &Cube)> = cubes
        .iter()
        .map(|c| {
            let set = games_set(c);
            let res: u32 = c
                .iter()
                .map(|&m| if m == MASK_ANY { 0 } else { allowed_count(m) })
                .sum();
            (set, res, c)
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));

    let mut kept: Vec<Cube> = Vec::new();
    for (_, _, c) in ranked {
        if !kept.iter().any(|x| covers(x, c)) {
            kept.push(c.clone());
        }
    }
    kept
}

fn consensus(a: &[u8], b: &[u8], v: usize) -> Option<Cube> {
    let mut r = vec![0u8; a.len()];
    for i in 0..a.len() {
        r[i] = if i == v { a[i] | b[i] } else { a[i] & b[i] };
        if r[i] == 0 {
            return None;
        }
    }
    Some(r)
}

fn by_consensus(cubes: &[Cube], deadline: Option<Instant>) -> Option<Vec<Cube>> {
    let mut queue: Vec<Cube> = cubes.to_vec();
    let mut list: Vec<Cube> = Vec::new();
    let mut ticks = 0usize;
    while let Some(c) = queue.pop() {
        ticks += 1;
        if (ticks & 63) == 0 && deadline.is_some_and(|dl| Instant::now() >= dl) {
            return None;
        }
        if list.iter().any(|x| covers(x, &c)) {
            continue;
        }
        list.retain(|x| !covers(&c, x));
        for x in &list {
            for v in 0..c.len() {
                let either = c[v] | x[v];
                if either == c[v] || either == x[v] {
                    continue;
                }
                if let Some(r) = consensus(&c, x, v)
                    && !covers(&c, &r)
                    && !list.iter().any(|y| covers(y, &r))
                {
                    queue.push(r);
                }
            }
        }
        list.push(c);
    }
    Some(list)
}

fn intersect(a: &[Cube], b: &[Cube], deadline: Option<Instant>) -> Option<Vec<Cube>> {
    let mut seen: HashSet<Cube> = HashSet::new();
    let mut parts: Vec<Cube> = Vec::new();
    let mut push = |c: Cube| {
        if seen.insert(c.clone()) {
            parts.push(c);
        }
    };

    for (ix, x) in a.iter().enumerate() {
        if (ix & 31) == 0 && deadline.is_some_and(|dl| Instant::now() >= dl) {
            return None;
        }
        if b.iter().any(|y| covers(y, x)) {
            push(x.clone());
            continue;
        }
        for y in b {
            if covers(x, y) {
                push(y.clone());
                continue;
            }
            let mut r = vec![0u8; x.len()];
            let mut empty = false;
            for v in 0..x.len() {
                r[v] = x[v] & y[v];
                if r[v] == 0 {
                    empty = true;
                    break;
                }
            }
            if !empty {
                push(r);
            }
        }
    }
    Some(absorb(&parts))
}

fn prime_implicants_inner(cubes: &[Cube], deadline: Option<Instant>) -> Option<Vec<Cube>> {
    if deadline.is_some_and(|dl| Instant::now() >= dl) {
        return None;
    }
    let clean = absorb(cubes);
    if clean.len() <= 1 {
        return Some(clean);
    }
    if clean.len() <= 20 {
        return by_consensus(&clean, deadline);
    }

    let w = clean[0].len();
    let mut best_game = 0usize;
    let mut best_score = i64::MIN;
    let mut found_any = false;
    for v in 0..w {
        let mut set_cnt = 0i64;
        let mut holding = [0i64; 3];
        for c in &clean {
            if c[v] != MASK_ANY {
                set_cnt += 1;
            }
            for k in 0..3 {
                if (c[v] & (1 << k)) != 0 {
                    holding[k] += 1;
                }
            }
        }
        if set_cnt > 0 {
            let max_h = holding[0].max(holding[1]).max(holding[2]);
            let score = set_cnt * (clean.len() as i64) - max_h;
            if !found_any || score > best_score {
                found_any = true;
                best_score = score;
                best_game = v;
            }
        }
    }
    if !found_any {
        return Some(clean);
    }

    let part = |bit: u8| -> Vec<Cube> {
        clean
            .iter()
            .filter(|c| (c[best_game] & bit) != 0)
            .map(|c| {
                let mut open = c.clone();
                open[best_game] = MASK_ANY;
                open
            })
            .collect()
    };

    let p1 = prime_implicants_inner(&part(MASK_HOME), deadline)?;
    let p2 = prime_implicants_inner(&part(MASK_AWAY), deadline)?;
    let p4 = prime_implicants_inner(&part(MASK_TIE), deadline)?;

    let p3 = intersect(&p1, &p2, deadline)?;
    let p5 = intersect(&p1, &p4, deadline)?;
    let p6 = intersect(&p2, &p4, deadline)?;
    let p7 = intersect(&p3, &p4, deadline)?;

    let get_primes = |mask: u8| -> &[Cube] {
        match mask {
            1 => &p1,
            2 => &p2,
            3 => &p3,
            4 => &p4,
            5 => &p5,
            6 => &p6,
            7 => &p7,
            _ => unreachable!(),
        }
    };

    let mut sets: [Option<HashSet<&[u8]>>; 8] = std::array::from_fn(|_| None);
    for m in 1..=7u8 {
        sets[m as usize] = Some(get_primes(m).iter().map(|c| c.as_slice()).collect());
    }

    let mut out = Vec::new();
    for mask in [7u8, 3, 5, 6, 1, 2, 4] {
        for c in get_primes(mask) {
            let mut in_wider = false;
            for bit in [1u8, 2, 4] {
                if (mask & bit) == 0
                    && sets[(mask | bit) as usize]
                        .as_ref()
                        .unwrap()
                        .contains(c.as_slice())
                {
                    in_wider = true;
                    break;
                }
            }
            if !in_wider {
                let mut joined = c.clone();
                joined[best_game] = mask;
                out.push(joined);
            }
        }
    }
    Some(out)
}

/// Exact prime implicants via Shannon cofactor expansion, bounded by `deadline`.
/// Returns `(cubes, completed)`. If `deadline` expires, falls back to `absorb(cubes)` with `completed = false`.
pub fn prime_implicants_bounded(cubes: &[Cube], deadline: Option<Instant>) -> (Vec<Cube>, bool) {
    match prime_implicants_inner(cubes, deadline) {
        Some(primes) => (primes, true),
        None => (absorb(cubes), false),
    }
}

pub fn prime_implicants(cubes: &[Cube]) -> Vec<Cube> {
    prime_implicants_bounded(cubes, None).0
}

fn covered_by(c: &[u8], cubes: &[&Cube], steps: &mut i64, deadline: Option<Instant>) -> bool {
    let meeting: Vec<&Cube> = cubes.iter().copied().filter(|x| meets(x, c)).collect();
    if meeting.is_empty() {
        return false;
    }
    if meeting.iter().any(|x| covers(x, c)) {
        return true;
    }
    *steps -= 1;
    if *steps < 0 {
        return false;
    }
    if (*steps & 255) == 0 && deadline.is_some_and(|dl| Instant::now() >= dl) {
        *steps = -1;
        return false;
    }
    let x = meeting[0];
    let mut v = 0usize;
    while (c[v] & !x[v]) == 0 {
        v += 1;
    }
    for bit in [MASK_HOME, MASK_AWAY, MASK_TIE] {
        if (c[v] & bit) == 0 {
            continue;
        }
        let mut part = c.to_vec();
        part[v] = bit;
        if !covered_by(&part, &meeting, steps, deadline) {
            return false;
        }
    }
    true
}

pub fn irredundant_bounded(
    cubes: Vec<Cube>,
    max_steps: i64,
    deadline: Option<Instant>,
) -> Vec<Cube> {
    if cubes.len() <= 1 {
        return cubes;
    }
    let combos = |c: &Cube| -> u128 { c.iter().map(|&m| u128::from(allowed_count(m))).product() };
    let mut indices: Vec<usize> = (0..cubes.len()).collect();
    indices.sort_by(|&ia, &ib| {
        let a = &cubes[ia];
        let b = &cubes[ib];
        games_set(b)
            .cmp(&games_set(a))
            .then_with(|| combos(a).cmp(&combos(b)))
            .then_with(|| a.cmp(b))
    });

    let mut alive = vec![true; cubes.len()];
    let mut steps = max_steps;
    for &idx in &indices {
        if steps < 0 || deadline.is_some_and(|dl| Instant::now() >= dl) {
            break;
        }
        let rest: Vec<&Cube> = indices
            .iter()
            .copied()
            .filter(|&j| j != idx && alive[j])
            .map(|j| &cubes[j])
            .collect();
        if covered_by(&cubes[idx], &rest, &mut steps, deadline) {
            alive[idx] = false;
        }
    }

    cubes
        .into_iter()
        .enumerate()
        .filter(|&(i, _)| alive[i])
        .map(|(_, c)| c)
        .collect()
}

pub fn irredundant(cubes: Vec<Cube>, max_steps: i64) -> Vec<Cube> {
    irredundant_bounded(cubes, max_steps, None)
}
