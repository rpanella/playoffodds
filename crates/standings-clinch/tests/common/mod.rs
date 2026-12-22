//! What the tests of the helpers share.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use standings_clinch::model::{IntModel, MipExpr};

/// A model that the solver does not settle in the time of a test: four sums over thirty-four yes-or-no columns,
/// with weights below a hundred, each of which has to come to exactly half of all its weights.
pub fn hard_model() -> IntModel {
    let mut seed = 7u64;
    let mut weight = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((seed >> 33) % 100) as i64
    };
    let mut model = IntModel::new();
    let columns: Vec<i32> = (0..34).map(|_| model.add_int_var(0, 1)).collect();
    for _ in 0..4 {
        let weights: Vec<i64> = columns.iter().map(|_| weight()).collect();
        let mut sum = MipExpr::constant(0);
        for (&column, &w) in columns.iter().zip(&weights) {
            sum.add_term(column, w);
        }
        model.add_eq(&sum, weights.iter().sum::<i64>() / 2);
    }
    model
}

/// Whether a process of this number runs.
pub fn runs(process: u32) -> bool {
    if cfg!(windows) {
        let found = Command::new("tasklist").args(["/FI", &format!("PID eq {process}"), "/NH"]).output().unwrap();
        String::from_utf8_lossy(&found.stdout).contains(&process.to_string())
    } else {
        Command::new("kill").args(["-0", &process.to_string()]).stderr(Stdio::null()).status().is_ok_and(|status| status.success())
    }
}

/// What Python runs before a helper's script when `misbehaving` has set it up. Each helper that starts writes the
/// number of its process into `last`, and takes the first line of `faults` away, if there is one, to have that fault
/// and no other. `dies <seconds>`: the process ends by itself so long after it started. `dies asked`: it ends by
/// itself when it is asked to solve, with the request read and no answer given. `slow <seconds>`: it waits so
/// long before it does anything. `deaf`: it never reads a request. `bad`: it says it is no helper, and leaves a
/// process behind that holds its error stream open for a while. `detach`: it starts the helper again as a process
/// of its own, with its streams, and ends at once, as a wrapper does that does not wait for what it started; the
/// helper it starts takes the next fault.
const SITECUSTOMIZE: &str = r#"
import os
import subprocess
import sys
import threading
import time

here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "last"), "w") as file:
    file.write(str(os.getpid()))

def taken():
    path = os.path.join(here, "faults")
    try:
        with open(path) as file:
            lines = file.read().splitlines()
        if not lines:
            return None
        with open(path, "w") as file:
            file.write("\n".join(lines[1:]))
        return lines[0].split()
    except OSError:
        return None

fault = taken()
if fault is None:
    pass
elif fault[0] == "dies" and fault[1] == "asked":
    class Asked:
        def __init__(self, requests):
            self.requests = requests
        def readline(self):
            line = self.requests.readline()
            if line.startswith(b"S "):
                os._exit(1)
            return line
        def read(self, count):
            return self.requests.read(count)
    class Leaving:
        buffer = Asked(sys.stdin.buffer)
    sys.stdin = Leaving()
elif fault[0] == "dies":
    timer = threading.Timer(float(fault[1]), lambda: os._exit(1))
    timer.daemon = True
    timer.start()
elif fault[0] == "slow":
    time.sleep(float(fault[1]))
elif fault[0] == "deaf":
    class Never:
        def readline(self):
            threading.Event().wait()
        def read(self, count):
            threading.Event().wait()
    class Deaf:
        buffer = Never()
    sys.stdin = Deaf()
elif fault[0] == "detach":
    subprocess.Popen([sys.executable] + sys.orig_argv[1:], stdin=sys.__stdin__, stdout=sys.__stdout__, stderr=sys.__stderr__, close_fds=False)
    os._exit(0)
elif fault[0] == "bad":
    subprocess.Popen([sys.executable, "-S", "-c", "import time; time.sleep(3)"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
    sys.stderr.write("as the test asked\n")
    sys.stderr.flush()
    sys.stdout.write("bad for the test\n")
    sys.stdout.flush()
    os._exit(0)
"#;

/// A folder for the faults of helpers (`next_helper`), which every helper this process starts from now on looks
/// into. For a test binary of its own: it changes the environment of the process.
pub fn misbehaving() -> PathBuf {
    let folder = std::env::temp_dir().join(format!("standings-helper-faults-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    // Faults that an earlier process of the same number left behind are not this test's.
    let _ = std::fs::remove_file(folder.join("faults"));
    std::fs::write(folder.join("sitecustomize.py"), SITECUSTOMIZE).unwrap();
    // SAFETY: the caller is a test that has a process of its own, and no other thread of it runs yet.
    unsafe { std::env::set_var("PYTHONPATH", &folder) };
    folder
}

/// The helpers that start next have these faults, one each and in this order; those after them have none.
pub fn next_helpers(folder: &Path, faults: &[&str]) {
    std::fs::write(folder.join("faults"), faults.join("\n")).unwrap();
}

/// The process of the Python of the helper that started last.
pub fn last_helper(folder: &Path) -> u32 {
    std::fs::read_to_string(folder.join("last")).unwrap().trim().parse().unwrap()
}
