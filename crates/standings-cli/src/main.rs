//! Native `standings` CLI binary replacing `packages/cli/dist/standings.mjs`:
//! - `standings [--trace]`
//! - `clinch [--workers N]`
//! - `scenarios [--workers N] [--uncapped] [--total-ms MS]`
//! - `reprove`
//! Supports `--in FILE` and `--out FILE` across all subcommands.

use std::ffi::c_void;
use std::fs;
use std::io::{self, Read, Write};
use std::process;
use std::ptr;
use std::time::{Duration, Instant};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use standings_clinch::standings_core::{InputError, StandingsInput, compute_standings};
use standings_clinch::{
    ClinchOptions, ClinchStatus, EarlierReport, EarlierScenarios, ReproveClaim, ReproveOptions,
    ScenarioOptions, ScenariosOutput, compute_clinch, compute_scenarios, reprove_claims,
};

#[derive(Debug)]
enum CliError {
    Input(String),
    Internal(String),
}

impl From<InputError> for CliError {
    fn from(e: InputError) -> Self {
        Self::Input(e.0)
    }
}

#[derive(Deserialize)]
struct ScenariosCliInput {
    #[serde(flatten)]
    base: StandingsInput,
    #[serde(default)]
    clinch_statuses: Option<Vec<ClinchStatus>>,
    #[serde(default)]
    earlier_scenarios: Option<Vec<EarlierSource>>,
}

#[derive(Deserialize)]
struct EarlierSource {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    input: Option<StandingsInput>,
    /// Kept as the text it came in and parsed for its own source (`load_earlier`), as an output in a file is: an
    /// output that cannot be read is one source that is not used, not an input that is refused. The text is kept
    /// and not a parsed value, because a parsed value has already lost what makes an output unreadable: of a field
    /// that is given twice it keeps the last.
    #[serde(default)]
    output: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    input_file: Option<String>,
    #[serde(default)]
    output_file: Option<String>,
}

#[derive(Deserialize)]
struct ReproveCliInput {
    #[serde(flatten)]
    base: StandingsInput,
    #[serde(default)]
    claims: Option<Vec<ReproveClaim>>,
    #[serde(default)]
    search_time_limit_ms: Option<u64>,
    #[serde(default)]
    total_time_limit_ms: Option<u64>,
}

#[derive(Serialize)]
struct ScenariosSummary {
    week: Option<i32>,
    games: usize,
    lists: usize,
    incomplete: usize,
    by_solver: usize,
    runtime_ms: u64,
    earlier: Vec<EarlierReport>,
}

fn flag_text<'a>(flags: &'a [String], name: &str) -> Option<&'a str> {
    let idx = flags.iter().position(|f| f == name)?;
    let val = flags.get(idx + 1)?;
    if val.starts_with("--") {
        None
    } else {
        Some(val.as_str())
    }
}

fn flag_count(flags: &[String], name: &str, fallback: u64) -> Result<u64, CliError> {
    let Some(idx) = flags.iter().position(|f| f == name) else {
        return Ok(fallback);
    };
    let raw = flags.get(idx + 1).map(|s| s.as_str()).unwrap_or("nothing");
    match raw.parse::<u64>() {
        Ok(v) if v >= 1 => Ok(v),
        _ => Err(CliError::Input(format!(
            "{name} needs a whole number, at least 1 (got {raw})"
        ))),
    }
}

/// Redirects OS/CRT file descriptor `1` (`stdout`) — and on Windows the Win32 `STD_OUTPUT_HANDLE`
/// as well — to `NUL` / `/dev/null` while solver code runs so stray C/C++ `printf` / `std::cout`
/// output (even from a DLL linked against a separate CRT) can never corrupt JSON stdout.
struct SilenceCStdoutGuard {
    saved_fd: i32,
}

