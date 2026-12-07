//! OR-tools CP-SAT, reached through a helper process (`cpsat_helper.py`, which is built into this binary; the
//! requests are described at its head).
//!
//! Each thread that solves starts one helper and keeps it. A helper keeps the models it has been sent, so a model
//! goes over once, and after that only its new columns, its new rows and the bounds that changed.
//!
//! The helper runs under the Python named by `STANDINGS_PYTHON`, or else `python3` or `python` from the path. It
//! must have the OR-tools version this engine was tested with, and checks that itself when it starts.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{Row, SolveLimits, SolveResult};

/// The OR-tools version the engine is tested with. Another version may search differently, so the helper refuses
/// to start on one.
pub const ORTOOLS_VERSION: &str = "9.15.6755";

const HELPER_SCRIPT: &str = include_str!("cpsat_helper.py");

struct Helper {
    /// Never 0, and different for every helper this process starts.
    uid: u64,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_model: u32,
    message: String,
    line: String,
}

/// What a helper holds of one model.
#[derive(Default)]
pub(crate) struct Remote {
    /// The helper's `uid`; 0 while no helper has the model.
    helper: u64,
    model: u32,
    rows: usize,
    /// The bounds of each column as the helper has them.
    bounds: Vec<(i64, i64)>,
}

thread_local! {
    static HELPER: RefCell<Option<Helper>> = const { RefCell::new(None) };
}

static NEXT_UID: AtomicU64 = AtomicU64::new(1);
static AVAILABLE: OnceLock<bool> = OnceLock::new();

/// Whether the solver can be used: a helper starts and has the right OR-tools version. Without it the engine
/// answers by search alone.
pub fn solver_available() -> bool {
    *AVAILABLE.get_or_init(|| HELPER.with(|cell| ensure(&mut cell.borrow_mut()).is_some()))
}

/// The OR-tools version, when the solver can be used.
pub fn solver_version() -> Option<&'static str> {
    solver_available().then_some(ORTOOLS_VERSION)
}

