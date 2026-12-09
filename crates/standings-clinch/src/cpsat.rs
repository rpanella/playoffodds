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
//!
//! A helper stops as soon as its input stream ends, whatever it is doing. The engine ends the stream to stop a
//! helper, and the stream ends by itself when the engine is gone, so a helper never outlives the engine or goes on
//! with a solve that nobody waits for; and that reaches the Python that solves even where a launcher or a wrapper
//! stands between it and the process the engine started. Each of a helper's three streams has a thread of its own
//! here. So a request never holds the engine up while it is written, and its answer is waited for only so long
//! (`silent_after`), counted from before the request is sent: a helper that hangs does not hold its list for ever.
//! And what a helper writes to its error stream never reaches this process's own: it goes into the reason when the
//! helper fails, and into a notice otherwise.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::model::{Row, SolveLimits, SolveResult};

/// The OR-tools version the engine is tested with. Another version may search differently, so the helper refuses
/// to start on one.
pub const ORTOOLS_VERSION: &str = "9.15.6755";

const HELPER_SCRIPT: &str = include_str!("cpsat_helper.py");

struct Helper {
    /// Never 0, and different for every helper this process starts.
    uid: u64,
    child: Child,
    /// All of the helper, for stopping it.
    whole: whole::Whole,
    /// The requests go to a thread that writes them to the helper, so that a helper that does not read holds up
    /// that thread and not the engine. Dropped to end the helper's input stream, which stops the helper.
    requests: Option<Sender<String>>,
    /// The lines the helper writes, read by a thread of their own so that the wait for one can end.
    answers: Receiver<String>,
    /// What the helper writes to its error stream.
    said: Arc<Said>,
    next_model: u32,
    message: String,
    /// A request has gone out and its answer has not been read. A helper that is left like that (the thread
    /// panicked in between) would hand the next request the answer to this one, so it is not used again.
    asked: bool,
}

/// What a helper has written to its error stream and nobody has taken yet, read by a thread of its own, and
/// whether the stream has ended.
#[derive(Default)]
struct Said {
    text: Mutex<Vec<u8>>,
    ended: AtomicBool,
}

impl Said {
    /// No more is kept than a reason has room for; the rest is read and dropped.
    const ROOM: usize = 2048;

    /// Reads `stream` to its end on a thread of its own.
    fn of(mut stream: impl Read + Send + 'static) -> Arc<Self> {
        let said = Arc::new(Self::default());
        let kept = Arc::clone(&said);
        thread::spawn(move || {
            let mut some = [0u8; 512];
            while let Ok(read @ 1..) = stream.read(&mut some) {
                let mut text = kept.text.lock().unwrap_or_else(PoisonError::into_inner);
                let room = Self::ROOM.saturating_sub(text.len()).min(read);
                text.extend_from_slice(&some[..room]);
            }
            kept.ended.store(true, Ordering::Release);
        });
        said
    }

    /// What was written and not yet taken, as a clause for a reason or a notice, or nothing. `settle` is how long
    /// to wait for the stream to end first: for a helper that has just been stopped, so that its last words are
    /// in; and a moment for one that runs, since what it wrote before its last answer may still be on its way.
    fn take(&self, settle: Duration) -> String {
        let patience = Instant::now() + settle;
        while !self.ended.load(Ordering::Acquire) && Instant::now() < patience {
            thread::sleep(Duration::from_millis(5));
        }
        let text = std::mem::take(&mut *self.text.lock().unwrap_or_else(PoisonError::into_inner));
        let text = String::from_utf8_lossy(&text);
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() { String::new() } else { format!(" (it wrote: {})", words.join(" ")) }
    }
}

/// The lines of `stream`, each as it is read, from a thread of their own. The channel ends when the stream does.
fn lines_of(stream: impl Read + Send + 'static) -> Receiver<String> {
    let (lines, read) = mpsc::channel();
    thread::spawn(move || {
        let mut stream = BufReader::new(stream);
        loop {
            let mut line = String::new();
            if !stream.read_line(&mut line).is_ok_and(|read| read > 0) || lines.send(line).is_err() {
                break;
            }
        }
    });
    read
}

