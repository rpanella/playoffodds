//! Ways as sets of results, and the merge of a list's kept ways into every way that cannot be widened.
//!
//! A way gives each game of the week a mask of the results it allows: bit 0 = home win (1), bit 1 = away win (2),
//! bit 2 = tie (4), any result = 7. The merge is a set operation on such ways and has no limit of steps or time: a
//! list is merged only when it is complete (`fullset.rs` checks what comes out).

use std::collections::HashSet;

use crate::turns::breathe;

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
        breathe();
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

fn by_consensus(cubes: &[Cube]) -> Vec<Cube> {
    let mut queue: Vec<Cube> = cubes.to_vec();
    let mut list: Vec<Cube> = Vec::new();
    while let Some(c) = queue.pop() {
        breathe();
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
    list
}

fn intersect(a: &[Cube], b: &[Cube]) -> Vec<Cube> {
    let mut seen: HashSet<Cube> = HashSet::new();
    let mut parts: Vec<Cube> = Vec::new();
    let mut push = |c: Cube| {
        if seen.insert(c.clone()) {
            parts.push(c);
        }
    };

    for x in a {
        breathe();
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
    absorb(&parts)
}

/// Every way that lies inside the union of `cubes` and cannot be widened there: the full set of section 5 of the
/// plan. By splitting on one game: the ways for each of its results, and for two or three of its results the ways
/// common to those of each.
pub fn prime_implicants(cubes: &[Cube]) -> Vec<Cube> {
    breathe();
    let clean = absorb(cubes);
    if clean.len() <= 1 {
        return clean;
    }
    if clean.len() <= 20 {
        return by_consensus(&clean);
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
        return clean;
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

    let p1 = prime_implicants(&part(MASK_HOME));
    let p2 = prime_implicants(&part(MASK_AWAY));
    let p4 = prime_implicants(&part(MASK_TIE));

    let p3 = intersect(&p1, &p2);
    let p5 = intersect(&p1, &p4);
    let p6 = intersect(&p2, &p4);
    let p7 = intersect(&p3, &p4);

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
    out
}
