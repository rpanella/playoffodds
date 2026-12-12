//! The map of a list: which results of the week no way and no region it knows of holds yet.
//!
//! A list reads its next question from its map: a combination of results that nothing it knows covers. What it
//! knows are ways, each a set of allowed results for every game of the week: the ways it keeps, and the regions it
//! found possible. It only ever adds to them. A way is packed into one word, three bits a game. A combination that
//! is still open is found by cutting a part of the week along a way that meets it: what the part has outside that
//! way is taken game by game, in pieces that do not overlap, and each piece is held against the ways after it. A
//! piece is at least one result of one game smaller than the part it was cut from, so the cutting is never deeper
//! than twice the number of games.
//!
//! The bottom-up order (`open_nearest`) asks for the open combination nearest to the favourable results again and
//! again, and what it is given is blocked before it asks next. A search that started afresh each time would go
//! through everything it had found blocked before. So that search is kept: the pieces that are not known to be
//! blocked stay where they are, each with the number of ways it has been held against, and a piece is held
//! against each way once.
//!
//! The map has no limit of steps. It looks at the stop of its list every so many ways it has held parts against,
//! and lets the worker go to another list there. A request that is cut by the stop gives nothing and says so
//! (`stopped`): it is not an answer.

use std::cell::Cell;
use std::time::Instant;

use crate::implicants::{Cube, MASK_ANY};

/// The most games a week can have: three bits a game in one word.
pub(crate) const MOST_GAMES: usize = 42;

/// How many ways parts are held against between two looks at the stop of the list.
const BETWEEN_LOOKS: u64 = 1 << 16;

pub(crate) struct Map {
    games: usize,
    /// The lowest bit of every game.
    low: u128,
    blocked: Vec<u128>,
    /// The favourable result of each game that counts in the order of `open_nearest`, and the lowest bit of those
    /// games.
    favourable: u128,
    counted: u128,
    /// The search of `open_nearest`: parts of the week that do not overlap and that together hold every combination
    /// that is open, by the fewest games off their favourable result a combination of the part can have. With each
    /// part, how many of the blocked ways it has been held against: it meets none of them.
    nearest: Vec<Vec<(u128, usize)>>,
    /// Every combination is blocked: a way of every result was blocked, or the kept search ran out of parts.
    exhausted: bool,
    stop_at: Option<Instant>,
    /// How many ways parts have been held against, and the count at which the stop is looked at next.
    held_against: Cell<u64>,
    look_at: Cell<u64>,
    stopped: Cell<bool>,
}

impl Map {
    /// A map of a week in which nothing is blocked. `favourable` has, for each game that counts in the order of
    /// `open_nearest`, the one result that order starts from. `stop_at` is the stop of the list.
    pub(crate) fn new(favourable: &[Option<u8>], stop_at: Option<Instant>) -> Self {
        let games = favourable.len();
        assert!(games <= MOST_GAMES, "a week of {games} games is more than the map of a list holds ({MOST_GAMES})");
        let (mut low, mut favourable_results, mut counted) = (0u128, 0u128, 0u128);
        for (v, result) in favourable.iter().enumerate() {
            low |= 1 << (3 * v);
            if let Some(result) = result {
                assert!((result & MASK_ANY).count_ones() == 1, "the favourable result of a game is one result");
                favourable_results |= u128::from(result & MASK_ANY) << (3 * v);
                counted |= 1 << (3 * v);
            }
        }
        // The whole week, which has its favourable results, held against no way yet.
        let mut nearest = vec![Vec::new(); counted.count_ones() as usize + 1];
        nearest[0].push((low * 7, 0));
        Self {
            games,
            low,
            blocked: Vec::new(),
            favourable: favourable_results,
            counted,
            nearest,
            exhausted: false,
            stop_at,
            held_against: Cell::new(0),
            look_at: Cell::new(BETWEEN_LOOKS),
            stopped: Cell::new(false),
        }
    }

    /// Blocks every combination of results that `way` holds.
    pub(crate) fn block(&mut self, way: &[u8]) {
        let way = self.pack(way);
        self.exhausted |= way == self.low * 7;
        self.blocked.push(way);
    }

