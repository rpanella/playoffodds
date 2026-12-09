//! OR-tools CP-SAT, reached through a helper process (`cpsat_helper.py`, which is built into this binary; the
//! requests are described at its head).
//!
//! A thread that solves has one helper. Within a run the helper belongs to a worker (`turns`): the thread that takes
//! the worker takes its helper over, and hands it back when it leaves the worker, so a run starts no more helpers
//! than it has workers. A thread that solves outside a run starts a helper of its own and keeps it.
//!
//! A helper keeps the models it has been sent. A model goes over once to each helper that solves it, and after that
//! only its new columns, its new rows and the bounds that changed.
//!
//! The helper runs under the Python named by `STANDINGS_PYTHON`, or else `python3` or `python` from the path. It
//! must have the OR-tools version this engine was tested with, and checks that itself when it starts.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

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
    /// A request has gone out and its answer has not been read. A helper that is left like that (the thread
    /// panicked in between) would hand the next request the answer to this one, so it is not used again.
    asked: bool,
}

/// What the helpers hold of one model. A model goes to every helper that solves it: its list works at whichever
/// worker is free when its turn comes, and each worker has its own helper. A model only gains columns and rows, so
/// a helper that has seen it is sent what it has gained since, and the bounds that are not as that helper has them.
#[derive(Default)]
pub(crate) struct Remote {
    held: Vec<Held>,
}

/// What one helper holds of a model.
struct Held {
    /// The helper's `uid`.
    helper: u64,
    model: u32,
    rows: usize,
    /// The bounds of each column as the helper has them.
    bounds: Vec<(i64, i64)>,
}

/// The helper of a worker that no thread works at, if the worker has started one.
#[derive(Default)]
pub(crate) struct Parked(Option<Helper>);

/// Gives the calling thread the helper of the worker it takes. A worker that has started none leaves the thread
/// what it has, which is nothing unless it solved before it took the worker.
pub(crate) fn take_over(parked: Parked) {
    if parked.0.is_some() {
        HELPER.with(|cell| *cell.borrow_mut() = parked.0);
    }
}

/// Takes the calling thread's helper from it, for the worker it leaves. A helper that still owes an answer is
/// stopped and not handed on. Neither is the helper of a thread that leaves its worker because its task panicked:
/// the panic may have come while the next request was being put together, with the models to drop already taken
/// off their list and the record of what the helper holds already brought up to date, and the helper would then
/// hold what the engine no longer has on record for it. The worker's next task starts a helper of its own.
pub(crate) fn hand_back() -> Parked {
    Parked(HELPER.with(|cell| cell.borrow_mut().take()).filter(|helper| !helper.asked && !std::thread::panicking()))
}

/// For a test: which helper the calling thread has, and whether a helper is still running.
#[cfg(test)]
pub(crate) fn helper_of_this_thread() -> Option<u64> {
    HELPER.with(|cell| cell.borrow().as_ref().map(|helper| helper.uid))
}

#[cfg(test)]
pub(crate) fn runs(helper: u64) -> bool {
    dropped().contains_key(&helper)
}

/// For a test: how many dropped models the helper is still to be told of. `None`: there is no helper.
#[cfg(test)]
pub(crate) fn still_to_drop(parked: &Parked) -> Option<usize> {
    parked.0.as_ref().map(|helper| dropped().get(&helper.uid).map_or(0, Vec::len))
}

thread_local! {
    static HELPER: RefCell<Option<Helper>> = const { RefCell::new(None) };
}

static NEXT_UID: AtomicU64 = AtomicU64::new(1);
/// The helper that was started to see whether the solver can be used (`solver_available`), until a thread needs one.
/// Whoever asks first is not the one who solves first: the thread that puts a run's output together asks, and a
/// worker solves. Left with the thread that asked, the helper would stand idle beside the workers' own.
static SPARE: Mutex<Option<Helper>> = Mutex::new(None);

fn spare() -> MutexGuard<'static, Option<Helper>> {
    SPARE.lock().unwrap_or_else(PoisonError::into_inner)
}
/// For each helper that runs: the models it holds that the engine has dropped since the helper last solved. A model
/// is dropped on whichever thread its list ends, and a helper that holds a copy of it may be at another thread's
/// worker then, so the helper is told with its next solve.
static DROPPED: Mutex<BTreeMap<u64, Vec<u32>>> = Mutex::new(BTreeMap::new());

