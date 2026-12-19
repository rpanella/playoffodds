//! The solver's model in exact integers: integer columns, each with a domain, and linear rows with integer
//! coefficients. Building it needs no solver; a solve hands it to the CP-SAT helper (`cpsat.rs`).
//!
//! Every number is an `i64`. Sums and products are formed in `i128` and checked when they are narrowed, so a model
//! too large for the solver stops the run instead of wrapping around.

use crate::cpsat;

/// A sum or product that left the range of the model's numbers. The models here stay far below it (their largest
/// coefficients are in the thousands), so this is a fault in the code that builds the model, not a case to handle.
#[track_caller]
fn narrow(v: i128) -> i64 {
    i64::try_from(v).expect("a number of the solver's model does not fit in 64 bits")
}

fn wide(a: i64, b: i64) -> i128 {
    i128::from(a) * i128::from(b)
}

/// An integer linear expression over the model's columns: `constant + sum coeff_j * col_j`.
#[derive(Debug, Clone)]
pub struct MipExpr {
    pub constant: i64,
    /// Sorted by column, without zero coefficients.
    pub terms: Vec<(i32, i64)>,
}

impl MipExpr {
    pub fn constant(c: i64) -> Self {
        Self { constant: c, terms: Vec::new() }
    }

    pub fn var(col: i32, coeff: i64) -> Self {
        if coeff == 0 { Self::constant(0) } else { Self { constant: 0, terms: vec![(col, coeff)] } }
    }

    pub fn add_constant(&mut self, c: i64) {
        self.constant = narrow(i128::from(self.constant) + i128::from(c));
    }

    pub fn add_term(&mut self, col: i32, coeff: i64) {
        if coeff == 0 {
            return;
        }
        match self.terms.binary_search_by_key(&col, |&(k, _)| k) {
            Ok(pos) => {
                self.terms[pos].1 = narrow(i128::from(self.terms[pos].1) + i128::from(coeff));
                if self.terms[pos].1 == 0 {
                    self.terms.remove(pos);
                }
            }
            Err(pos) => self.terms.insert(pos, (col, coeff)),
        }
    }

    pub fn add_scaled(&mut self, other: &Self, scale: i64) {
        if scale == 0 {
            return;
        }
        self.constant = narrow(i128::from(self.constant) + wide(other.constant, scale));
        if other.terms.is_empty() {
            return;
        }
        let mut merged = Vec::with_capacity(self.terms.len() + other.terms.len());
        let (mut i, mut j) = (0, 0);
        while i < self.terms.len() || j < other.terms.len() {
            let ka = self.terms.get(i).map_or(i32::MAX, |t| t.0);
            let kb = other.terms.get(j).map_or(i32::MAX, |t| t.0);
            let mut v = 0i128;
            if ka <= kb {
                v += i128::from(self.terms[i].1);
                i += 1;
            }
            if kb <= ka {
                v += wide(other.terms[j].1, scale);
                j += 1;
            }
            if v != 0 {
                merged.push((ka.min(kb), narrow(v)));
            }
        }
        self.terms = merged;
    }

    /// `a * scale_a - b * scale_b`, with the common factor of the two scales taken out.
    pub fn cross_diff(a: &Self, scale_a: i64, b: &Self, scale_b: i64) -> Self {
        let g = gcd_i64(scale_a.abs(), scale_b.abs()).max(1);
        let mut out = Self::constant(0);
        out.add_scaled(a, scale_a / g);
        out.add_scaled(b, -(scale_b / g));
        out
    }

    pub fn negated(&self) -> Self {
        Self {
            constant: narrow(-i128::from(self.constant)),
            terms: self.terms.iter().map(|&(k, c)| (k, narrow(-i128::from(c)))).collect(),
        }
    }

    /// The least and the greatest value the expression can take when every column stays inside `col_bounds`.
    pub fn bounds(&self, col_bounds: &[(i64, i64)]) -> (i64, i64) {
        let (lo, hi) = terms_range(&self.terms, col_bounds);
        (narrow(lo + i128::from(self.constant)), narrow(hi + i128::from(self.constant)))
    }
}

fn terms_range(terms: &[(i32, i64)], col_bounds: &[(i64, i64)]) -> (i128, i128) {
    let (mut lo, mut hi) = (0i128, 0i128);
    let too_large = "a sum of the solver's model does not fit in 128 bits";
    for &(col, coeff) in terms {
        let (vl, vu) = col_bounds[col as usize];
        let (a, b) = (wide(coeff, vl), wide(coeff, vu));
        lo = lo.checked_add(a.min(b)).expect(too_large);
        hi = hi.checked_add(a.max(b)).expect(too_large);
    }
    (lo, hi)
}