/// Writes what it is sent to `stream`, on a thread of its own, and closes the stream when the sender is dropped or
/// the stream no longer takes anything.
fn writer_to(mut stream: impl std::io::Write + Send + 'static) -> Sender<String> {
    let (requests, sent) = mpsc::channel::<String>();
    thread::spawn(move || {
        for request in sent {
            if stream.write_all(request.as_bytes()).and_then(|()| stream.flush()).is_err() {
                break;
            }
        }
    });
    requests
}

/// All of a helper: the process the engine started, and whatever that starts in its turn. A launcher starts the
/// Python that solves and waits for it; a wrapper may start it and leave. So a helper is held as a whole from the
/// moment it starts, and stopping it stops all of it, whatever has become of the process the engine started: here as
/// the group of processes the helper is started in.
#[cfg(unix)]
mod whole {
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    pub(super) struct Whole;

    impl Whole {
        pub(super) fn start(command: &mut Command) -> std::io::Result<(Child, Self)> {
            command.process_group(0).spawn().map(|child| (child, Self))
        }

        pub(super) fn stop(&self, child: &mut Child) {
            unsafe extern "C" {
                fn kill(process: i32, signal: i32) -> i32;
            }
            // The group has the number of the process it was started with: the whole group, without appeal.
            // SAFETY: `kill` takes two numbers and touches nothing of this process.
            unsafe { kill(-(child.id() as i32), 9) };
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The same on Windows, where it is a job. A helper's job is made first; the helper is started suspended, put into
/// the job and only then let run, so everything it starts is in the job as well; and the job is ended to stop it. A
/// helper that cannot be put into its job is not started.
///
/// Before its first helper, this process puts itself into a job that the system ends when its last handle is closed,
/// and only this process has one. Everything this process starts is in that job from its first moment, so nothing
/// it started outlives it, whatever a helper is doing and wherever the engine was between starting a helper and
/// putting it into its own job.
///
/// That holds for the whole process and from the first try to start a helper, which is the question whether there
/// is a solver (`solver_available`), whatever the answer: a program that uses this crate and starts processes of its
/// own that are to outlive it has to start them before it asks, or not use the solver.
#[cfg(windows)]
mod whole {
    use std::ffi::c_void;
    use std::io::{Error, Result};
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use std::sync::OnceLock;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        minimum_working_set: usize,
        maximum_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(security: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, information: *const c_void, length: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtResumeProcess(process: *mut c_void) -> i32;
    }

    /// A job that the system ends, with every process in it, when its last handle is closed.
    fn new_job() -> Result<*mut c_void> {
        const KILL_ON_JOB_CLOSE: u32 = 0x2000;
        const EXTENDED_LIMITS: i32 = 9;
        let limits = ExtendedLimits { basic: BasicLimits { limit_flags: KILL_ON_JOB_CLOSE, ..BasicLimits::default() }, ..ExtendedLimits::default() };
        // SAFETY: the job is made here and handed a structure of the layout and the length the system expects for
        // this class of information; a job that cannot be set up is closed again.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(Error::last_os_error());
            }
            if SetInformationJobObject(job, EXTENDED_LIMITS, std::ptr::from_ref(&limits).cast(), size_of::<ExtendedLimits>() as u32) == 0 {
                let why = Error::last_os_error();
                CloseHandle(job);
                return Err(why);
            }
            Ok(job)
        }
    }