fn dropped() -> MutexGuard<'static, BTreeMap<u64, Vec<u32>>> {
    DROPPED.lock().unwrap_or_else(PoisonError::into_inner)
}
static AVAILABLE: OnceLock<bool> = OnceLock::new();
/// What a program should tell whoever runs it, beside its output: that there is no solver, and why. It is not
/// printed where it comes up. A command's error stream is read as one error when the command fails, so the
/// command says these when it knows how it ended (`notices`).
static NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The notices that have come up since they were last asked for.
pub fn notices() -> Vec<String> {
    std::mem::take(&mut *NOTICES.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Whether the solver can be used: a helper starts and has the right OR-tools version. Without it the engine
/// answers by search alone.
pub fn solver_available() -> bool {
    *AVAILABLE.get_or_init(|| {
        if HELPER.with(|cell| cell.borrow().is_some()) {
            return true;
        }
        match Helper::start() {
            Ok(started) => {
                *spare() = Some(started);
                true
            }
            Err(why) => {
                NOTICES.lock().unwrap_or_else(PoisonError::into_inner).push(format!("no solver, answering by search alone ({why})"));
                false
            }
        }
    })
}

/// How many helpers this process has started so far. For the test that a run starts no more of them than it has
/// workers.
#[doc(hidden)]
pub fn helpers_started() -> u64 {
    NEXT_UID.load(Ordering::Relaxed) - 1
}

/// The OR-tools version, when the solver can be used.
pub fn solver_version() -> Option<&'static str> {
    solver_available().then_some(ORTOOLS_VERSION)
}

impl Helper {
    /// Starts a helper. An error says what was tried and how each try ended.
    fn start() -> Result<Self, String> {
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
                let uid = NEXT_UID.fetch_add(1, Ordering::Relaxed);
                dropped().insert(uid, Vec::new());
                return Ok(Self {
                    uid,
                    child,
                    stdin,
                    stdout,
                    next_model: 0,
                    message: String::new(),
                    line: String::new(),
                    asked: false,
                });
            }
            tried.push(format!("`{python}`: {}", hello.trim_end()));
            drop(stdin);
            let _ = child.wait();
        }
        Err(tried.join("; "))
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
        let at = match remote.held.iter().position(|held| held.helper == self.uid) {
            Some(at) => at,
            None => {
                // The first solve of the model by this helper. What a helper that has stopped held of it is no
                // use to anyone.
                let running = dropped();
                remote.held.retain(|held| running.contains_key(&held.helper));
                drop(running);
                remote.held.push(Held { helper: self.uid, model: self.next_model, rows: 0, bounds: Vec::new() });
                self.next_model += 1;
                remote.held.len() - 1
            }
        };
        let remote = &mut remote.held[at];
        let id = remote.model;
        let msg = &mut self.message;
        msg.clear();
        // The models this helper still holds for nobody.
        if let Some(models) = dropped().get_mut(&self.uid) {
            for model in models.drain(..) {
                let _ = writeln!(msg, "D {model}");
            }
        }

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
        self.asked = true;
        self.stdin.write_all(msg.as_bytes()).map_err(lost)?;
        self.stdin.flush().map_err(lost)?;
        self.line.clear();
        if self.stdout.read_line(&mut self.line).map_err(lost)? == 0 {
            return Err(Failure::Lost("the CP-SAT helper stopped".to_string()));
        }
        self.asked = false;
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
        dropped().remove(&self.uid);
        // The helper stops when its stdin closes; it is killed in case it is in the middle of a solve.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The calling thread's helper, started if it has none. An error says why it did not start.
fn ensure(slot: &mut Option<Helper>) -> Result<&mut Helper, String> {
    if slot.is_none() {
        let waiting = spare().take();
        *slot = Some(match waiting {
            Some(waiting) => waiting,
            None => Helper::start()?,
        });
    }
    Ok(slot.as_mut().expect("the slot was filled above"))
}

/// Why a helper did not answer a solve.
enum Failure {
    /// The helper stopped or answered nonsense. A new helper may do better.
    Lost(String),
    /// The helper refused the model. Another helper would refuse it too.
    Refused(String),
}

/// Solves the model `rows` under `bounds` (one pair for each column) and returns the result with the deterministic
/// time the solve used. Where there is no solver (`solver_available`) the result is `Unknown`. An error says why the
/// solver that is there could not be asked: this thread's helper did not start, failed twice, or refused the model.
/// That is a fault of this solve and not a run without a solver: the other workers' helpers go on.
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
        let mut lost_once = false;
        loop {
            let helper = ensure(&mut slot).map_err(|why| format!("the CP-SAT helper could not be started: {why}"))?;
            match helper.solve(remote, rows, bounds, preferred, limits, presolve, out) {
                Ok(answer) => return Ok(answer),
                Err(Failure::Refused(why)) => {
                    *slot = None;
                    return Err(format!("the CP-SAT helper refused the model: {why}"));
                }
                Err(Failure::Lost(why)) => {
                    *slot = None;
                    if lost_once {
                        return Err(format!("the CP-SAT helper failed twice on one solve: {why}"));
                    }
                    lost_once = true;
                }
            }
        }
    })
}

/// Notes for each helper that holds the model that it can drop it. The helper is told with its next solve.
pub(crate) fn forget(remote: &Remote) {
    if remote.held.is_empty() {
        return;
    }
    let mut running = dropped();
    for held in &remote.held {
        if let Some(models) = running.get_mut(&held.helper) {
            models.push(held.model);
        }
    }
}