pub fn gcd_i64(mut x: i64, mut y: i64) -> i64 {
    while y != 0 {
        let t = x % y;
        x = y;
        y = t;
    }
    x.abs()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolveResult {
    Feasible,
    Infeasible,
    /// The solve ran out of its limit.
    Unknown,
}

/// What one solve may use. `effort` is CP-SAT's deterministic time, a count of work that does not depend on the
/// machine or its load; `seconds` is a clock, and is passed only to cut a solve short when the run is to stop. A
/// solve that is cut short answers nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct SolveLimits {
    pub effort: Option<f64>,
    pub seconds: Option<f64>,
}

/// A row `lo <= sum coeff_j * col_j <= hi`. Both sides are finite: a side the caller left open is the least or the
/// greatest value the sum can take.
pub(crate) struct Row {
    pub lo: i64,
    pub hi: i64,
    pub terms: Vec<(i32, i64)>,
}

/// A column whose value follows from the columns before it, and the sum it is made from: what `IntModel::follows`
/// needs to carry a held solution on to the column.
struct Made {
    col: i32,
    terms: Vec<(i32, i64)>,
    how: MadeHow,
}

enum MadeHow {
    /// 1 where the sum reaches this value, and 0 where it does not (`reify_ge`, `imply_ge`).
    Threshold(i128),
    /// The sum and this constant (`add_sum_var`).
    Sum(i64),
    /// This binary column times the sum and this constant (`add_mccormick_product`).
    Product(i32, i64),
}

/// A value for each of a model's first columns that satisfied the model's first rows when it was last looked at
/// (`IntModel::follows`): what is kept of a completion the model must have a solution for, so that only the rows
/// added since need to be looked at the next time.
///
/// It belongs to the one model it was held against. What it says of the rows and domains it has been through is
/// true of that model only, so it is never handed to another: another model gets the values alone (`Held::of`),
/// and holds them against every row and domain of its own.
#[derive(Clone, Default)]
pub(crate) struct Held {
    values: Vec<i64>,
    rows_done: usize,
    /// The model's count of narrowed domains when every domain was last looked at; `None` before the first time.
    narrowed: Option<u64>,
}

impl Held {
    /// Values that have not been held against any row or domain yet.
    pub(crate) fn of(values: Vec<i64>) -> Self {
        Self { values, rows_done: 0, narrowed: None }
    }

    pub(crate) fn values(&self) -> &[i64] {
        &self.values
    }
}

pub struct IntModel {
    /// The domain of each column. It only ever narrows: the rows built so far (their big-M constants and their open
    /// sides) rely on the domains they were built with.
    pub col_int_bounds: Vec<(i64, i64)>,
    /// The bounds asked for each column for the next solves, used to pin the games of a way and to switch gated rows
    /// on and off. A solve uses their intersection with the column's domain.
    temp_bounds: Vec<(i64, i64)>,
    /// The number of rows each column appears in.
    pub col_in_rows: Vec<u32>,
    rows: Vec<Row>,
    /// A row that no assignment satisfies, or a column whose domain is empty.
    infeasible: bool,
    /// Scratch for a solve: each column's bounds for that solve.
    effective: Vec<(i64, i64)>,
    remote: cpsat::Remote,
    /// CP-SAT's deterministic time used by this model's solves so far.
    pub effort_used: f64,
    /// Why the last solve could not be made, if it could not.
    failure: Option<String>,
    /// The columns whose value follows from the columns before them, in the order of the columns.
    made: Vec<Made>,
    /// How often the domain of a column narrowed after the column was made.
    narrowed: u64,
}

impl Default for IntModel {
    fn default() -> Self {
        Self::new()
    }
}

impl IntModel {
    pub fn new() -> Self {
        Self {
            col_int_bounds: Vec::with_capacity(256),
            temp_bounds: Vec::with_capacity(256),
            col_in_rows: Vec::with_capacity(256),
            rows: Vec::with_capacity(256),
            infeasible: false,
            effective: Vec::new(),
            remote: cpsat::Remote::default(),
            effort_used: 0.0,
            failure: None,
            made: Vec::new(),
            narrowed: 0,
        }
    }

    pub fn add_binary_var(&mut self) -> i32 {
        self.add_int_var(0, 1)
    }

    pub fn add_int_var(&mut self, lb: i64, ub: i64) -> i32 {
        let col = i32::try_from(self.col_int_bounds.len()).expect("too many columns");
        if lb > ub {
            self.infeasible = true;
        }
        self.col_int_bounds.push((lb, ub));
        self.temp_bounds.push((lb, ub));
        self.col_in_rows.push(0);
        col
    }

    /// Narrows the column's domain to its part inside `lb..=ub`. A domain can never widen again; when nothing is
    /// left of it, the model has no solution.
    pub fn set_col_bounds(&mut self, col: i32, lb: i64, ub: i64) {
        let (old_lb, old_ub) = self.col_int_bounds[col as usize];
        let (lb, ub) = (lb.max(old_lb), ub.min(old_ub));
        if lb > ub {
            self.infeasible = true;
            return;
        }
        if (lb, ub) != (old_lb, old_ub) {
            self.narrowed += 1;
        }
        self.col_int_bounds[col as usize] = (lb, ub);
    }