    /// Puts this process into a job of its own, once. The handle is kept for as long as the process lives: the end
    /// of the process is what closes it.
    fn hold_this_process() -> Result<()> {
        static HELD: OnceLock<std::result::Result<(), String>> = OnceLock::new();
        HELD.get_or_init(|| {
            let job = new_job().map_err(|why| why.to_string())?;
            // SAFETY: the job was just made, and the other handle is this process's own.
            if unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) } == 0 {
                let why = Error::last_os_error().to_string();
                // SAFETY: the job was made above and is closed here once.
                unsafe { CloseHandle(job) };
                return Err(why);
            }
            Ok(())
        })
        .clone()
        .map_err(|why| Error::other(format!("the engine could not put itself into a job, so its helpers would not end with it: {why}")))
    }

    /// The helper's job.
    pub(super) struct Whole(*mut c_void);

    // SAFETY: a handle to a job can be used from any thread.
    unsafe impl Send for Whole {}

    impl Whole {
        pub(super) fn start(command: &mut Command) -> Result<(Child, Self)> {
            const SUSPENDED: u32 = 0x4;
            hold_this_process()?;
            let whole = Self(new_job()?);
            let mut child = command.creation_flags(SUSPENDED).spawn()?;
            let process = child.as_raw_handle().cast::<c_void>();
            // SAFETY: the job is this helper's, made above, and the other handle is that of the child just started.
            if unsafe { AssignProcessToJobObject(whole.0, process) } == 0 {
                let why = Error::last_os_error();
                // It has not run an instruction yet, and it is not to run outside its job.
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::other(format!("the helper could not be put into its job: {why}")));
            }
            // SAFETY: the handle is that of the child, which is waiting to be let run.
            let status = unsafe { NtResumeProcess(process) };
            if status < 0 {
                // It is in its job and will never run: it is ended there, and the start has failed.
                whole.stop(&mut child);
                return Err(Error::other(format!("the helper could not be let run after it was put into its job (status {status:#010x})")));
            }
            Ok((child, whole))
        }

        pub(super) fn stop(&self, child: &mut Child) {
            // SAFETY: the handle is this helper's job, which stays open until the helper is dropped.
            unsafe { TerminateJobObject(self.0, 1) };
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    impl Drop for Whole {
        fn drop(&mut self) {
            // SAFETY: the handle was made by `new_job` and is closed here once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// And where there is neither: the process the engine started is all that can be stopped.
#[cfg(not(any(unix, windows)))]
mod whole {
    use std::process::{Child, Command};

    pub(super) struct Whole;

    impl Whole {
        pub(super) fn start(command: &mut Command) -> std::io::Result<(Child, Self)> {
            command.spawn().map(|child| (child, Self))
        }

        pub(super) fn stop(&self, child: &mut Child) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// How long a helper is waited for, in seconds: to say that it is ready; for the answer to a solve, a base and so
/// much for each unit of the effort the solve may use; and after the moment the run's stop was to cut a solve short.
/// The waits are long: a solve is slower on a loaded machine by more than its effort tells, and a helper that is
/// given up answers nothing. They are there so that a helper that hangs is not waited for without end.
static WAITS: Mutex<(f64, f64, f64, f64)> = Mutex::new((120.0, 120.0, 60.0, 30.0));

/// For a test: other waits (`WAITS`), in the same order.
#[doc(hidden)]
pub fn set_waits_for_test(ready: f64, base: f64, each_effort: f64, past_the_stop: f64) {
    *WAITS.lock().unwrap_or_else(PoisonError::into_inner) = (ready, base, each_effort, past_the_stop);
}

fn waits() -> (f64, f64, f64, f64) {
    *WAITS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn seconds(wait: f64) -> Duration {
    Duration::try_from_secs_f64(wait.clamp(0.0, 30.0 * 86_400.0)).unwrap_or(Duration::ZERO)
}

/// How long a solve with these limits is waited for, from before its request is sent to its answer, a helper that
/// has to be replaced on the way included; and whether that wait ends where the run's stop was to cut the solve
/// short. A solve without a limit of either kind is waited for as long as it takes.
fn silent_after(limits: SolveLimits) -> Option<(Duration, bool)> {
    let (_, base, each_effort, past_the_stop) = waits();
    let by_effort = limits.effort.map(|effort| base + each_effort * effort);
    let by_the_stop = limits.seconds.map(|left| left + past_the_stop);
    match (by_effort, by_the_stop) {
        (None, None) => None,
        (Some(wait), None) => Some((seconds(wait), false)),
        (None, Some(wait)) => Some((seconds(wait), true)),
        (Some(effort), Some(stop)) => Some((seconds(effort.min(stop)), stop <= effort)),
    }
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

/// For a test: the process of the calling thread's helper.
#[doc(hidden)]
pub fn helper_process() -> Option<u32> {
    HELPER.with(|cell| cell.borrow().as_ref().map(|helper| helper.child.id()))
}

/// For a test: a helper process as the engine starts one, with its three streams for the test to hold.
#[doc(hidden)]
pub fn helper_for_test() -> Option<Child> {
    Helper::candidates().into_iter().find_map(|python| Helper::command(&python).spawn().ok())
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
/// What a program should tell whoever runs it, beside its output: that there is no solver, and why; that a helper
/// was replaced or given up; what a helper wrote to its error stream. It is not printed where it comes up. A
/// command's error stream is read as one error when the command fails, so the command says these when it knows how
/// it ended (`notices`).
static NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Keeps a notice, once, and no more of them than anyone would read.
fn note(notice: String) {
    let mut notices = NOTICES.lock().unwrap_or_else(PoisonError::into_inner);
    if notices.len() < 16 && !notices.contains(&notice) {
        notices.push(notice);
    }
}

/// The notices that have come up since they were last asked for. Among them is what the helpers that still run
/// have written to their error streams: the one that was started to see whether there is a solver, and the calling
/// thread's own. (A helper of a run's worker is stopped when the run ends, and its words are a notice by then.)
pub fn notices() -> Vec<String> {
    let moment = Duration::from_millis(50);
    let mut wrote: Vec<String> = spare().iter().map(|helper| helper.said.take(moment)).collect();
    wrote.extend(HELPER.with(|cell| cell.borrow().as_ref().map(|helper| helper.said.take(moment))));
    for wrote in wrote.into_iter().filter(|wrote| !wrote.is_empty()) {
        note(format!("a CP-SAT helper wrote to its error stream{wrote}"));
    }
    std::mem::take(&mut *NOTICES.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Whether the solver can be used: a helper starts and has the right OR-tools version. Without it the engine
/// answers by search alone.
///
/// On Windows the first call ties every process that this process starts from then on to this process's life,
/// whatever the answer is (`whole`): helpers are not to outlive the engine, and the system keeps that promise for a
/// process as a whole. A program that starts a process of its own that is to live on starts it before this.
pub fn solver_available() -> bool {
    *AVAILABLE.get_or_init(|| {
        if HELPER.with(|cell| cell.borrow().is_some()) {
            return true;
        }
        match Helper::start(None) {
            Ok(started) => {
                *spare() = Some(started);
                true
            }
            Err(NotStarted { why, .. }) => {
                note(format!("no solver, answering by search alone ({why})"));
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
    /// The Pythons a helper is tried under, in order.
    fn candidates() -> Vec<String> {
        match std::env::var("STANDINGS_PYTHON").ok().filter(|p| !p.is_empty()) {
            Some(python) => vec![python],
            None => vec!["python3".to_string(), "python".to_string()],
        }
    }

    /// The helper under this Python, with its three streams for whoever starts it.
    fn command(python: &str) -> Command {
        let mut command = Command::new(python);
        command.arg("-c").arg(HELPER_SCRIPT).arg(ORTOOLS_VERSION).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }

    /// Starts a helper, which is waited for no longer than `until` to say that it is ready. An error says what was
    /// tried and how each try ended, and whether it was `until` that ended the wait for a helper that had not said
    /// anything yet: that is no failure to start, and it is told apart when the wait ends, not after the helper has
    /// been cleared away, which takes its own time.
    fn start(until: Option<Instant>) -> Result<Self, NotStarted> {
        let mut tried = Vec::new();
        for python in Self::candidates() {
            let (mut child, whole) = match whole::Whole::start(&mut Self::command(&python)) {
                Ok(started) => started,
                Err(error) => {
                    tried.push(format!("`{python}`: {error}"));
                    continue;
                }
            };
            let requests = writer_to(child.stdin.take().expect("the helper's stdin is piped"));
            let answers = lines_of(child.stdout.take().expect("the helper's stdout is piped"));
            let said = Said::of(child.stderr.take().expect("the helper's stderr is piped"));
            let ready = seconds(waits().0);
            let hello = answers.recv_timeout(until.map_or(ready, |until| ready.min(until.saturating_duration_since(Instant::now()))));
            if hello.as_ref().is_ok_and(|hello| hello.trim_end() == format!("ok {ORTOOLS_VERSION}")) {
                let uid = NEXT_UID.fetch_add(1, Ordering::Relaxed);
                dropped().insert(uid, Vec::new());
                return Ok(Self { uid, child, whole, requests: Some(requests), answers, said, next_model: 0, message: String::new(), asked: false });
            }
            let late = matches!(hello, Err(RecvTimeoutError::Timeout)) && until.is_some_and(|until| Instant::now() >= until);
            // It is not a helper: it is stopped as a helper is (`stop`), and what it wrote goes into the reason.
            drop(requests);
            whole.stop(&mut child);
            let wrote = said.take(Duration::from_millis(500));
            let hello = match &hello {
                Ok(hello) => hello.trim_end(),
                Err(RecvTimeoutError::Timeout) => "it did not say that it is ready",
                Err(RecvTimeoutError::Disconnected) => "it stopped without a word",
            };
            tried.push(format!("`{python}`: {hello}{wrote}"));
            if late {
                return Err(NotStarted { late, why: tried.join("; ") });
            }
        }
        Err(NotStarted { late: false, why: tried.join("; ") })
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
        wait: Option<(Instant, bool)>,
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

        let stopped = || Failure::Lost("the CP-SAT helper stopped".to_string());
        self.asked = true;
        // The request goes to the thread that writes it, so the wait below is for the helper to take it as well as
        // to answer it.
        let request = std::mem::take(&mut self.message);
        self.requests.as_ref().ok_or_else(stopped)?.send(request).map_err(|_| stopped())?;
        let line = match wait {
            None => self.answers.recv().map_err(|_| stopped())?,
            Some((until, at_the_stop)) => self.answers.recv_timeout(until.saturating_duration_since(Instant::now())).map_err(|ended| match ended {
                RecvTimeoutError::Disconnected => stopped(),
                RecvTimeoutError::Timeout => Failure::Silent { at_the_stop },
            })?,
        };
        self.asked = false;
        if let Some(reason) = line.strip_prefix("E ") {
            // The helper could not take the model: a fault in the code that built it. It has stopped.
            return Err(Failure::Refused(reason.trim_end().to_string()));
        }
        let bad = || Failure::Lost("an answer of the CP-SAT helper does not parse".to_string());
        let mut fields = line.split_ascii_whitespace();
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

impl Helper {
    /// Stops the helper, and gives what it wrote to its error stream that no one has taken yet, as a clause for the
    /// reason it is stopped for. The first time only: after that there is nothing to stop and nothing to take.
    fn stop(&mut self) -> String {
        let Some(requests) = self.requests.take() else {
            return String::new();
        };
        dropped().remove(&self.uid);
        // The end of its input stream is what stops the Python that solves, wherever it stands. Then everything
        // that is left of the helper is stopped, in case it is something else or does not look.
        drop(requests);
        self.whole.stop(&mut self.child);
        self.said.take(Duration::from_millis(500))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // What a helper wrote and no reason took along is a notice.
        let wrote = self.stop();
        if !wrote.is_empty() {
            note(format!("a CP-SAT helper wrote to its error stream{wrote}"));
        }
    }
}

/// Why there is no helper: what was tried, and whether the time it was given (`Helper::start`) ran out on a helper
/// that had not said anything yet.
struct NotStarted {
    late: bool,
    why: String,
}

/// The calling thread's helper, started if it has none, and then waited for no longer than `until`. An error says
/// why it did not start.
fn ensure(slot: &mut Option<Helper>, until: Option<Instant>) -> Result<&mut Helper, NotStarted> {
    if slot.is_none() {
        let waiting = spare().take();
        *slot = Some(match waiting {
            Some(waiting) => waiting,
            None => Helper::start(until)?,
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
    /// The helper did not answer in the time the solve is waited for (`silent_after`), which ended where the run's
    /// stop was to cut the solve short (`at_the_stop`) or before.
    Silent { at_the_stop: bool },
}

/// Solves the model `rows` under `bounds` (one pair for each column) and returns the result with the deterministic
/// time the solve used. Where there is no solver (`solver_available`) the result is `Unknown`. An error says why the
/// solver that is there could not be asked: this thread's helper did not start, failed twice, refused the model, or
/// did not answer in the time a solve is waited for. That is a fault of this solve and not a run without a solver:
/// the other workers' helpers go on.
///
/// The wait is one time for the whole of the solve: for a helper that has to be started for it, and for the one
/// that replaces a helper that stopped. A helper that has not answered by its end is stopped, and one that is not
/// ready by its end has not answered either. Where the wait ended at the run's stop, the solve is cut short here as
/// it would have been there: it answers nothing, and that is no fault.
///
/// A helper that stopped in the middle of a request is replaced once. What an attempt without an answer used of its
/// effort is not known, so all it could have used is counted, on every way out of the solve: an error comes with
/// the effort to count for it, as an answer does.
pub(crate) fn solve(
    remote: &mut Remote,
    rows: &[Row],
    bounds: &[(i64, i64)],
    preferred: &[(i32, bool)],
    limits: SolveLimits,
    presolve: bool,
    out: &mut Vec<i64>,
) -> Result<(SolveResult, f64), (String, f64)> {
    if !solver_available() {
        return Ok((SolveResult::Unknown, 0.0));
    }
    HELPER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let waited = silent_after(limits);
        let wait = waited.map(|(wait, at_the_stop)| (Instant::now() + wait, at_the_stop));
        // What one attempt may use of its effort, and what the attempts that gave no answer could have used.
        let allowance = limits.effort.unwrap_or(0.0);
        let mut lost = 0.0;
        // A helper that stops in the middle of a request is replaced once, and the model is sent again.
        let mut lost_once = false;
        loop {
            let failure = match ensure(&mut slot, wait.map(|(until, _)| until)) {
                Ok(helper) => match helper.solve(remote, rows, bounds, preferred, limits, presolve, out, wait) {
                    Ok((result, effort)) => return Ok((result, effort + lost)),
                    Err(failure) => failure,
                },
                // The wait ended on a helper that had not said it was ready. The solve was waited for and has no
                // answer; but its request never went out, so nothing is counted for this attempt, and what is known
                // of the start goes with the reason.
                Err(NotStarted { late: true, why }) => {
                    let why = format!("the CP-SAT helper did not answer a solve within {:.0} s: it had not started ({why})", waited.map_or(0.0, |(wait, _)| wait.as_secs_f64()));
                    if wait.is_some_and(|(_, at_the_stop)| at_the_stop) {
                        note(why);
                        return Ok((SolveResult::Unknown, lost));
                    }
                    return Err((why, lost));
                }
                Err(NotStarted { why, .. }) => return Err((format!("the CP-SAT helper could not be started: {why}"), lost)),
            };
            // The helper is no use any more. What it wrote to its error stream goes with the reason.
            let wrote = slot.take().map_or_else(String::new, |mut helper| helper.stop());
            let why = match failure {
                Failure::Refused(why) => return Err((format!("the CP-SAT helper refused the model: {why}{wrote}"), lost)),
                Failure::Silent { at_the_stop } => {
                    let why = format!("the CP-SAT helper did not answer a solve within {:.0} s{wrote}", waited.map_or(0.0, |(wait, _)| wait.as_secs_f64()));
                    if !at_the_stop {
                        return Err((why, lost + allowance));
                    }
                    note(why);
                    return Ok((SolveResult::Unknown, lost + allowance));
                }
                Failure::Lost(why) => why,
            };
            lost += allowance;
            if lost_once {
                return Err((format!("the CP-SAT helper failed twice on one solve: {why}{wrote}"), lost));
            }
            note(format!("a CP-SAT helper was replaced: {why}{wrote}"));
            lost_once = true;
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