    /// Whether the stop of the list cut a request. The map gives nothing from then on.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.get()
    }

    /// Whether every combination of results is blocked. A map that was stopped before it found out does not know,
    /// and says no.
    pub(crate) fn exhausted(&mut self) -> bool {
        self.nearest_part();
        self.exhausted
    }

    /// A combination of results inside `way` that is not blocked. There is none where `way` is blocked all over,
    /// and none from a map that was stopped.
    pub(crate) fn open_inside(&mut self, way: &[u8]) -> Option<Cube> {
        if self.exhausted {
            return None;
        }
        let way = self.pack(way);
        self.open_part(way, 0).map(|part| self.point(part))
    }

    /// The combination of results that is not blocked and has the fewest games off their favourable result. There
    /// is none where everything is blocked, and none from a map that was stopped.
    pub(crate) fn open_nearest(&mut self) -> Option<Cube> {
        self.nearest_part().map(|part| self.point(part))
    }

    /// The part of the kept search that is open as the ways stand and can have the fewest games off.
    fn nearest_part(&mut self) -> Option<u128> {
        while !self.exhausted && !self.stopped() {
            // The parts that can have the fewest games off come first. A piece can have no fewer than the part it
            // was cut from, so nothing is open below them. Where no part is left, nothing is open at all, and
            // nothing will be: ways are only ever added.
            let Some(off) = self.nearest.iter().position(|parts| !parts.is_empty()) else {
                self.exhausted = true;
                break;
            };
            let (part, held_against) = self.nearest[off].pop().expect("a part with this many games off");
            match self.first_to_meet(part, held_against) {
                // Cut by the stop: the part stays as it was.
                None if self.stopped() => self.nearest[off].push((part, held_against)),
                // Open as the ways stand. It stays, and is held against the ways that come after these.
                None => {
                    self.nearest[off].push((part, self.blocked.len()));
                    return Some(part);
                }
                Some(at) => {
                    for piece in self.outside(part, self.blocked[at]) {
                        let off = self.least_off(piece) as usize;
                        self.nearest[off].push((piece, at + 1));
                    }
                }
            }
        }
        None
    }

    fn pack(&self, way: &[u8]) -> u128 {
        assert_eq!(way.len(), self.games, "a way has a result set for each game of the week");
        way.iter().enumerate().fold(0, |packed, (v, &results)| {
            assert!(results & MASK_ANY != 0, "a way allows a result of every game");
            packed | (u128::from(results & MASK_ANY) << (3 * v))
        })
    }

    /// The games in which `results` has a result, as their lowest bits.
    fn games_with(&self, results: u128) -> u128 {
        (results | (results >> 1) | (results >> 2)) & self.low
    }

    /// The fewest games off their favourable result that a combination inside `part` can have.
    fn least_off(&self, part: u128) -> u32 {
        (self.counted & !self.games_with(part & self.favourable)).count_ones()
    }

    /// The first blocked way from `from` on that shares a combination with `part`. None also when the stop of the
    /// list cuts the search, which `stopped` then says.
    fn first_to_meet(&self, part: u128, mut from: usize) -> Option<usize> {
        while !self.stopped() {
            // As far as the next look at the stop, and no further.
            let until = self.blocked.len().min(from.saturating_add((self.look_at.get() - self.held_against.get()) as usize));
            let met = (from..until).find(|&at| self.games_with(self.blocked[at] & part) == self.low);
            self.held_against.set(self.held_against.get() + (met.map_or(until, |at| at + 1) - from) as u64);
            if self.held_against.get() >= self.look_at.get() {
                self.look_at.set(self.held_against.get() + BETWEEN_LOOKS);
                crate::turns::breathe();
                self.stopped.set(self.stop_at.is_some_and(|at| Instant::now() >= at));
                if self.stopped() {
                    break;
                }
            }
            if met.is_some() || until == self.blocked.len() {
                return met;
            }
            from = until;
        }
        None
    }

    /// What `part` has outside `way`, in pieces that do not overlap: outside the way in one game, inside it in the
    /// games before.
    fn outside(&self, part: u128, way: u128) -> impl Iterator<Item = u128> + use<> {
        let outside = part & !way;
        let mut inside = part;
        let mut games = self.games_with(outside);
        std::iter::from_fn(move || {
            if games == 0 {
                return None;
            }
            let game = 7u128 << games.trailing_zeros();
            games &= games - 1;
            let piece = (inside & !game) | (outside & game);
            inside &= !game | way;
            Some(piece)
        })
    }

    /// A part of `part` that no blocked way from `from` on meets. None also when the stop of the list cuts the
    /// search.
    fn open_part(&self, part: u128, from: usize) -> Option<u128> {
        match self.first_to_meet(part, from) {
            None if self.stopped() => None,
            None => Some(part),
            Some(at) => self.outside(part, self.blocked[at]).find_map(|piece| self.open_part(piece, at + 1)),
        }
    }

    /// One combination of a part: the favourable result of a game where the part allows it, else the first result
    /// the part allows.
    fn point(&self, part: u128) -> Cube {
        (0..self.games)
            .map(|v| {
                let (allowed, favourable) = ((part >> (3 * v)) & 7, (self.favourable >> (3 * v)) & 7);
                if allowed & favourable != 0 { favourable as u8 } else { (allowed & allowed.wrapping_neg()) as u8 }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::implicants::{MASK_AWAY, MASK_HOME, MASK_TIE};

    const RESULTS: [u8; 3] = [MASK_HOME, MASK_AWAY, MASK_TIE];

    /// A small generator of numbers that is the same on every run.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }

        fn result(&mut self) -> u8 {
            RESULTS[self.below(3) as usize]
        }

        /// A set of results that is not empty.
        fn results(&mut self) -> u8 {
            1 + self.below(7) as u8
        }
    }

    fn holds(way: &[u8], point: &[u8]) -> bool {
        way.iter().zip(point).all(|(&w, &p)| w & p != 0)
    }

    /// Every combination of results of `games` games.
    fn points(games: usize) -> Vec<Cube> {
        (0..3usize.pow(games as u32))
            .map(|mut n| {
                (0..games)
                    .map(|_| {
                        let result = RESULTS[n % 3];
                        n /= 3;
                        result
                    })
                    .collect()
            })
            .collect()
    }

    /// A week of `before` games that every way leaves open, and then the games given: the games that are looked at
    /// are the last of the week, where a map that lost its high games would go wrong.
    fn after(before: usize, last: &[u8]) -> Cube {
        [vec![MASK_ANY; before], last.to_vec()].concat()
    }

    /// Against every combination of the last few games of a week, while random ways are blocked one after the
    /// other: a point the map gives is inside what was asked and not blocked, the map gives none only where there
    /// is none, the nearest point has the fewest games off their favourable result of all that are open, and the
    /// map is exhausted exactly when nothing is open. In weeks of up to the most games a map holds.
    #[test]
    fn the_map_agrees_with_every_combination_of_a_small_week() {
        let mut numbers = Numbers(7);
        for round in 0..300 {
            let games = 2 + (round % 4);
            let before = [0, 18 - games, MOST_GAMES - games][round % 3];
            let favourable: Vec<Option<u8>> = (0..games).map(|_| (numbers.below(4) > 0).then(|| numbers.result())).collect();
            let off = |point: &[u8]| favourable.iter().zip(point).filter(|&(f, &p)| f.is_some_and(|f| f != p)).count();
            // The combinations that are still open, by brute force.
            let mut open = points(games);
            let mut map = Map::new(&[vec![None; before], favourable.clone()].concat(), None);
            // What the map gives, without the games before: those it leaves at their first result.
            let last = |point: Cube| {
                assert!(point[..before].iter().all(|&result| result == MASK_HOME));
                point[before..].to_vec()
            };
            loop {
                let way: Cube = (0..games).map(|_| numbers.results()).collect();
                match map.open_inside(&after(before, &way)).map(last) {
                    Some(point) => {
                        assert!(holds(&way, &point) && open.contains(&point), "round {round}: {point:?} is open inside {way:?}");
                    }
                    None => assert!(!open.iter().any(|point| holds(&way, point)), "round {round}: nothing is open inside {way:?}"),
                }
                assert_eq!(map.exhausted(), open.is_empty(), "round {round}: exhausted when nothing is open");
                match map.open_nearest().map(last) {
                    Some(point) => {
                        assert!(open.contains(&point), "round {round}: {point:?} is open");
                        assert_eq!(Some(off(&point)), open.iter().map(|point| off(point)).min(), "round {round}: the nearest");
                    }
                    None => {
                        assert!(open.is_empty(), "round {round}: nothing is open");
                        break;
                    }
                }
                // Mostly narrow ways, so that the week fills up slowly.
                let next: Cube = (0..games).map(|_| if numbers.below(3) == 0 { numbers.results() } else { numbers.result() }).collect();
                map.block(&after(before, &next));
                open.retain(|point| !holds(&next, point));
            }
            assert!(!map.stopped());
        }
    }

    /// The pieces a part is cut into along a way: every combination of the part that the way does not hold is in
    /// exactly one piece, and no other combination is in any.
    #[test]
    fn what_a_part_has_outside_a_way_is_cut_into_pieces_that_do_not_overlap() {
        let mut numbers = Numbers(11);
        for round in 0..2_000 {
            let games = 1 + (round % 4);
            let before = [0, MOST_GAMES - games][round % 2];
            let map = Map::new(&vec![None; before + games], None);
            let part: Cube = (0..games).map(|_| numbers.results()).collect();
            let way: Cube = (0..games).map(|_| numbers.results()).collect();
            let pieces: Vec<u128> = map.outside(map.pack(&after(before, &part)), map.pack(&after(before, &way))).collect();
            for point in points(games) {
                let packed = map.pack(&[vec![MASK_HOME; before], point.clone()].concat());
                let within = pieces.iter().filter(|&&piece| packed & !piece == 0).count();
                assert_eq!(within, usize::from(holds(&part, &point) && !holds(&way, &point)), "round {round}: {point:?} of {part:?} outside {way:?}");
            }
        }
    }

    #[test]
    fn a_way_of_every_result_exhausts_the_map() {
        let mut map = Map::new(&[None, Some(MASK_TIE)], None);
        assert_eq!(map.open_nearest(), Some(vec![MASK_HOME, MASK_TIE]));
        assert!(!map.exhausted());
        map.block(&[MASK_ANY, MASK_ANY]);
        assert!(map.exhausted());
        assert_eq!(map.open_inside(&[MASK_HOME, MASK_ANY]), None);
        assert_eq!(map.open_nearest(), None);
    }

    /// Ways that only together hold every result exhaust the map as well, and it says so without being asked for a
    /// point first.
    #[test]
    fn ways_that_together_hold_every_result_exhaust_the_map() {
        let mut map = Map::new(&[None], None);
        map.block(&[MASK_HOME]);
        assert!(!map.exhausted());
        map.block(&[MASK_AWAY | MASK_TIE]);
        assert!(map.exhausted() && !map.stopped());
    }

    /// The stop is looked at when it is due, also in the middle of one long row of ways that a part does not meet:
    /// three times as many ways as lie between two looks, none of which holds a home win in the first game, and a
    /// request for exactly that.
    #[test]
    fn the_stop_is_looked_at_in_the_middle_of_a_long_row_of_ways() {
        let games = 12;
        let stop_at = Instant::now().checked_sub(Duration::from_secs(1)).expect("a time before now");
        let mut map = Map::new(&vec![None; games], Some(stop_at));
        let mut way = vec![MASK_HOME; games];
        way[0] = MASK_AWAY;
        for _ in 0..3 * BETWEEN_LOOKS {
            map.block(&way);
        }
        let mut asked = vec![MASK_ANY; games];
        asked[0] = MASK_HOME;
        assert_eq!(map.open_inside(&asked), None);
        assert!(map.stopped());
        assert_eq!(map.held_against.get(), BETWEEN_LOOKS);
    }

    /// A map that has found itself exhausted stays so and does no more work: a later request cannot run into the
    /// stop and make the map say that it does not know. Here the stop has passed from the start, and the ways are
    /// too few for one search to reach a look at it, but enough for two.
    #[test]
    fn a_map_that_found_itself_exhausted_stays_exhausted() {
        let stop_at = Instant::now().checked_sub(Duration::from_secs(1)).expect("a time before now");
        let mut map = Map::new(&[None], Some(stop_at));
        for _ in 0..BETWEEN_LOOKS * 2 / 3 {
            map.block(&[MASK_HOME]);
        }
        map.block(&[MASK_AWAY | MASK_TIE]);
        assert!(map.exhausted());
        assert_eq!(map.open_inside(&[MASK_ANY]), None);
        assert_eq!(map.open_nearest(), None);
        assert!(map.exhausted() && !map.stopped());
    }

    /// A request that the stop of the list cuts gives nothing and is no answer: the map says that it was stopped,
    /// and not that it is exhausted. The week here has more open combinations than a search gets through between
    /// two looks at the stop, and every one of them is still open when the stop has passed.
    #[test]
    fn a_map_that_is_stopped_gives_nothing_and_does_not_call_itself_exhausted() {
        let games = 12;
        let stop_at = Instant::now().checked_sub(Duration::from_secs(1)).expect("a time before now");
        let mut map = Map::new(&vec![Some(MASK_HOME); games], Some(stop_at));
        // Ways that each hold one combination, far from the favourable results, so that the whole week is held
        // against many ways before anything is found.
        let mut numbers = Numbers(3);
        for _ in 0..BETWEEN_LOOKS + 1 {
            let way: Cube = (0..games).map(|_| if numbers.below(2) == 0 { MASK_AWAY } else { MASK_TIE }).collect();
            map.block(&way);
        }
        assert_eq!(map.open_nearest(), None);
        assert!(map.stopped() && !map.exhausted());
        assert_eq!(map.open_inside(&vec![MASK_ANY; games]), None);
        assert_eq!(map.held_against.get(), BETWEEN_LOOKS, "the stop was looked at as soon as it was due");

        // The same ways without a stop: the week of home wins is open.
        let mut unstopped = Map::new(&vec![Some(MASK_HOME); games], None);
        let mut numbers = Numbers(3);
        for _ in 0..BETWEEN_LOOKS + 1 {
            let way: Cube = (0..games).map(|_| if numbers.below(2) == 0 { MASK_AWAY } else { MASK_TIE }).collect();
            unstopped.block(&way);
        }
        assert_eq!(unstopped.open_nearest(), Some(vec![MASK_HOME; games]));
        assert!(!unstopped.stopped() && !unstopped.exhausted());
    }
}