    /// The same for the column that was made last, which nothing has looked at yet.
    fn fix_new_col(&mut self, col: i32, value: i64) {
        debug_assert_eq!(col as usize + 1, self.col_int_bounds.len());
        let narrowed = self.narrowed;
        self.set_col_bounds(col, value, value);
        self.narrowed = narrowed;
    }

    /// Sets the column's bounds for the next solves and leaves its domain alone.
    pub fn set_temp_col_bounds(&mut self, col: i32, lb: i64, ub: i64) {
        self.temp_bounds[col as usize] = (lb, ub);
    }

    /// The bounds asked for the column for the next solves.
    pub fn temp_col_bounds(&self, col: i32) -> (i64, i64) {
        self.temp_bounds[col as usize]
    }

    /// The bounds the next solve uses for the column: what was asked for it, inside its domain. They are empty
    /// (`lo > hi`) when the two do not meet, and the solve is then infeasible.
    pub fn solve_bounds(&self, col: i32) -> (i64, i64) {
        let ((dl, du), (tl, tu)) = (self.col_int_bounds[col as usize], self.temp_bounds[col as usize]);
        (dl.max(tl), du.min(tu))
    }

    fn add_row(&mut self, lo: Option<i64>, hi: Option<i64>, expr: &MipExpr) {
        let (least, most) = terms_range(&expr.terms, &self.col_int_bounds);
        let lo = lo.map_or(least, |v| i128::from(v) - i128::from(expr.constant)).max(least);
        let hi = hi.map_or(most, |v| i128::from(v) - i128::from(expr.constant)).min(most);
        if lo > hi {
            self.infeasible = true;
            return;
        }
        if expr.terms.is_empty() || (lo == least && hi == most) {
            return;
        }
        for &(col, _) in &expr.terms {
            self.col_in_rows[col as usize] += 1;
        }
        self.rows.push(Row { lo: narrow(lo), hi: narrow(hi), terms: expr.terms.clone() });
    }

    /// Adds `expr >= rhs`.
    pub fn add_ge(&mut self, expr: &MipExpr, rhs: i64) {
        self.add_row(Some(rhs), None, expr);
    }

    /// Adds `expr <= rhs`.
    pub fn add_le(&mut self, expr: &MipExpr, rhs: i64) {
        self.add_row(None, Some(rhs), expr);
    }

    /// Adds `expr == rhs`.
    pub fn add_eq(&mut self, expr: &MipExpr, rhs: i64) {
        self.add_row(Some(rhs), Some(rhs), expr);
    }

    /// `bin == 1 => expr >= rhs` (with `negated`: `bin == 0 => expr >= rhs`).
    pub fn add_indicator_ge(&mut self, bin_col: i32, negated: bool, expr: &MipExpr, rhs: i64) {
        let (min_val, _) = expr.bounds(&self.col_int_bounds);
        if min_val >= rhs {
            return;
        }
        let m = narrow(i128::from(rhs) - i128::from(min_val));
        let mut row = expr.clone();
        if !negated {
            row.add_term(bin_col, -m);
            self.add_ge(&row, min_val);
        } else {
            row.add_term(bin_col, m);
            self.add_ge(&row, rhs);
        }
    }

    /// `bin == 1 => expr <= rhs` (with `negated`: `bin == 0 => expr <= rhs`).
    pub fn add_indicator_le(&mut self, bin_col: i32, negated: bool, expr: &MipExpr, rhs: i64) {
        let (_, max_val) = expr.bounds(&self.col_int_bounds);
        if max_val <= rhs {
            return;
        }
        let m = narrow(i128::from(max_val) - i128::from(rhs));
        let mut row = expr.clone();
        if !negated {
            row.add_term(bin_col, m);
            self.add_le(&row, max_val);
        } else {
            row.add_term(bin_col, -m);
            self.add_le(&row, rhs);
        }
    }

    /// A new binary column `b` with `b == 1 <=> expr >= rhs`.
    pub fn reify_ge(&mut self, expr: &MipExpr, rhs: i64) -> i32 {
        let (lo, hi) = expr.bounds(&self.col_int_bounds);
        let b = self.add_binary_var();
        if lo >= rhs {
            self.fix_new_col(b, 1);
            return b;
        }
        if hi < rhs {
            self.fix_new_col(b, 0);
            return b;
        }
        self.add_indicator_ge(b, false, expr, rhs);
        self.add_indicator_le(b, true, expr, rhs - 1);
        self.made.push(Made { col: b, terms: expr.terms.clone(), how: MadeHow::Threshold(i128::from(rhs) - i128::from(expr.constant)) });
        b
    }

