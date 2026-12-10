//! The workers of a run, and the turns that its tasks take at them.
//!
//! A run has a number of workers, and no more of its tasks than that compute at any moment. A task is the work on
//! one list, or on the statuses of one team. It runs on a thread of its own from its start to its end, and it
//! computes only while it holds a worker: it waits for one before it starts (`Workers::run`), and it gives its
//! worker up where its code says it may (`breathe`: before a question, between the turns within one and between
//! the solves of a turn, every few steps of a search, and in the loops that merge and check a list's ways) once it
//! has held it for a slice of time and a task that has had no more of the workers is waiting. The worker goes to
//! the waiting task that has had the least. So a short task ends soon however many long ones run beside it, and
//! the long ones share the workers evenly. What a task cannot break off is one solve of the solver, which in a late
//! round of a hard question runs for minutes.
//!
//! All of this decides only which task computes when. What a task computes does not depend on it: a task is not
//! told how often it gave its worker up or when, and it reads the time it has held one (`held`) only to report it.
//!
//! A task also has its work counted here, in a measure that is the same in every run (`work`), and can have a word
//! sent when that work makes it a long task (`tell_when_long`). The word is sent wherever the task breathes, before
//! it can be parked: the tasks that wait for the word are not to wait while this one waits for its next turn.
//!
//! A worker also owns a solver helper (`cpsat`). The helper goes to the thread that takes the worker and comes back
//! when the thread leaves it, so a run starts no more helpers than it has workers.
//!
//! Nothing here knows of the run's stop. A task that is stopped still has its ways to write, which for a long list
//! is work, so it waits for a worker like any other and gives it up as any other does.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crate::cpsat;

/// How long a task holds a worker before it gives it to a task that has had no more.
const SLICE: Duration = Duration::from_millis(250);
/// The work that makes a task a long one, in units of solver effort (`work`).
const LONG_WORK: f64 = 1.0;
/// Steps of any search (`breathe_after`) that count as much as one unit of solver effort in a task's work. The steps
/// of the cheap searches are the bulk of them, and late in a season they cost a twentieth of a node of the search's
/// turns: a list that answers three thousand questions by the cheap searches alone is done in two or three seconds.
const STEPS_PER_EFFORT: f64 = 2_000_000.0;

pub struct Workers {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The workers nobody holds, each with its helper.
    free: Vec<cpsat::Parked>,
    /// The tasks that wait for a worker, by the time each has held one so far and then by number, with the thread
    /// to wake. Whenever a worker is free, nobody waits.
    waiting: BTreeMap<(Duration, usize), Thread>,
    /// The workers that were given to a waiting task and that it has not taken yet.
    given: HashMap<usize, cpsat::Parked>,
}

/// What a thread that runs a task knows of it.
struct Seat {
    workers: Arc<Workers>,
    task: usize,
    /// The time the task held a worker before the one it holds now.
    served: Duration,
    /// Since when it holds its worker.
    since: Instant,
}

/// The work of the task on this thread since someone asked to be told when it is long.
struct Watch {
    /// The work that was reported in units (`worked`).
    reported: f64,
    /// The steps the thread had counted when the watch began.
    steps_before: u64,
    /// Called once, when the task has become a long one.
    tell: Option<Box<dyn FnOnce()>>,
}