#[cfg(unix)]
unsafe extern "C" {
    fn open(pathname: *const std::ffi::c_char, flags: i32) -> i32;
    fn dup(oldfd: i32) -> i32;
    fn dup2(oldfd: i32, newfd: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn fflush(stream: *mut c_void) -> i32;
}

#[cfg(windows)]
unsafe extern "C" {
    fn _open(filename: *const std::ffi::c_char, oflag: i32) -> i32;
    fn _dup(fd: i32) -> i32;
    fn _dup2(fd1: i32, fd2: i32) -> i32;
    fn _close(fd: i32) -> i32;
    fn _get_osfhandle(fd: i32) -> isize;
    fn fflush(stream: *mut c_void) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32", kind = "raw-dylib")]
unsafe extern "system" {
    fn SetStdHandle(nStdHandle: u32, hHandle: *mut c_void) -> i32;
}

#[cfg(windows)]
const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;

impl SilenceCStdoutGuard {
    fn new() -> Result<Self, CliError> {
        let _ = io::stdout().flush();
        #[cfg(unix)]
        unsafe {
            fflush(ptr::null_mut());
            let saved = dup(1);
            if saved < 0 {
                return Err(CliError::Internal("failed to dup stdout fd".to_string()));
            }
            // O_WRONLY == 1 on Linux and macOS
            let nul = open(c"/dev/null".as_ptr(), 1);
            if nul < 0 {
                close(saved);
                return Err(CliError::Internal("failed to open /dev/null".to_string()));
            }
            if dup2(nul, 1) < 0 {
                close(nul);
                close(saved);
                return Err(CliError::Internal("failed to redirect stdout to /dev/null".to_string()));
            }
            close(nul);
            Ok(Self { saved_fd: saved })
        }
        #[cfg(windows)]
        unsafe {
            fflush(ptr::null_mut());
            let saved = _dup(1);
            if saved < 0 {
                return Err(CliError::Internal("failed to _dup stdout fd".to_string()));
            }
            // _O_WRONLY == 1 on Windows CRT
            let nul = _open(c"NUL".as_ptr(), 1);
            if nul < 0 {
                _close(saved);
                return Err(CliError::Internal("failed to open NUL".to_string()));
            }
            if _dup2(nul, 1) != 0 {
                _close(nul);
                _close(saved);
                return Err(CliError::Internal("failed to redirect CRT stdout to NUL".to_string()));
            }
            _close(nul);
            let fd1_nul_handle = _get_osfhandle(1) as *mut c_void;
            if SetStdHandle(STD_OUTPUT_HANDLE, fd1_nul_handle) == 0 {
                let _ = _dup2(saved, 1);
                _close(saved);
                let restored_win = _get_osfhandle(1) as *mut c_void;
                let _ = SetStdHandle(STD_OUTPUT_HANDLE, restored_win);
                return Err(CliError::Internal(
                    "failed to redirect Win32 STD_OUTPUT_HANDLE to NUL".to_string(),
                ));
            }
            Ok(Self { saved_fd: saved })
        }
    }

    fn finish(mut self) -> Result<(), CliError> {
        self.restore_inner()
    }

    fn restore_inner(&mut self) -> Result<(), CliError> {
        if self.saved_fd >= 0 {
            let fd = self.saved_fd;
            self.saved_fd = -1;
            #[cfg(unix)]
            unsafe {
                fflush(ptr::null_mut());
                let rc = dup2(fd, 1);
                close(fd);
                if rc < 0 {
                    return Err(CliError::Internal("failed to restore stdout fd".to_string()));
                }
            }
            #[cfg(windows)]
            unsafe {
                fflush(ptr::null_mut());
                let rc = _dup2(fd, 1);
                _close(fd);
                if rc != 0 {
                    return Err(CliError::Internal("failed to restore CRT stdout fd".to_string()));
                }
                // `_dup2(fd, 1)` creates a fresh live OS handle for CRT `fd 1` (the original pre-redirect
                // handle was closed by `_dup2(nul, 1)`); sync Win32 `STD_OUTPUT_HANDLE` to that live handle!
                let restored_win = _get_osfhandle(1) as *mut c_void;
                if SetStdHandle(STD_OUTPUT_HANDLE, restored_win) == 0 {
                    return Err(CliError::Internal(
                        "failed to restore Win32 STD_OUTPUT_HANDLE".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }
}

impl Drop for SilenceCStdoutGuard {
    fn drop(&mut self) {
        let _ = self.restore_inner();
    }
}

fn decode_bytes_or_gz(bytes: &[u8], label: &str) -> Result<String, CliError> {
    if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut gz = GzDecoder::new(bytes);
        let mut buf = String::new();
        gz.read_to_string(&mut buf)
            .map_err(|e| CliError::Input(format!("can't read {label}: {e}")))?;
        Ok(buf)
    } else {
        std::str::from_utf8(bytes)
            .map(|s| s.to_string())
            .map_err(|e| CliError::Input(format!("can't read {label}: {e}")))
    }
}

fn read_input_json<T: DeserializeOwned>(path: Option<&str>) -> Result<T, CliError> {
    let label = path.unwrap_or("stdin");
    let text = match path {
        Some(p) => {
            let bytes = fs::read(p).map_err(|e| CliError::Input(format!("can't read {p}: {e}")))?;
            decode_bytes_or_gz(&bytes, p)?
        }
        None => {
            let mut bytes = Vec::new();
            io::stdin()
                .read_to_end(&mut bytes)
                .map_err(|e| CliError::Input(format!("can't read stdin: {e}")))?;
            decode_bytes_or_gz(&bytes, "stdin")?
        }
    };
    serde_json::from_str(&text)
        .map_err(|e| CliError::Input(format!("{label} is not valid JSON: {e}")))
}

fn read_json_file<T: DeserializeOwned>(path: &str) -> Result<T, CliError> {
    let bytes = fs::read(path).map_err(|e| CliError::Input(format!("can't read {path}: {e}")))?;
    let text = decode_bytes_or_gz(&bytes, path)?;
    serde_json::from_str(&text).map_err(|e| CliError::Input(format!("can't read {path}: {e}")))
}

fn load_earlier(src: EarlierSource) -> Result<EarlierScenarios, CliError> {
    let input = match (src.input, src.input_file) {
        (Some(inp), _) => Some(inp),
        (None, Some(ref p)) => Some(read_json_file::<StandingsInput>(p)?),
        (None, None) => None,
    };
    let output = match (src.output, src.output_file) {
        (Some(out), _) => Some(
            serde_json::from_str::<ScenariosOutput>(out.get())
                .map_err(|e| CliError::Input(format!("its output can't be read: {e}")))?,
        ),
        (None, Some(ref p)) => Some(read_json_file::<ScenariosOutput>(p)?),
        (None, None) => None,
    };
    let (Some(input), Some(output)) = (input, output) else {
        return Err(CliError::Input(
            "each of earlier_scenarios needs an input and an output, or their files".to_string(),
        ));
    };
    Ok(EarlierScenarios {
        id: src.id,
        input,
        output,
    })
}

fn write_output<T: Serialize, S: Serialize>(
    result: &T,
    summary: &S,
    out_path: Option<&str>,
) -> Result<(), CliError> {
    let mut json =
        serde_json::to_string(result).map_err(|e| CliError::Internal(e.to_string()))?;
    json.push('\n');
    let stdout_payload = if let Some(path) = out_path {
        fs::write(path, json).map_err(|e| CliError::Internal(format!("can't write {path}: {e}")))?;
        let mut sum_json =
            serde_json::to_string(summary).map_err(|e| CliError::Internal(e.to_string()))?;
        sum_json.push('\n');
        sum_json
    } else {
        json
    };
    let mut out = io::stdout().lock();
    out.write_all(stdout_payload.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| CliError::Internal(format!("can't write stdout: {e}")))
}

fn run_cli() -> Result<(), CliError> {
    let cli_started = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(|s| s.as_str());
    let flags = if args.len() > 1 { &args[1..] } else { &[] };

    let in_path = flag_text(flags, "--in");
    let out_path = flag_text(flags, "--out");
    let empty_summary = serde_json::json!({});

    match command {
        Some("standings") => {
            let input: StandingsInput = read_input_json(in_path)?;
            let trace = flags.iter().any(|f| f == "--trace");
            let out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = compute_standings(&input, trace)?;
                quiet.finish()?;
                res
            };
            write_output(&out, &empty_summary, out_path)
        }
        Some("clinch") => {
            let input: StandingsInput = read_input_json(in_path)?;
            let default_workers = std::thread::available_parallelism()
                .map(|n| (n.get() as u64).min(2))
                .unwrap_or(1);
            let workers = flag_count(flags, "--workers", default_workers)? as usize;
            let out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = compute_clinch(
                    &input,
                    &ClinchOptions {
                        destiny: true,
                        workers,
                        ..ClinchOptions::default()
                    },
                )?;
                quiet.finish()?;
                res
            };
            write_output(&out, &empty_summary, out_path)
        }
        Some("scenarios") => {
            let workers = flag_count(flags, "--workers", 2)? as usize;
            let total_ms = flag_count(flags, "--total-ms", 240_000)?;
            let uncapped = flags.iter().any(|f| f == "--uncapped");
            // For the gate's region test: so many of the regions each list found possible go into the output.
            let regions = flag_count(flags, "--regions", 0)? as usize;

            let cli_in: ScenariosCliInput = read_input_json(in_path)?;
            let mut unread: Vec<EarlierReport> = Vec::new();
            let earlier_opt = if let Some(raw_list) = cli_in.earlier_scenarios {
                let mut loaded = Vec::with_capacity(raw_list.len());
                for item in raw_list {
                    let id_copy = item.id.clone();
                    match load_earlier(item) {
                        Ok(es) => loaded.push(es),
                        Err(CliError::Input(msg) | CliError::Internal(msg)) => {
                            unread.push(EarlierReport {
                                id: id_copy,
                                as_of: None,
                                used: false,
                                reason: Some(msg),
                                ways: 0,
                            });
                        }
                    }
                }
                Some(loaded)
            } else {
                None
            };

            let question_limit = if uncapped {
                None
            } else {
                Some(Duration::from_millis(total_ms.min(180_000)))
            };

            let mut out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = compute_scenarios(
                    &cli_in.base,
                    &ScenarioOptions {
                        statuses: cli_in.clinch_statuses,
                        teams: None,
                        earlier: earlier_opt,
                        question_time_limit: question_limit,
                        total_time_limit: Some(Duration::from_millis(total_ms)),
                        started_at: Some(cli_started),
                        workers,
                        uncapped,
                        regions,
                    },
                )?;
                quiet.finish()?;
                res
            };

            if !unread.is_empty() {
                let mut combined = unread;
                if let Some(existing) = out.earlier.take() {
                    combined.extend(existing);
                }
                out.earlier = Some(combined);
            }

            let summary = ScenariosSummary {
                week: out.week,
                games: out.games.len(),
                lists: out.scenarios.len(),
                incomplete: out.scenarios.iter().filter(|sc| !sc.complete).count(),
                by_solver: out.scenarios.iter().filter(|sc| sc.by_solver).count(),
                runtime_ms: out.runtime_ms,
                earlier: out.earlier.clone().unwrap_or_default(),
            };
            write_output(&out, &summary, out_path)
        }
        Some("reprove") => {
            let cli_in: ReproveCliInput = read_input_json(in_path)?;
            let Some(claims) = cli_in.claims else {
                return Err(CliError::Input("reprove needs \"claims\"".to_string()));
            };
            let out = {
                let quiet = SilenceCStdoutGuard::new()?;
                let res = reprove_claims(
                    &cli_in.base,
                    &claims,
                    &ReproveOptions {
                        search_time_limit: cli_in.search_time_limit_ms.map(Duration::from_millis),
                        total_time_limit: cli_in.total_time_limit_ms.map(Duration::from_millis),
                    },
                )?;
                quiet.finish()?;
                res
            };
            write_output(&out, &empty_summary, out_path)
        }
        other => {
            let got = other.unwrap_or("(none)");
            Err(CliError::Input(format!(
                "unknown command: {got}; expected \"standings\", \"clinch\", \"scenarios\" or \"reprove\""
            )))
        }
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "unexpected panic".to_string()
        };
        let loc = info
            .location()
            .map(|l| format!(" at {}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let payload = serde_json::json!({
            "error": "internal_error",
            "message": format!("panic{loc}: {msg}"),
        });
        let _ = writeln!(io::stderr(), "{payload}");
    }));
    if let Err(err) = run_cli() {
        let (kind, msg, code) = match err {
            CliError::Input(m) => ("invalid_input", m, 2),
            CliError::Internal(m) => ("internal_error", m, 1),
        };
        let payload = serde_json::json!({
            "error": kind,
            "message": msg,
        });
        eprintln!("{payload}");
        process::exit(code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An earlier output that cannot be read is an error of its own source, which the run reports as not used. It
    /// does not keep the input as a whole from being read, and it is read as strictly where it stands in the input
    /// as where it stands in a file: a condition of another kind, a field given twice (of which a parsed value would
    /// keep the last) and a number no field can hold all make their own source unreadable, and no other.
    #[test]
    fn an_earlier_output_that_cannot_be_read_is_an_error_of_its_source() {
        let season = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../standings-gate/data/seasons/wildcard-three-clubs-sweep.input.json");
        let season = fs::read_to_string(season).unwrap();
        let season = season.trim_end();
        let fields = season.strip_suffix('}').expect("the season is one object");
        // The text of an output with one list of one way of one condition.
        let output = |condition: &str| {
            format!(
                r#"{{"schema": "scenarios-output/1", "engine_version": "1", "rules_id": "nfl@2020", "method": "exact-scenarios@3",
                    "league": "nfl", "season": 2021, "as_of": null, "week": 1, "games": [],
                    "scenarios": [{{"team": "a", "target": "playoffs", "outcome": "eliminate", "complete": true, "alternatives": [[{condition}]]}}]}}"#
            )
        };
        let conditions = [
            r#"{"game": "g1", "results": ["home"], "team": "a", "result": "win"}"#,
            r#"{"kind": "at_least", "min_half_wins": 3, "games": []}"#,
            r#"{"game": "g1", "results": ["home"], "results": ["away"], "team": "a", "result": "win"}"#,
            r#"{"game": "g1", "results": ["home"], "team": "a", "result": "win", "min_half_wins": 1e400}"#,
        ];
        let sources: Vec<String> =
            conditions.iter().map(|c| format!(r#"{{"id": "earlier", "input": {season}, "output": {}}}"#, output(c))).collect();
        let text = format!(r#"{fields}, "earlier_scenarios": [{}]}}"#, sources.join(","));

        let input: ScenariosCliInput = serde_json::from_str(&text).expect("the input is read, whatever its earlier outputs hold");
        let loaded: Vec<bool> = input
            .earlier_scenarios
            .unwrap()
            .into_iter()
            .map(|source| match load_earlier(source) {
                Ok(_) => true,
                Err(CliError::Input(why)) => {
                    assert!(why.contains("output"), "{why}");
                    false
                }
                Err(_) => panic!("an output that cannot be read is an error of the input"),
            })
            .collect();
        assert_eq!(loaded, [true, false, false, false]);
    }

    #[test]
    fn silence_stdout_guard_restores_live_stdout_across_handle_churn() {
        for _ in 0..8 {
            let guard = SilenceCStdoutGuard::new().expect("redirect stdout");
            // Allocate temporary files while redirected to exercise OS handle reuse on Windows.
            let tmp = std::env::temp_dir().join(format!("podds_guard_{}.tmp", process::id()));
            let _f = fs::File::create(&tmp).expect("create temp file");
            guard.finish().expect("restore stdout");
            let _ = fs::remove_file(&tmp);
            let mut out = io::stdout().lock();
            out.flush().expect("restored stdout must flush cleanly");
        }
    }
}