    /// A new column that is equal to `expr`.
    pub fn add_sum_var(&mut self, expr: &MipExpr) -> i32 {
        let (lo, hi) = expr.bounds(&self.col_int_bounds);
        let col = self.add_int_var(lo, hi);
        let mut same = expr.clone();
        same.add_term(col, -1);
        self.add_eq(&same, 0);
        self.made.push(Made { col, terms: expr.terms.clone(), how: MadeHow::Sum(expr.constant) });
        col
    }

    /// The product `bin * expr` as a linear expression: `lo * bin + w`, with a new column `w = bin * (expr - lo)`.
    pub fn add_mccormick_product(&mut self, bin_col: i32, expr: &MipExpr) -> MipExpr {
        let (lo, hi) = expr.bounds(&self.col_int_bounds);
        if lo == hi {
            return MipExpr::var(bin_col, lo);
        }
        let span = narrow(i128::from(hi) - i128::from(lo));
        let w = self.add_int_var(0, span);
        // w <= span * bin
        let mut r1 = MipExpr::var(w, 1);
        r1.add_term(bin_col, -span);
        self.add_le(&r1, 0);
        // w <= expr - lo
        let mut r2 = MipExpr::var(w, 1);
        r2.add_scaled(expr, -1);
        self.add_le(&r2, narrow(-i128::from(lo)));
        // w >= (expr - lo) - span * (1 - bin)
        let mut r3 = MipExpr::var(w, 1);
        r3.add_scaled(expr, -1);
        r3.add_term(bin_col, -span);
        self.add_ge(&r3, narrow(-i128::from(hi)));
        self.made.push(Made { col: w, terms: expr.terms.clone(), how: MadeHow::Product(bin_col, narrow(i128::from(expr.constant) - i128::from(lo))) });

        let mut out = MipExpr::var(w, 1);
        out.add_term(bin_col, lo);
        out
    }

    /// A new binary column `b` with `b == 1 => expr >= rhs`, and no row for `b == 0`.
    pub fn imply_ge(&mut self, expr: &MipExpr, rhs: i64) -> i32 {
        let (lo, hi) = expr.bounds(&self.col_int_bounds);
        let b = self.add_binary_var();
        if hi < rhs {
            self.fix_new_col(b, 0);
            return b;
        }
        if lo < rhs {
            self.add_indicator_ge(b, false, expr, rhs);
        }
        self.made.push(Made { col: b, terms: expr.terms.clone(), how: MadeHow::Threshold(i128::from(rhs) - i128::from(expr.constant)) });
        b
    }

    /// The number of columns.
    pub fn columns(&self) -> usize {
        self.col_int_bounds.len()
    }

    /// The sum of a row or of a threshold under `values`; `None` where a column has no value there, or the sum
    /// does not fit (the values may be anything a helper sent).
    fn sum_under(terms: &[(i32, i64)], values: &[i64]) -> Option<i128> {
        let mut sum = 0i128;
        for &(col, coeff) in terms {
            sum = sum.checked_add(wide(coeff, *values.get(col as usize)?))?;
        }
        Some(sum)
    }

    /// Whether `held` goes on to a solution of the model as it is now. Each column the model has got since gets the
    /// one value its domain leaves it, or the value that follows from the columns before it: for a column made for
    /// a threshold, 1 where its sum reaches the threshold and 0 where it does not; for a sum or a product, what it
    /// comes to. Then every row added since is looked at, and every domain if one has narrowed.
    ///
    /// `true` is exact: `held` then is a solution, a value for every column inside its domain with every row
    /// satisfied (given that it satisfied the rows it had been held against, which is why a `Held` stays with its
    /// model). `false` says only that these values are not one, and leaves `held` as it was: the model may have
    /// another solution with the same first columns.
    ///
    /// The domains are the ones the columns have for good. The bounds asked for the next solves
    /// (`set_temp_col_bounds`) are not looked at: the caller sees to it that the values agree with the ones it means.
    pub(crate) fn follows(&self, held: &mut Held) -> bool {
        let (was, cols) = (held.values.len(), self.col_int_bounds.len());
        if self.infeasible || was > cols || held.rows_done > self.rows.len() {
            return false;
        }
        let mut next = self.made.partition_point(|made| (made.col as usize) < was);
        for col in was..cols {
            let (lo, hi) = self.col_int_bounds[col];
            let made = self.made.get(next).filter(|made| made.col as usize == col);
            next += usize::from(made.is_some());
            let value = match made {
                _ if lo == hi => Some(lo),
                Some(made) => Self::sum_under(&made.terms, &held.values).and_then(|sum| match made.how {
                    MadeHow::Threshold(at_least) => Some(i64::from(sum >= at_least)),
                    MadeHow::Sum(constant) => i64::try_from(sum.checked_add(i128::from(constant))?).ok(),
                    MadeHow::Product(bin, constant) => {
                        let factor = i128::from(*held.values.get(bin as usize)?);
                        i64::try_from(sum.checked_add(i128::from(constant))?.checked_mul(factor)?).ok()
                    }
                }),
                None => None,
            };
            match value.filter(|value| (lo..=hi).contains(value)) {
                Some(value) => held.values.push(value),
                None => {
                    held.values.truncate(was);
                    return false;
                }
            }
        }
        let domains_hold = held.narrowed == Some(self.narrowed)
            || (0..was).all(|col| {
                let (lo, hi) = self.col_int_bounds[col];
                (lo..=hi).contains(&held.values[col])
            });
        let rows_hold = domains_hold
            && self.rows[held.rows_done..].iter().all(|row| {
                Self::sum_under(&row.terms, &held.values).is_some_and(|sum| i128::from(row.lo) <= sum && sum <= i128::from(row.hi))
            });
        if !rows_hold {
            held.values.truncate(was);
            return false;
        }
        held.rows_done = self.rows.len();
        held.narrowed = Some(self.narrowed);
        true
    }