thread_local! {
    static SEAT: RefCell<Option<Seat>> = const { RefCell::new(None) };
    /// The steps the searches on this thread have counted (`breathe_after`).
    static STEPS: Cell<u64> = const { Cell::new(0) };
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

impl Workers {
    /// The workers of a run with `tasks` tasks: `workers` of them, but at least one and no more than there are tasks.
    pub fn new(workers: usize, tasks: usize) -> Arc<Self> {
        let free = (0..workers.clamp(1, tasks.max(1))).map(|_| cpsat::Parked::default()).collect();
        Arc::new(Self { state: Mutex::new(State { free, ..State::default() }) })
    }

    /// Runs `work` as one task of the run, on the calling thread: waits for a worker, does the work, and gives the
    /// worker back, also when the work panics. `task` is a number no other task of this run has. The work calls
    /// `breathe` where it can give up its worker for a while.
    pub fn run<R>(self: &Arc<Self>, task: usize, work: impl FnOnce() -> R) -> R {
        struct Leave;
        impl Drop for Leave {
            fn drop(&mut self) {
                // Whoever was to hear that the task is long hears nothing more of it.
                WATCH.with(|cell| cell.borrow_mut().take());
                if let Some(seat) = SEAT.with(|cell| cell.borrow_mut().take()) {
                    seat.workers.give();
                }
            }
        }
        assert!(SEAT.with(|cell| cell.borrow().is_none()), "a task does not start another task on its own thread");
        self.take(task, Duration::ZERO);
        SEAT.with(|cell| *cell.borrow_mut() = Some(Seat { workers: Arc::clone(self), task, served: Duration::ZERO, since: Instant::now() }));
        let _leave = Leave;
        work()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Nothing but the few lines of this module runs under the lock, so a task that panics leaves it in order.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a worker for the task, which has held one for `served` so far.
    fn take(&self, task: usize, served: Duration) {
        let mut state = self.state();
        if let Some(parked) = state.free.pop() {
            drop(state);
            cpsat::take_over(parked);
            return;
        }
        state.waiting.insert((served, task), thread::current());
        loop {
            if let Some(parked) = state.given.remove(&task) {
                drop(state);
                cpsat::take_over(parked);
                return;
            }
            drop(state);
            // A wake-up that comes before this is kept for it, and one for no reason leads round the loop.
            thread::park();
            state = self.state();
        }
    }

    /// Gives the calling thread's worker to the waiting task that has had the least, or leaves it free.
    fn give(&self) {
        let parked = cpsat::hand_back();
        let mut state = self.state();
        match state.waiting.pop_first() {
            Some(((_, task), thread)) => {
                state.given.insert(task, parked);
                thread.unpark();
            }
            None => state.free.push(parked),
        }
    }
}

/// Where a task can give up its worker: it does when it has held it for a slice of time and a task that has had no
/// more of the workers than this one is waiting. It then waits for its next turn here. Before that it says that it
/// is long, if it has become so (`say_if_long`). On a thread that runs no task it gives up nothing.
pub fn breathe() {
    say_if_long();
    SEAT.with(|cell| {
        let mut seat = cell.borrow_mut();
        let Some(seat) = seat.as_mut() else {
            return;
        };
        let held = seat.since.elapsed();
        if held < SLICE {
            return;
        }
        let served = seat.served + held;
        let workers = Arc::clone(&seat.workers);
        let someone_waits = workers.state().waiting.first_key_value().is_some_and(|(&(least, _), _)| least <= served);
        if !someone_waits {
            return;
        }
        seat.served = served;
        workers.give();
        workers.take(seat.task, served);
        seat.since = Instant::now();
    });
}

/// What a search calls every so many of its steps: the steps are counted for the calling thread, which is work of
/// its task (`work`), and the worker can go to another task (`breathe`).
pub fn breathe_after(steps: u64) {
    STEPS.with(|counted| counted.set(counted.get() + steps));
    breathe();
}

/// Has `tell` called once, when the work that the calling thread does from now on has made its task a long one
/// (`work`). The word is sent where the task breathes, or reports work (`worked`), or looks itself (`say_if_long`).
/// A task runs on one thread from its start to its end, so the work counted on the thread is the task's; the watch
/// ends with the task.
///
/// The lists that wait for a list's ways stop waiting when it is long. The moment is a count of the list's own work
/// and never a time, so whether a list is long when it ends is the same in every run.
pub fn tell_when_long(tell: Box<dyn FnOnce()>) {
    let steps_before = STEPS.with(Cell::get);
    WATCH.with(|cell| *cell.borrow_mut() = Some(Watch { reported: 0.0, steps_before, tell: Some(tell) }));
}

/// Counts work of the calling thread's task that is not steps of a search, in units of solver effort: the effort of
/// a solve, and the nodes of a search in turns at the rate the question code gives them.
pub fn worked(units: f64) {
    WATCH.with(|cell| {
        if let Some(watch) = cell.borrow_mut().as_mut() {
            watch.reported += units;
        }
    });
    say_if_long();
}

/// The work the calling thread's task has done since its watch began, in units of solver effort: what was reported
/// in units (the effort of its solver, and the nodes of the search in its turns), and every step that any of its
/// searches counted, in its questions and between them, `STEPS_PER_EFFORT` to the unit. Nothing without a watch.
///
/// What makes a list slow is, most of the time, its questions that come to turns, so that is what the measure
/// weighs. Counted by questions, a list of two seconds (960 questions, each answered by the cheap searches) was
/// long and a list that held its worker for 104 s (192 questions) was not; counted by the steps of every search
/// alike, the same quick list was long after a second. On the 39 benchmark weeks a list that others borrow from is
/// long, by this measure, after four to nine seconds at its worker where its questions come to turns, and within a
/// minute where they do not; and a list that is never long holds its worker for nine seconds at most.
pub fn work() -> f64 {
    let steps = STEPS.with(Cell::get);
    WATCH.with(|cell| cell.borrow().as_ref().map_or(0.0, |watch| watch.reported + (steps - watch.steps_before) as f64 / STEPS_PER_EFFORT))
}

/// Says that the calling thread's task is a long one, if it has become one and has not said so (`tell_when_long`). A
/// list looks here itself when its questions are over, before it merges and writes its ways.
pub fn say_if_long() {
    let steps = STEPS.with(Cell::get);
    let tell = WATCH.with(|cell| {
        let mut watch = cell.borrow_mut();
        let watch = watch.as_mut()?;
        let work = watch.reported + (steps - watch.steps_before) as f64 / STEPS_PER_EFFORT;
        if work >= LONG_WORK { watch.tell.take() } else { None }
    });
    // Called with the watch let go of: what is told may look at the work again.
    if let Some(tell) = tell {
        tell();
    }
}

/// The time the calling thread's task has held a worker so far: what a task reports as its time. Nothing a task
/// does depends on it. `None` on a thread that runs no task.
pub fn held() -> Option<Duration> {
    SEAT.with(|cell| cell.borrow().as_ref().map(|seat| seat.served + seat.since.elapsed()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// Holds its worker for longer than a slice, the way a task with work to do does.
    fn work_for_a_slice() {
        let began = Instant::now();
        while began.elapsed() < SLICE + Duration::from_millis(20) {
            std::hint::spin_loop();
        }
    }

    /// No more tasks hold a worker at once than the run has workers, however many tasks there are and however often
    /// they change places.
    #[test]
    fn no_more_tasks_compute_at_once_than_there_are_workers() {
        let workers = Workers::new(3, 12);
        let (at_work, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        thread::scope(|scope| {
            for task in 0..12 {
                let (workers, at_work, most) = (&workers, &at_work, &most);
                scope.spawn(move || {
                    workers.run(task, || {
                        for _ in 0..3 {
                            most.fetch_max(at_work.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                            work_for_a_slice();
                            at_work.fetch_sub(1, Ordering::SeqCst);
                            breathe();
                        }
                    })
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 3);
        let state = workers.state();
        assert_eq!((state.free.len(), state.waiting.len(), state.given.len()), (3, 0, 0));
    }

    /// A task that comes late gets a worker from a task that has had more of them, at the next place where that
    /// one breathes. Without that the long task here would never end: it works until the short one is done.
    #[test]
    fn a_task_that_has_had_less_gets_the_worker() {
        let workers = Workers::new(1, 2);
        let (long_at_work, short_done) = (AtomicBool::new(false), AtomicBool::new(false));
        thread::scope(|scope| {
            let (workers, long_at_work, short_done) = (&workers, &long_at_work, &short_done);
            scope.spawn(move || {
                workers.run(0, || {
                    long_at_work.store(true, Ordering::SeqCst);
                    while !short_done.load(Ordering::SeqCst) {
                        work_for_a_slice();
                        breathe();
                    }
                })
            });
            scope.spawn(move || {
                while !long_at_work.load(Ordering::SeqCst) {
                    thread::yield_now();
                }
                workers.run(1, || short_done.store(true, Ordering::SeqCst));
            });
        });
        assert!(short_done.load(Ordering::SeqCst));
    }

    /// A task that has had less than every waiting task keeps its worker.
    #[test]
    fn a_task_keeps_its_worker_from_those_that_have_had_more() {
        let workers = Workers::new(1, 2);
        let (first_done, second_waits, second_ran_before) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false));
        thread::scope(|scope| {
            let (workers, first_done, second_waits, second_ran_before) = (&workers, &first_done, &second_waits, &second_ran_before);
            scope.spawn(move || {
                workers.run(0, || {
                    while !second_waits.load(Ordering::SeqCst) {
                        thread::yield_now();
                    }
                    // The other task waits as one that has held a worker for an hour.
                    for _ in 0..3 {
                        work_for_a_slice();
                        breathe();
                    }
                    first_done.store(true, Ordering::SeqCst);
                })
            });
            scope.spawn(move || {
                // Stands in for a task that comes back from a long turn: it waits with an hour behind it.
                let mut state = workers.state();
                while !state.free.is_empty() {
                    drop(state);
                    thread::yield_now();
                    state = workers.state();
                }
                drop(state);
                second_waits.store(true, Ordering::SeqCst);
                workers.take(1, Duration::from_secs(3_600));
                second_ran_before.store(!first_done.load(Ordering::SeqCst), Ordering::SeqCst);
                workers.give();
            });
        });
        assert!(first_done.load(Ordering::SeqCst));
        assert!(!second_ran_before.load(Ordering::SeqCst));
    }

    /// A task is long by the work it has done, which is counted in the steps of its searches and the units it
    /// reports, not in time. It says so once, and wherever it breathes or reports work, so before it can be parked.
    /// The watch ends with the task: a task that comes after it on the same thread starts from nothing.
    #[test]
    fn a_task_says_that_it_is_long_wherever_it_breathes() {
        use std::rc::Rc;
        let said = Rc::new(Cell::new(0));
        let hear = |said: &Rc<Cell<i32>>| -> Box<dyn FnOnce()> {
            let said = Rc::clone(said);
            Box::new(move || said.set(said.get() + 1))
        };
        let workers = Workers::new(1, 2);
        workers.run(0, || {
            tell_when_long(hear(&said));
            // Steps a little short of a unit of work, then the step that fills it: said at that checkpoint.
            breathe_after(STEPS_PER_EFFORT as u64 - 64);
            assert_eq!((said.get(), work() < LONG_WORK), (0, true));
            breathe_after(64);
            assert_eq!((said.get(), work()), (1, 1.0));
            breathe_after(STEPS_PER_EFFORT as u64);
            worked(3.0);
            say_if_long();
            assert_eq!(said.get(), 1, "a task is called long once");
        });
        // Reported units count as well, and are said where they are reported.
        let said = Rc::new(Cell::new(0));
        workers.run(1, || {
            assert_eq!(work(), 0.0, "the task before this one left no work behind");
            tell_when_long(hear(&said));
            worked(0.75);
            breathe();
            assert_eq!(said.get(), 0);
            worked(0.25);
            assert_eq!(said.get(), 1);
        });
        assert_eq!(work(), 0.0, "and no watch");
    }

    /// A run has no more workers than it has tasks, and at least one, whatever it is asked for.
    #[test]
    fn a_run_has_no_more_workers_than_tasks() {
        for (asked, tasks, has) in [(4, 2, 2), (usize::MAX, 3, 3), (0, 5, 1), (4, 0, 1), (2, 190, 2)] {
            assert_eq!(Workers::new(asked, tasks).state().free.len(), has, "{asked} workers asked for {tasks} tasks");
        }
    }
}