impl Helper {
    fn start() -> Option<Self> {
        let named = std::env::var("STANDINGS_PYTHON").ok().filter(|p| !p.is_empty());
        let candidates: Vec<String> = match named {
            Some(python) => vec![python],
            None => vec!["python3".to_string(), "python".to_string()],
        };
        let mut tried = Vec::new();
        for python in candidates {
            let spawned = Command::new(&python)
                .arg("-c")
                .arg(HELPER_SCRIPT)
                .arg(ORTOOLS_VERSION)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn();
            let mut child = match spawned {
                Ok(child) => child,
                Err(error) => {
                    tried.push(format!("`{python}`: {error}"));
                    continue;
                }
            };
            let stdin = child.stdin.take().expect("the helper's stdin is piped");
            let mut stdout = BufReader::new(child.stdout.take().expect("the helper's stdout is piped"));
            let mut hello = String::new();
            if stdout.read_line(&mut hello).is_ok() && hello.trim_end() == format!("ok {ORTOOLS_VERSION}") {
                return Some(Self {
                    uid: NEXT_UID.fetch_add(1, Ordering::Relaxed),
                    child,
                    stdin,
                    stdout,
                    next_model: 0,
                    message: String::new(),
                    line: String::new(),
                });
            }
            tried.push(format!("`{python}`: {}", hello.trim_end()));
            drop(stdin);
            let _ = child.wait();
        }
        eprintln!("standings: no solver, answering by search alone ({})", tried.join("; "));
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn solve(
        &mut self,
        remote: &mut Remote,
        rows: &[Row],
        bounds: &[(i64, i64)],
        preferred: &[(i32, bool)],
        limits: SolveLimits,
        presolve: bool,
        out: &mut Vec<i64>,
    ) -> Result<(SolveResult, f64), Failure> {
        if remote.helper != self.uid {
            *remote = Remote { helper: self.uid, model: self.next_model, rows: 0, bounds: Vec::new() };
            self.next_model += 1;
        }
        let id = remote.model;
        let msg = &mut self.message;
        msg.clear();

        // Bounds that changed among the columns the helper has.
        let mut changed = String::new();
        for (col, (&now, was)) in bounds.iter().zip(remote.bounds.iter_mut()).enumerate() {
            if now != *was {
                let _ = write!(changed, " {col} {} {}", now.0, now.1);
                *was = now;
            }
        }
        // New columns and new rows.
        let mut text = String::new();
        for &(lo, hi) in &bounds[remote.bounds.len()..] {
            let _ = writeln!(text, "variables{{domain:[{lo},{hi}]}}");
        }
        remote.bounds.extend_from_slice(&bounds[remote.bounds.len()..]);
        for row in &rows[remote.rows..] {
            text.push_str("constraints{linear{vars:[");
            for (i, &(col, _)) in row.terms.iter().enumerate() {
                let _ = write!(text, "{}{col}", if i > 0 { "," } else { "" });
            }
            text.push_str("]coeffs:[");
            for (i, &(_, coeff)) in row.terms.iter().enumerate() {
                let _ = write!(text, "{}{coeff}", if i > 0 { "," } else { "" });
            }
            let _ = writeln!(text, "]domain:[{},{}]}}}}", row.lo, row.hi);
        }
        remote.rows = rows.len();

        if !text.is_empty() {
            let _ = writeln!(msg, "A {id} {}", text.len());
            msg.push_str(&text);
        }
        if !changed.is_empty() {
            let _ = writeln!(msg, "B {id}{changed}");
        }
        let limit = |l: Option<f64>| l.map_or("-".to_string(), |v| format!("{v:e}"));
        let _ = write!(msg, "S {id} {} {} {}", u8::from(presolve), limit(limits.effort), limit(limits.seconds));
        for &(col, low) in preferred {
            let (lo, hi) = bounds[col as usize];
            let _ = write!(msg, " {col} {}", if low { lo } else { hi });
        }
        msg.push('\n');

        let lost = |error: io::Error| Failure::Lost(error.to_string());
        self.stdin.write_all(msg.as_bytes()).map_err(lost)?;
        self.stdin.flush().map_err(lost)?;
        self.line.clear();
        if self.stdout.read_line(&mut self.line).map_err(lost)? == 0 {
            return Err(Failure::Lost("the CP-SAT helper stopped".to_string()));
        }
        if let Some(reason) = self.line.strip_prefix("E ") {
            // The helper could not take the model: a fault in the code that built it. It has stopped.
            return Err(Failure::Refused(reason.trim_end().to_string()));
        }
        let bad = || Failure::Lost("an answer of the CP-SAT helper does not parse".to_string());
        let mut fields = self.line.split_ascii_whitespace();
        let status: u8 = fields.next().and_then(|f| f.parse().ok()).ok_or_else(bad)?;
        let effort: f64 = fields.next().and_then(|f| f.parse().ok()).ok_or_else(bad)?;
        let count: usize = fields.next().and_then(|f| f.parse().ok()).ok_or_else(bad)?;
        let result = match status {
            0 => SolveResult::Unknown,
            3 => SolveResult::Infeasible,
            2 | 4 => {
                out.clear();
                for field in fields {
                    out.push(field.parse().map_err(|_| bad())?);
                }
                if out.len() != count || count != bounds.len() {
                    return Err(bad());
                }
                SolveResult::Feasible
            }
            _ => return Err(bad()),
        };
        Ok((result, effort))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // The helper stops when its stdin closes; it is killed in case it is in the middle of a solve.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ensure(slot: &mut Option<Helper>) -> Option<&mut Helper> {
    if slot.is_none() {
        *slot = Helper::start();
    }
    slot.as_mut()
}

/// Starts this thread's helper if it has none.
pub(crate) fn start_helper() {
    if solver_available() {
        HELPER.with(|cell| {
            ensure(&mut cell.borrow_mut());
        });
    }
}

/// Why a helper did not answer a solve.
enum Failure {
    /// The helper stopped or answered nonsense. A new helper may do better.
    Lost(String),
    /// The helper refused the model. Another helper would refuse it too.
    Refused(String),
}

/// Solves the model `rows` under `bounds` (one pair for each column) and returns the result with the deterministic
/// time the solve used. Without a helper the result is `Unknown`. An error says why the solver could not be asked:
/// its helper failed twice, or refused the model.
pub(crate) fn solve(
    remote: &mut Remote,
    rows: &[Row],
    bounds: &[(i64, i64)],
    preferred: &[(i32, bool)],
    limits: SolveLimits,
    presolve: bool,
    out: &mut Vec<i64>,
) -> Result<(SolveResult, f64), String> {
    if !solver_available() {
        return Ok((SolveResult::Unknown, 0.0));
    }
    HELPER.with(|cell| {
        let mut slot = cell.borrow_mut();
        // A helper that stops in the middle of a request is replaced once, and the model is sent again.
        for attempt in 0..2 {
            let Some(helper) = ensure(&mut slot) else {
                break;
            };
            match helper.solve(remote, rows, bounds, preferred, limits, presolve, out) {
                Ok(answer) => return Ok(answer),
                Err(Failure::Refused(why)) => {
                    *slot = None;
                    return Err(format!("the CP-SAT helper refused the model: {why}"));
                }
                Err(Failure::Lost(why)) => {
                    *slot = None;
                    if attempt == 1 {
                        return Err(format!("the CP-SAT helper failed twice on one solve: {why}"));
                    }
                }
            }
        }
        Err("the CP-SAT helper could not be started again".to_string())
    })
}

/// Tells this thread's helper to drop the model, if it is the one that has it.
pub(crate) fn forget(remote: &Remote) {
    if remote.helper == 0 {
        return;
    }
    let _ = HELPER.try_with(|cell| {
        if let Ok(mut slot) = cell.try_borrow_mut()
            && let Some(helper) = slot.as_mut()
            && helper.uid == remote.helper
            && helper.stdin.write_all(format!("D {}\n", remote.model).as_bytes()).is_err()
        {
            *slot = None;
        }
    });
}