    /// A clause over literals `(col, positive)`: at least one of them holds.
    pub fn add_clause(&mut self, lits: &[(i32, bool)]) {
        let mut expr = MipExpr::constant(0);
        for &(col, pos) in lits {
            if pos {
                expr.add_term(col, 1);
            } else {
                expr.add_constant(1);
                expr.add_term(col, -1);
            }
        }
        self.add_ge(&expr, 1);
    }

    /// Why the last solve could not be made (the helper failed, or refused the model); asking takes the note away.
    /// Such a solve returns `Unknown`.
    pub fn take_failure(&mut self) -> Option<String> {
        self.failure.take()
    }

    /// One solve under the bounds set for it. On `Feasible`, `out` holds a value for every column.
    pub fn solve(&mut self, limits: SolveLimits, presolve: bool, out: &mut Vec<i64>) -> SolveResult {
        if self.infeasible {
            return SolveResult::Infeasible;
        }
        self.effective.clear();
        for col in 0..self.col_int_bounds.len() {
            let (lo, hi) = self.solve_bounds(col as i32);
            if lo > hi {
                return SolveResult::Infeasible;
            }
            self.effective.push((lo, hi));
        }
        match cpsat::solve(&mut self.remote, &self.rows, &self.effective, limits, presolve, out) {
            Ok((result, effort)) => {
                self.effort_used += effort;
                result
            }
            Err((why, effort)) => {
                self.effort_used += effort;
                self.failure = Some(why);
                SolveResult::Unknown
            }
        }
    }
}

impl Drop for IntModel {
    fn drop(&mut self) {
        cpsat::forget(&self.remote);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_domain_only_narrows() {
        let mut m = IntModel::new();
        let x = m.add_int_var(0, 5);
        m.set_col_bounds(x, 2, 9);
        assert_eq!(m.col_int_bounds[x as usize], (2, 5));
        m.set_col_bounds(x, 0, 3);
        assert_eq!(m.col_int_bounds[x as usize], (2, 3));
        assert!(!m.infeasible);
        // A pin for the next solves is not lost when the domain narrows past it.
        let y = m.add_int_var(0, 5);
        m.set_temp_col_bounds(y, 1, 1);
        m.set_col_bounds(y, 3, 5);
        assert_eq!(m.solve_bounds(y), (3, 1));
        assert_eq!(m.solve(SolveLimits::default(), true, &mut Vec::new()), SolveResult::Infeasible);
        m.set_temp_col_bounds(y, 0, 9);
        assert_eq!(m.solve_bounds(y), (3, 5));
        // The fault of plan 17.2: a column first fixed to 1 and then to 0 lost the contradiction.
        m.set_col_bounds(x, 2, 2);
        m.set_col_bounds(x, 3, 3);
        assert!(m.infeasible);
        assert_eq!(m.solve(SolveLimits::default(), true, &mut Vec::new()), SolveResult::Infeasible);
    }

    #[test]
    fn open_sides_of_a_row_are_finite() {
        let mut m = IntModel::new();
        let x = m.add_int_var(0, 4);
        let y = m.add_int_var(-3, 3);
        let mut e = MipExpr::var(x, 2);
        e.add_term(y, -1);
        e.add_constant(10);
        m.add_ge(&e, 12);
        // 2x - y >= 2, and 2x - y is at most 11.
        assert_eq!((m.rows[0].lo, m.rows[0].hi), (2, 11));
        m.add_le(&e, 100);
        assert_eq!(m.rows.len(), 1, "a row that every assignment satisfies is not kept");
        m.add_ge(&e, 22);
        assert!(m.infeasible, "a row that no assignment satisfies");
    }

    #[test]
    #[should_panic(expected = "does not fit in 64 bits")]
    fn an_overflowing_product_stops_the_run() {
        let mut e = MipExpr::var(0, i64::MAX / 2);
        e.add_scaled(&MipExpr::var(0, i64::MAX / 2), 3);
    }

    #[test]
    #[should_panic(expected = "does not fit in 128 bits")]
    fn an_overflowing_row_stops_the_run() {
        let mut m = IntModel::new();
        let mut sum = MipExpr::constant(0);
        for _ in 0..3 {
            sum.add_term(m.add_int_var(i64::MAX, i64::MAX), i64::MAX);
        }
        m.add_ge(&sum, 0);
    }

    /// A solution that is held goes on through what the model gets later: each column made for a threshold gets the
    /// value its sum gives it, and the rows added since decide.
    #[test]
    fn a_held_solution_goes_on_through_new_columns_and_rows() {
        let mut m = IntModel::new();
        let (x, y) = (m.add_binary_var(), m.add_binary_var());
        let mut sum = MipExpr::var(x, 1);
        sum.add_term(y, 1);
        sum.add_constant(10);
        let mut held = Held::of(vec![1, 0]);
        assert!(m.follows(&mut held));

        let both = m.reify_ge(&sum, 12);
        let one = m.reify_ge(&sum, 11);
        let may = m.imply_ge(&sum, 11);
        let may_not = m.imply_ge(&sum, 12);
        let always = m.imply_ge(&sum, 10);
        let never = m.reify_ge(&sum, 13);
        assert!(m.follows(&mut held));
        assert_eq!(held.values, [1, 0, 0, 1, 1, 0, 1, 0]);
        assert_eq!((both, one, may, may_not, always, never), (2, 3, 4, 5, 6, 7));

        m.add_clause(&[(both, true), (one, true)]);
        assert!(m.follows(&mut held));
        // A row these values do not satisfy: the answer is no, and what is held stays as it was.
        let rows = held.rows_done;
        m.add_clause(&[(both, true), (may_not, true)]);
        assert!(!m.follows(&mut held));
        assert_eq!((held.values.len(), held.rows_done), (8, rows));
    }

    /// Values the model has not seen are held against every row and every domain.
    #[test]
    fn values_new_to_a_model_are_held_against_all_of_it() {
        let mut m = IntModel::new();
        let x = m.add_int_var(0, 3);
        m.add_int_var(2, 2);
        m.add_ge(&MipExpr::var(x, 1), 2);
        assert!(!m.follows(&mut Held::of(vec![1, 2])), "the row");
        assert!(!m.follows(&mut Held::of(vec![2, 1])), "the domain");
        assert!(!m.follows(&mut Held::of(vec![2, 2, 0])), "more values than columns");
        assert!(!m.follows(&mut Held::of(vec![i64::MAX, 2])), "a value no solver should send");
        assert!(m.follows(&mut Held::of(vec![2, 2])));
        let mut short = Held::of(vec![3]);
        assert!(m.follows(&mut short), "a column with one value left gets it");
        assert_eq!(short.values, [3, 2]);
    }

    /// A sum and a product are carried on like a threshold: their columns get what they come to.
    #[test]
    fn a_held_solution_goes_on_through_sums_and_products() {
        let mut m = IntModel::new();
        let (x, y, z) = (m.add_int_var(0, 4), m.add_int_var(0, 4), m.add_binary_var());
        let mut sum = MipExpr::var(x, 2);
        sum.add_term(y, 1);
        sum.add_constant(3);
        let total = m.add_sum_var(&sum);
        let product = m.add_mccormick_product(z, &sum);
        // 2x + y + 3 is between 3 and 15: the product is 3z + w with a new column w = z * (2x + y).
        assert_eq!(product.terms, [(z, 3), (total + 1, 1)]);
        for (values, sum_is, w_is) in [([1, 2, 1], 7, 4), ([4, 0, 0], 11, 0), ([0, 0, 1], 3, 0), ([4, 4, 1], 15, 12)] {
            let mut held = Held::of(values.to_vec());
            assert!(m.follows(&mut held), "{values:?}");
            assert_eq!(held.values[3..], [sum_is, w_is], "{values:?}");
        }
        // And the solver has the same values for the same columns.
        assert!(cpsat::solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
        let mut sol = Vec::new();
        for (col, value) in [(x, 4), (y, 4), (z, 1)] {
            m.set_temp_col_bounds(col, value, value);
        }
        assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible);
        assert_eq!(sol, [4, 4, 1, 15, 12]);
        // A product with a factor that has one value is that value times the column, and no new column.
        let fixed = m.add_int_var(5, 5);
        assert_eq!(m.add_mccormick_product(z, &MipExpr::var(fixed, 2)).terms, [(z, 10)]);
    }

    /// Where nothing says which value a new column takes, the answer is no: the solver is asked instead.
    #[test]
    fn a_column_follows_only_where_its_value_is_known() {
        let mut m = IntModel::new();
        m.add_binary_var();
        let mut held = Held::of(vec![1]);
        let free = m.add_binary_var();
        assert!(!m.follows(&mut held));
        assert_eq!(held.values, [1]);
        m.set_col_bounds(free, 1, 1);
        assert!(m.follows(&mut held));
        assert_eq!(held.values, [1, 1]);
        m.add_int_var(300, 300);
        assert!(m.follows(&mut held));
        assert_eq!(held.values, [1, 1, 300]);
    }

    /// A domain that narrows after a solution was held is held against it too, and a model without any solution
    /// follows nothing.
    #[test]
    fn a_domain_that_narrows_later_is_seen() {
        let mut m = IntModel::new();
        let (x, y) = (m.add_binary_var(), m.add_binary_var());
        let mut held = Held::of(vec![1, 0]);
        assert!(m.follows(&mut held));
        m.set_col_bounds(y, 0, 0);
        assert!(m.follows(&mut held));
        m.set_col_bounds(x, 0, 0);
        assert!(!m.follows(&mut held));

        let mut none = IntModel::new();
        let z = none.add_binary_var();
        let mut held = Held::of(vec![1]);
        assert!(none.follows(&mut held));
        none.add_ge(&MipExpr::var(z, 1), 2);
        assert!(!none.follows(&mut held));
    }

    fn value(e: &MipExpr, sol: &[i64]) -> i64 {
        e.constant + e.terms.iter().map(|&(c, a)| a * sol[c as usize]).sum::<i64>()
    }

    /// One model through its life on the helper: columns, rows and bounds that arrive after the first solve.
    #[test]
    fn the_helper_follows_a_model_as_it_grows() {
        assert!(cpsat::solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
        for presolve in [true, false] {
            let mut m = IntModel::new();
            let mut sol = Vec::new();
            let x = m.add_int_var(0, 5);
            let y = m.add_int_var(0, 5);
            let mut sum = MipExpr::var(x, 1);
            sum.add_term(y, 1);
            m.add_ge(&sum, 7);
            assert_eq!(m.solve(SolveLimits::default(), presolve, &mut sol), SolveResult::Feasible);
            assert!(sol.len() == 2 && value(&sum, &sol) >= 7);

            // Bounds for one solve, then back.
            m.set_temp_col_bounds(x, 0, 1);
            assert_eq!(m.solve(SolveLimits::default(), presolve, &mut sol), SolveResult::Infeasible);
            m.set_temp_col_bounds(x, 0, 5);

            // A row and a column added after the model went over.
            let mut diff = MipExpr::var(x, 1);
            diff.add_term(y, -1);
            m.add_eq(&diff, 1);
            let b = m.reify_ge(&MipExpr::var(y, 1), 4);
            assert_eq!(m.solve(SolveLimits::default(), presolve, &mut sol), SolveResult::Feasible);
            assert!(sol.len() == 3 && value(&sum, &sol) >= 7 && value(&diff, &sol) == 1);
            assert_eq!(sol[b as usize] == 1, sol[y as usize] >= 4);

            // Bounds wider than the domain do not widen it; an empty intersection has no solution.
            m.set_temp_col_bounds(b, 0, 0);
            assert_eq!(m.solve(SolveLimits::default(), presolve, &mut sol), SolveResult::Feasible);
            assert_eq!((sol[x as usize], sol[y as usize]), (4, 3));
            m.set_col_bounds(y, 4, 5);
            m.set_temp_col_bounds(y, 0, 9);
            assert_eq!(m.solve(SolveLimits::default(), presolve, &mut sol), SolveResult::Infeasible);
            m.set_temp_col_bounds(b, 0, 1);
            assert_eq!(m.solve(SolveLimits::default(), presolve, &mut sol), SolveResult::Feasible);
            assert_eq!((sol[x as usize], sol[y as usize], sol[b as usize]), (5, 4, 1));
            assert!(m.effort_used >= 0.0);
        }
    }

    #[test]
    fn models_on_one_helper_stay_apart() {
        assert!(cpsat::solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
        let mut sol = Vec::new();
        let mut models: Vec<IntModel> = (0..3)
            .map(|k| {
                let mut m = IntModel::new();
                let x = m.add_int_var(0, 9);
                m.add_eq(&MipExpr::var(x, 1), k);
                m
            })
            .collect();
        for round in 0..2 {
            for (k, m) in models.iter_mut().enumerate() {
                assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible, "round {round}");
                assert_eq!(sol, vec![k as i64]);
            }
            // A dropped model is forgotten by the helper, and the others are still there.
            models.remove(0);
            let mut m = IntModel::new();
            let x = m.add_int_var(0, 9);
            m.add_eq(&MipExpr::var(x, 1), 9);
            assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible);
            assert_eq!(sol, vec![9]);
            models.insert(0, IntModel::new());
            let x = models[0].add_int_var(0, 9);
            models[0].add_eq(&MipExpr::var(x, 1), 0);
        }
    }

    /// A list works at whichever worker is free when its turn comes, so its model is solved by one helper after
    /// another. A helper gets the whole model when it first solves it; when the model comes back to it, it gets what
    /// the model has gained since and the bounds that are no longer as it has them. A model that is dropped is
    /// dropped by every helper that has it, each with its next solve.
    #[test]
    fn a_model_goes_from_helper_to_helper() {
        assert!(cpsat::solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
        let mut sol = Vec::new();
        let mut m = IntModel::new();
        let x = m.add_int_var(0, 5);
        let y = m.add_int_var(0, 5);
        let mut sum = MipExpr::var(x, 1);
        sum.add_term(y, 1);
        m.add_ge(&sum, 7);
        assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible);

        // The thread leaves its worker, and solves next at one whose helper has not seen the model. In between the
        // model gains a row, and a bound is set for one solve.
        let first = cpsat::hand_back();
        assert!(cpsat::still_to_drop(&first).is_some(), "the first solve started a helper");
        m.add_le(&MipExpr::var(x, 1), 2);
        m.set_temp_col_bounds(y, 0, 4);
        assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Infeasible);
        let second = cpsat::hand_back();

        // Back at the first helper, which has neither the row nor the bound.
        cpsat::take_over(first);
        assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Infeasible);
        m.set_temp_col_bounds(y, 0, 5);
        assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible);
        assert_eq!((sol[x as usize], sol[y as usize]), (2, 5));
        let first = cpsat::hand_back();

        // And at the second again, which has the bound as it was for its last solve.
        cpsat::take_over(second);
        assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible);
        assert_eq!((sol[x as usize], sol[y as usize]), (2, 5));

        // Both helpers hold the model. Each is told to drop it with its next solve.
        drop(m);
        let second = cpsat::hand_back();
        assert_eq!((cpsat::still_to_drop(&first), cpsat::still_to_drop(&second)), (Some(1), Some(1)));
        cpsat::take_over(second);
        let mut other = IntModel::new();
        let z = other.add_int_var(3, 3);
        other.add_ge(&MipExpr::var(z, 1), 0);
        assert_eq!(other.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible);
        assert_eq!(sol, vec![3]);
        let second = cpsat::hand_back();
        assert_eq!((cpsat::still_to_drop(&first), cpsat::still_to_drop(&second)), (Some(1), Some(0)));
    }

    /// The helper of a task that panics is not left to the worker. The panic may have come while the helper's next
    /// request was being put together, and the helper would then hold what the engine no longer has on record.
    #[test]
    fn the_helper_of_a_task_that_panics_is_stopped() {
        assert!(cpsat::solver_available(), "the CP-SAT helper must start (set STANDINGS_PYTHON)");
        let solve = || {
            let mut sol = Vec::new();
            let mut m = IntModel::new();
            let x = m.add_int_var(0, 5);
            m.add_ge(&MipExpr::var(x, 1), 4);
            assert_eq!(m.solve(SolveLimits::default(), true, &mut sol), SolveResult::Feasible);
            cpsat::helper_of_this_thread().expect("a solve leaves the thread with a helper")
        };
        // On a thread of its own: this one may have a helper from the question whether the solver can be used.
        std::thread::spawn(move || {
            let workers = crate::turns::Workers::new(1, 4);
            let first = workers.run(0, solve);
            assert_eq!(workers.run(1, solve), first, "a worker keeps its helper from task to task");
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                workers.run(2, || {
                    assert_eq!(solve(), first);
                    panic!("for the test");
                })
            }));
            assert!(panicked.is_err() && !cpsat::runs(first), "the helper of the task that panicked is stopped");
            let next = workers.run(3, solve);
            assert!(next != first && cpsat::runs(next), "the next task has a helper of its own");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_pinned_version_is_the_one_in_the_requirements_file() {
        assert_eq!(include_str!("../requirements.txt").trim(), format!("ortools=={}", cpsat::ORTOOLS_VERSION));
    }

    #[test]
    fn scaled_sums_merge_by_column() {
        let mut a = MipExpr::var(1, 2);
        a.add_term(3, 5);
        let mut b = MipExpr::var(0, 1);
        b.add_term(3, -5);
        b.add_constant(7);
        a.add_scaled(&b, 1);
        assert_eq!((a.constant, a.terms.clone()), (7, vec![(0, 1), (1, 2)]));
        assert_eq!(MipExpr::cross_diff(&a, 4, &b, 6).terms, vec![(0, -1), (1, 4), (3, 15)]);
    }
}
