//! Zero-dependency dynamic FFI loader and safe RAII wrapper for native 64-bit HiGHS (`highs_c_api.h`).

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_double, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;
use std::time::Instant;

pub const PINNED_HIGHS_VERSION: &str = "1.16.0";

thread_local! {
    static THREAD_HARD_DEADLINE: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub struct HardDeadlineGuard {
    prev: Option<Instant>,
}

impl HardDeadlineGuard {
    pub fn set(dl: Option<Instant>) -> Self {
        let prev = THREAD_HARD_DEADLINE.with(|c| {
            let p = c.get();
            c.set(dl);
            p
        });
        Self { prev }
    }
}

impl Drop for HardDeadlineGuard {
    fn drop(&mut self) {
        THREAD_HARD_DEADLINE.with(|c| c.set(self.prev));
    }
}

pub fn thread_hard_deadline() -> Option<Instant> {
    THREAD_HARD_DEADLINE.with(|c| c.get())
}

pub const HIGHS_STATUS_ERROR: c_int = -1;
pub const HIGHS_MODEL_STATUS_OPTIMAL: c_int = 7;
pub const HIGHS_MODEL_STATUS_INFEASIBLE: c_int = 8;
pub const HIGHS_MODEL_STATUS_TIME_LIMIT: c_int = 13;
pub const HIGHS_SOLUTION_STATUS_FEASIBLE: c_int = 2;
pub const HIGHS_INF: f64 = 1.0e30;

type FnCreate = unsafe extern "C" fn() -> *mut c_void;
type FnDestroy = unsafe extern "C" fn(*mut c_void);
type FnVersion = unsafe extern "C" fn() -> *const c_char;
type FnSetBoolOption = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type FnSetIntOption = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type FnSetDoubleOption = unsafe extern "C" fn(*mut c_void, *const c_char, c_double) -> c_int;
type FnSetStringOption = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int;
type FnAddVar = unsafe extern "C" fn(*mut c_void, c_double, c_double) -> c_int;
type FnChangeColIntegrality = unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int;
type FnChangeColCost = unsafe extern "C" fn(*mut c_void, c_int, c_double) -> c_int;
type FnChangeColsCostByRange =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_double) -> c_int;
type FnChangeObjectiveSense = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
type FnChangeColBounds = unsafe extern "C" fn(*mut c_void, c_int, c_double, c_double) -> c_int;
type FnAddRow = unsafe extern "C" fn(
    *mut c_void,
    c_double,
    c_double,
    c_int,
    *const c_int,
    *const c_double,
) -> c_int;
type FnRun = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnGetModelStatus = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnGetIntInfoValue = unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int) -> c_int;
type FnGetNumCol = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnGetSolution = unsafe extern "C" fn(
    *mut c_void,
    *mut c_double,
    *mut c_double,
    *mut c_double,
    *mut c_double,
) -> c_int;

pub struct HighsLib {
    _handle: usize,
    create: FnCreate,
    destroy: FnDestroy,
    version: FnVersion,
    set_bool_option: FnSetBoolOption,
    set_int_option: FnSetIntOption,
    set_double_option: FnSetDoubleOption,
    set_string_option: FnSetStringOption,
    add_var: FnAddVar,
    change_col_integrality: FnChangeColIntegrality,
    change_col_cost: FnChangeColCost,
    change_cols_cost_by_range: FnChangeColsCostByRange,
    change_objective_sense: FnChangeObjectiveSense,
    change_col_bounds: FnChangeColBounds,
    add_row: FnAddRow,
    run: FnRun,
    get_model_status: FnGetModelStatus,
    get_int_info_value: FnGetIntInfoValue,
    get_num_col: FnGetNumCol,
    get_solution: FnGetSolution,
}

static HIGHS_LIB: OnceLock<Option<HighsLib>> = OnceLock::new();

pub fn highs_available() -> bool {
    HighsLib::get().is_some()
}

pub fn highs_version() -> Option<&'static str> {
    let lib = HighsLib::get()?;
    unsafe {
        let ptr = (lib.version)();
        if ptr.is_null() {
            return None;
        }
        let s = CStr::from_ptr(ptr).to_str().ok()?;
        Some(s.strip_prefix('v').unwrap_or(s))
    }
}

impl HighsLib {
    pub fn get() -> Option<&'static Self> {
        HIGHS_LIB.get_or_init(Self::load_any).as_ref()
    }

    fn load_any() -> Option<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(explicit) = std::env::var("HIGHS_LIB_PATH")
            && !explicit.trim().is_empty()
        {
            candidates.push(PathBuf::from(explicit));
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            for name in platform_lib_names() {
                candidates.push(dir.join(name));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            for root in [Some(cwd.as_path()), cwd.parent(), cwd.parent().and_then(Path::parent)]
                .into_iter()
                .flatten()
            {
                for name in platform_lib_names() {
                    candidates.push(root.join("packages").join("cli").join("dist").join(name));
                }
            }
        }
        #[cfg(unix)]
        {
            for sys_dir in [
                "/usr/lib/x86_64-linux-gnu",
                "/usr/lib/aarch64-linux-gnu",
                "/usr/local/lib",
                "/usr/lib64",
                "/usr/lib",
                "/opt/homebrew/lib",
            ] {
                for name in platform_lib_names() {
                    candidates.push(Path::new(sys_dir).join(name));
                }
            }
        }
        for name in platform_lib_names() {
            candidates.push(PathBuf::from(name));
        }

        for cand in candidates {
            if let Some(lib) = unsafe { Self::try_load(&cand) } {
                return Some(lib);
            }
        }
        None
    }

    unsafe fn try_load(path: &Path) -> Option<Self> {
        let handle = unsafe { sys_dlopen(path)? };
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let raw = unsafe { sys_dlsym(handle, concat!($name, "\0").as_bytes())? };
                unsafe { std::mem::transmute::<*mut c_void, $ty>(raw) }
            }};
        }
        let lib = Self {
            _handle: handle as usize,
            create: sym!("Highs_create", FnCreate),
            destroy: sym!("Highs_destroy", FnDestroy),
            version: sym!("Highs_version", FnVersion),
            set_bool_option: sym!("Highs_setBoolOptionValue", FnSetBoolOption),
            set_int_option: sym!("Highs_setIntOptionValue", FnSetIntOption),
            set_double_option: sym!("Highs_setDoubleOptionValue", FnSetDoubleOption),
            set_string_option: sym!("Highs_setStringOptionValue", FnSetStringOption),
            add_var: sym!("Highs_addVar", FnAddVar),
            change_col_integrality: sym!("Highs_changeColIntegrality", FnChangeColIntegrality),
            change_col_cost: sym!("Highs_changeColCost", FnChangeColCost),
            change_cols_cost_by_range: sym!(
                "Highs_changeColsCostByRange",
                FnChangeColsCostByRange
            ),
            change_objective_sense: sym!("Highs_changeObjectiveSense", FnChangeObjectiveSense),
            change_col_bounds: sym!("Highs_changeColBounds", FnChangeColBounds),
            add_row: sym!("Highs_addRow", FnAddRow),
            run: sym!("Highs_run", FnRun),
            get_model_status: sym!("Highs_getModelStatus", FnGetModelStatus),
            get_int_info_value: sym!("Highs_getIntInfoValue", FnGetIntInfoValue),
            get_num_col: sym!("Highs_getNumCol", FnGetNumCol),
            get_solution: sym!("Highs_getSolution", FnGetSolution),
        };
        // Enforce pinned HiGHS version (`1.16.0`) at load time unless explicitly overridden for testing.
        unsafe {
            let v_ptr = (lib.version)();
            if v_ptr.is_null() {
                return None;
            }
            let ver = CStr::from_ptr(v_ptr).to_str().ok()?;
            if ver != PINNED_HIGHS_VERSION && std::env::var_os("PODDS_ALLOW_ANY_HIGHS").is_none() {
                return None;
            }
        }
        // Initialize HiGHS's global task scheduler singleton single-threaded inside `OnceLock`
        // before any `rayon` worker thread can invoke `Highs_run()` concurrently.
        unsafe {
            let warmup = (lib.create)();
            if !warmup.is_null() {
                (lib.set_bool_option)(warmup, c"output_flag".as_ptr(), 0);
                (lib.set_int_option)(warmup, c"threads".as_ptr(), 1);
                (lib.add_var)(warmup, 0.0, 1.0);
                (lib.run)(warmup);
                (lib.destroy)(warmup);
            }
        }
        Some(lib)
    }
}

#[cfg(windows)]
fn platform_lib_names() -> &'static [&'static str] {
    &["highs.dll", "libhighs.dll"]
}

#[cfg(target_os = "macos")]
fn platform_lib_names() -> &'static [&'static str] {
    &["libhighs.dylib", "libhighs.1.dylib"]
}

#[cfg(all(unix, not(target_os = "macos")))]
fn platform_lib_names() -> &'static [&'static str] {
    &["libhighs.so", "libhighs.so.1"]
}

#[cfg(windows)]
unsafe fn sys_dlopen(path: &Path) -> Option<*mut c_void> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn LoadLibraryExW(
            lpLibFileName: *const u16,
            hFile: *mut c_void,
            dwFlags: u32,
        ) -> *mut c_void;
        fn LoadLibraryW(lpLibFileName: *const u16) -> *mut c_void;
    }
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ptr = if path.is_absolute() {
        unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) }
    } else {
        unsafe { LoadLibraryW(wide.as_ptr()) }
    };
    if ptr.is_null() { None } else { Some(ptr) }
}

#[cfg(windows)]
unsafe fn sys_dlsym(handle: *mut c_void, nul_terminated_name: &[u8]) -> Option<*mut c_void> {
    #[link(name = "kernel32", kind = "raw-dylib")]
    unsafe extern "system" {
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const u8) -> *mut c_void;
    }
    let p = unsafe { GetProcAddress(handle, nul_terminated_name.as_ptr()) };
    if p.is_null() { None } else { Some(p) }
}

#[cfg(unix)]
unsafe fn sys_dlopen(path: &Path) -> Option<*mut c_void> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    }
    const RTLD_NOW: c_int = 2;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let ptr = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW) };
    if ptr.is_null() { None } else { Some(ptr) }
}

#[cfg(unix)]
unsafe fn sys_dlsym(handle: *mut c_void, nul_terminated_name: &[u8]) -> Option<*mut c_void> {
    unsafe extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    let p = unsafe { dlsym(handle, nul_terminated_name.as_ptr() as *const c_char) };
    if p.is_null() { None } else { Some(p) }
}

/// Coalesced integer linear expression over HiGHS column indices (`constant + sum coeff_j * col_j`).
#[derive(Debug, Clone)]
pub struct MipExpr {
    pub constant: i64,
    /// Sorted by column index `col`, non-zero coefficients only.
    pub terms: Vec<(i32, i64)>,
}

impl MipExpr {
    pub fn constant(c: i64) -> Self {
        Self {
            constant: c,
            terms: Vec::new(),
        }
    }

    pub fn var(col: i32, coeff: i64) -> Self {
        if coeff == 0 {
            Self::constant(0)
        } else {
            Self {
                constant: 0,
                terms: vec![(col, coeff)],
            }
        }
    }

    pub fn add_constant(&mut self, c: i64) {
        self.constant += c;
    }

    pub fn add_term(&mut self, col: i32, coeff: i64) {
        if coeff == 0 {
            return;
        }
        match self.terms.binary_search_by_key(&col, |&(k, _)| k) {
            Ok(pos) => {
                self.terms[pos].1 += coeff;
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
        self.constant += other.constant * scale;
        if other.terms.is_empty() {
            return;
        }
        let mut merged = Vec::with_capacity(self.terms.len() + other.terms.len());
        let (mut i, mut j) = (0, 0);
        while i < self.terms.len() && j < other.terms.len() {
            let (ka, ca) = self.terms[i];
            let (kb, cb) = other.terms[j];
            if ka < kb {
                merged.push((ka, ca));
                i += 1;
            } else if kb < ka {
                let v = cb * scale;
                if v != 0 {
                    merged.push((kb, v));
                }
                j += 1;
            } else {
                let v = ca + cb * scale;
                if v != 0 {
                    merged.push((ka, v));
                }
                i += 1;
                j += 1;
            }
        }
        merged.extend_from_slice(&self.terms[i..]);
        for &(kb, cb) in &other.terms[j..] {
            let v = cb * scale;
            if v != 0 {
                merged.push((kb, v));
            }
        }
        self.terms = merged;
    }

    pub fn cross_diff(a: &Self, scale_a: i64, b: &Self, scale_b: i64) -> Self {
        let g = gcd_i64(scale_a.abs(), scale_b.abs()).max(1);
        let mut out = Self::constant(0);
        out.add_scaled(a, scale_a / g);
        out.add_scaled(b, -(scale_b / g));
        out
    }

    pub fn negated(&self) -> Self {
        Self {
            constant: -self.constant,
            terms: self.terms.iter().map(|&(k, c)| (k, -c)).collect(),
        }
    }

    /// Conservative `[min, max]` bounds given variable domains `(lb_col, ub_col)`.
    pub fn bounds(&self, col_bounds: &[(i64, i64)]) -> (i64, i64) {
        let mut lo = self.constant;
        let mut hi = self.constant;
        for &(col, coeff) in &self.terms {
            let (vl, vu) = col_bounds[col as usize];
            if coeff >= 0 {
                lo += coeff * vl;
                hi += coeff * vu;
            } else {
                lo += coeff * vu;
                hi += coeff * vl;
            }
        }
        (lo, hi)
    }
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
pub enum HighsSolveResult {
    Feasible,
    Infeasible,
    Unknown,
}

pub struct HighsModel {
    lib: &'static HighsLib,
    ptr: *mut c_void,
    num_cols: i32,
    pub col_int_bounds: Vec<(i64, i64)>,
    pub col_in_rows: Vec<u32>,
    pub temp_bounds: Vec<(i64, i64)>,
    col_costs: Vec<f64>,
    obj_sense: c_int,
    reified_indicators: Vec<(i32, MipExpr, i64)>,
    exact_rows: Vec<(Option<i64>, Option<i64>, Vec<(i32, i64)>)>,
    pub verify_presolve_off: bool,
    pub verify_grace_secs: f64,
    pub hard_deadline: Option<Instant>,
    trivially_infeasible: bool,
    idx_buf: Vec<c_int>,
    val_buf: Vec<c_double>,
}

impl HighsModel {
    pub fn new() -> Option<Self> {
        let lib = HighsLib::get()?;
        let ptr = unsafe { (lib.create)() };
        if ptr.is_null() {
            return None;
        }
        unsafe {
            (lib.set_bool_option)(ptr, c"output_flag".as_ptr(), 0);
            (lib.set_int_option)(ptr, c"threads".as_ptr(), 1);
            (lib.set_bool_option)(ptr, c"mip_detect_symmetry".as_ptr(), 0);
            (lib.set_double_option)(ptr, c"mip_feasibility_tolerance".as_ptr(), 1e-7);
            (lib.set_double_option)(ptr, c"primal_feasibility_tolerance".as_ptr(), 1e-8);
            // Stop at the very first LP-guided integer feasible solution without wasting time proving global optimality!
            (lib.set_double_option)(ptr, c"mip_abs_gap".as_ptr(), 1.0e9);
        }
        Some(Self {
            lib,
            ptr,
            num_cols: 0,
            col_int_bounds: Vec::with_capacity(256),
            col_in_rows: Vec::with_capacity(256),
            temp_bounds: Vec::with_capacity(256),
            col_costs: Vec::with_capacity(256),
            obj_sense: 1,
            reified_indicators: Vec::with_capacity(128),
            exact_rows: Vec::with_capacity(256),
            verify_presolve_off: false,
            verify_grace_secs: 0.0,
            hard_deadline: None,
            trivially_infeasible: false,
            idx_buf: Vec::with_capacity(64),
            val_buf: Vec::with_capacity(64),
        })
    }

    pub fn add_binary_var(&mut self) -> i32 {
        self.add_int_var(0, 1)
    }

    pub fn add_int_var(&mut self, lb: i64, ub: i64) -> i32 {
        let col = self.num_cols;
        unsafe {
            (self.lib.add_var)(self.ptr, lb as f64, ub as f64);
            (self.lib.change_col_integrality)(self.ptr, col, 1);
        }
        self.num_cols += 1;
        self.col_int_bounds.push((lb, ub));
        self.col_in_rows.push(0);
        self.temp_bounds.push((lb, ub));
        self.col_costs.push(0.0);
        col
    }

    /// Continuous variable whose exact integer value is uniquely determined at every 0-1 assignment
    /// (e.g. McCormick products `b * expr` and linear aggregates of binary vars), keeping the MIP pure 0-1 binary!
    pub fn add_continuous_var(&mut self, lb: i64, ub: i64) -> i32 {
        let col = self.num_cols;
        unsafe {
            (self.lib.add_var)(self.ptr, lb as f64, ub as f64);
        }
        self.num_cols += 1;
        self.col_int_bounds.push((lb, ub));
        self.col_in_rows.push(0);
        self.temp_bounds.push((lb, ub));
        self.col_costs.push(0.0);
        col
    }

    pub fn set_col_bounds(&mut self, col: i32, lb: i64, ub: i64) {
        self.col_int_bounds[col as usize] = (lb, ub);
        self.temp_bounds[col as usize] = (lb, ub);
        unsafe {
            (self.lib.change_col_bounds)(self.ptr, col, lb as f64, ub as f64);
        }
    }

    /// Temporarily changes column bounds in HiGHS for the current solve without mutating
    /// `self.col_int_bounds` (which must hold permanent global column domains for Big-M & McCormick rows!).
    pub fn set_temp_col_bounds(&mut self, col: i32, lb: i64, ub: i64) {
        self.temp_bounds[col as usize] = (lb, ub);
        unsafe {
            (self.lib.change_col_bounds)(self.ptr, col, lb as f64, ub as f64);
        }
    }

    pub fn set_col_cost(&mut self, col: i32, cost: f64) {
        self.col_costs[col as usize] = cost;
        unsafe {
            (self.lib.change_col_cost)(self.ptr, col, cost);
        }
    }

    pub fn set_mip_abs_gap(&mut self, gap: f64) {
        unsafe {
            (self.lib.set_double_option)(self.ptr, c"mip_abs_gap".as_ptr(), gap);
        }
    }

    pub fn clear_objective(&mut self) {
        if self.num_cols == 0 {
            return;
        }
        self.col_costs.fill(0.0);
        self.obj_sense = 1;
        unsafe {
            (self.lib.change_cols_cost_by_range)(
                self.ptr,
                0,
                self.num_cols - 1,
                self.col_costs.as_ptr(),
            );
            (self.lib.change_objective_sense)(self.ptr, 1);
        }
    }

    pub fn set_objective(&mut self, expr: &MipExpr, minimize: bool) {
        self.clear_objective();
        self.obj_sense = if minimize { 1 } else { -1 };
        unsafe {
            (self.lib.change_objective_sense)(self.ptr, self.obj_sense);
        }
        for &(col, coeff) in &expr.terms {
            self.set_col_cost(col, coeff as f64);
        }
    }

    /// Adds `expr >= rhs` (`sum coeff * col >= rhs - expr.constant`).
    pub fn add_ge(&mut self, expr: &MipExpr, rhs: i64) {
        let adj_lb = rhs - expr.constant;
        if expr.terms.is_empty() {
            if 0 < adj_lb {
                self.trivially_infeasible = true;
            }
            return;
        }
        let mut row_terms = Vec::with_capacity(expr.terms.len());
        self.idx_buf.clear();
        self.val_buf.clear();
        for &(col, coeff) in &expr.terms {
            if coeff != 0 {
                self.col_in_rows[col as usize] += 1;
                row_terms.push((col, coeff));
                self.idx_buf.push(col);
                self.val_buf.push(coeff as f64);
            }
        }
        self.exact_rows.push((Some(adj_lb), None, row_terms));
        unsafe {
            (self.lib.add_row)(
                self.ptr,
                adj_lb as f64,
                HIGHS_INF,
                self.idx_buf.len() as c_int,
                self.idx_buf.as_ptr(),
                self.val_buf.as_ptr(),
            );
        }
    }

    /// Adds `expr <= rhs` (`sum coeff * col <= rhs - expr.constant`).
    pub fn add_le(&mut self, expr: &MipExpr, rhs: i64) {
        let adj_ub = rhs - expr.constant;
        if expr.terms.is_empty() {
            if 0 > adj_ub {
                self.trivially_infeasible = true;
            }
            return;
        }
        let mut row_terms = Vec::with_capacity(expr.terms.len());
        self.idx_buf.clear();
        self.val_buf.clear();
        for &(col, coeff) in &expr.terms {
            if coeff != 0 {
                self.col_in_rows[col as usize] += 1;
                row_terms.push((col, coeff));
                self.idx_buf.push(col);
                self.val_buf.push(coeff as f64);
            }
        }
        self.exact_rows.push((None, Some(adj_ub), row_terms));
        unsafe {
            (self.lib.add_row)(
                self.ptr,
                -HIGHS_INF,
                adj_ub as f64,
                self.idx_buf.len() as c_int,
                self.idx_buf.as_ptr(),
                self.val_buf.as_ptr(),
            );
        }
    }

    /// Adds `expr == rhs`.
    pub fn add_eq(&mut self, expr: &MipExpr, rhs: i64) {
        let adj = rhs - expr.constant;
        if expr.terms.is_empty() {
            if adj != 0 {
                self.trivially_infeasible = true;
            }
            return;
        }
        let mut row_terms = Vec::with_capacity(expr.terms.len());
        self.idx_buf.clear();
        self.val_buf.clear();
        for &(col, coeff) in &expr.terms {
            if coeff != 0 {
                self.col_in_rows[col as usize] += 1;
                row_terms.push((col, coeff));
                self.idx_buf.push(col);
                self.val_buf.push(coeff as f64);
            }
        }
        self.exact_rows.push((Some(adj), Some(adj), row_terms));
        unsafe {
            (self.lib.add_row)(
                self.ptr,
                adj as f64,
                adj as f64,
                self.idx_buf.len() as c_int,
                self.idx_buf.as_ptr(),
                self.val_buf.as_ptr(),
            );
        }
    }

    /// Indicator: `bin == 1 => expr >= rhs` (or if `negated`, `bin == 0 => expr >= rhs`).
    pub fn add_indicator_ge(&mut self, bin_col: i32, negated: bool, expr: &MipExpr, rhs: i64) {
        let (min_val, _) = expr.bounds(&self.col_int_bounds);
        if min_val >= rhs {
            return;
        }
        let m = rhs - min_val;
        let mut row = expr.clone();
        if !negated {
            row.add_term(bin_col, -m);
            self.add_ge(&row, rhs - m);
        } else {
            row.add_term(bin_col, m);
            self.add_ge(&row, rhs);
        }
    }

    /// Indicator: `bin == 1 => expr <= rhs` (or if `negated`, `bin == 0 => expr <= rhs`).
    pub fn add_indicator_le(&mut self, bin_col: i32, negated: bool, expr: &MipExpr, rhs: i64) {
        let (_, max_val) = expr.bounds(&self.col_int_bounds);
        if max_val <= rhs {
            return;
        }
        let m = max_val - rhs;
        let mut row = expr.clone();
        if !negated {
            row.add_term(bin_col, m);
            self.add_le(&row, rhs + m);
        } else {
            row.add_term(bin_col, -m);
            self.add_le(&row, rhs);
        }
    }

    /// Reifies `b == 1 <=> expr >= rhs`, returning binary column `b`.
    pub fn reify_ge(&mut self, expr: &MipExpr, rhs: i64) -> i32 {
        let (lo, hi) = expr.bounds(&self.col_int_bounds);
        let b = self.add_binary_var();
        if lo >= rhs {
            self.set_col_bounds(b, 1, 1);
            return b;
        }
        if hi < rhs {
            self.set_col_bounds(b, 0, 0);
            return b;
        }
        self.add_indicator_ge(b, false, expr, rhs);
        self.add_indicator_le(b, true, expr, rhs - 1);
        self.reified_indicators.push((b, expr.clone(), rhs));
        b
    }

    /// Zero-shifted McCormick linearization for `bin * expr = lo * bin + w` where `bin in {0,1}`
    /// and `w = bin * (expr - lo) in [0, hi - lo]` (zero hole `[1..lo-1]`, 3 rows instead of 4!).
    pub fn add_mccormick_product(&mut self, bin_col: i32, expr: &MipExpr) -> MipExpr {
        let (lo, hi) = expr.bounds(&self.col_int_bounds);
        if lo == hi {
            return MipExpr::var(bin_col, lo);
        }
        let span = hi - lo;
        let w = self.add_int_var(0, span);
        // 1) w <= span * bin
        let mut r1 = MipExpr::var(w, 1);
        r1.add_term(bin_col, -span);
        self.add_le(&r1, 0);
        // 2) w <= expr - lo  <=>  w - expr <= -lo
        let mut r2 = MipExpr::var(w, 1);
        r2.add_scaled(expr, -1);
        self.add_le(&r2, -lo);
        // 3) w >= (expr - lo) - span * (1 - bin)  <=>  w - expr - span * bin >= -(lo + span) = -hi
        let mut r3 = MipExpr::var(w, 1);
        r3.add_scaled(expr, -1);
        r3.add_term(bin_col, -span);
        self.add_ge(&r3, -hi);

        let mut out = MipExpr::var(w, 1);
        out.add_term(bin_col, lo);
        out
    }

    /// Clause over literals `(col, positive)`: `sum_{pos} col + sum_{neg} (1 - col) >= 1`.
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

    pub fn solve(&mut self, time_limit_secs: f64, out_cols: &mut Vec<f64>) -> HighsSolveResult {
        if self.trivially_infeasible {
            return HighsSolveResult::Infeasible;
        }
        let started = Instant::now();
        let eff_hard_dl = match (self.hard_deadline, thread_hard_deadline()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let eff_limit = match eff_hard_dl {
            Some(hdl) => {
                let left = hdl.saturating_duration_since(started).as_secs_f64();
                if left < 0.005 {
                    return HighsSolveResult::Unknown;
                }
                time_limit_secs.min(left)
            }
            None => time_limit_secs,
        };
        unsafe {
            (self.lib.set_string_option)(self.ptr, c"presolve".as_ptr(), c"on".as_ptr());
            (self.lib.set_double_option)(
                self.ptr,
                c"time_limit".as_ptr(),
                eff_limit.max(0.005),
            );
            let rc = (self.lib.run)(self.ptr);
            if rc == HIGHS_STATUS_ERROR {
                return HighsSolveResult::Unknown;
            }
            let st = (self.lib.get_model_status)(self.ptr);
            if st == HIGHS_MODEL_STATUS_INFEASIBLE {
                if !self.verify_presolve_off {
                    return HighsSolveResult::Infeasible;
                }
                // D73 / D83 / owner rule (2026-11-24): solver `Infeasible` counts as proof ONLY when
                // BOTH `presolve = "on"` AND `presolve = "off"` agree on `Infeasible`!
                let grace = if eff_limit >= 0.45 {
                    self.verify_grace_secs
                } else {
                    self.verify_grace_secs.min(eff_limit)
                };
                let mut rem = (eff_limit - started.elapsed().as_secs_f64()).max(grace);
                if let Some(hdl) = eff_hard_dl {
                    rem = rem.min(hdl.saturating_duration_since(Instant::now()).as_secs_f64());
                }
                if rem < 0.01 {
                    return HighsSolveResult::Unknown;
                }
                // Exact 128-bit integer Feasibility-Based Bound Tightening (FBBT) before running
                // `presolve = "off"`: tightens Big-M indicators and clause literals in pure overflow-proof
                // integer arithmetic (zero floating-point tolerances!) so `presolve = "off"` solves in ms!
                let mut wb = self.temp_bounds.clone();
                'fbbt: for _pass in 0..16 {
                    let mut changed = false;
                    for (b, expr, rhs) in &self.reified_indicators {
                        let idx = *b as usize;
                        if wb[idx].0 == wb[idx].1 {
                            continue;
                        }
                        let (lo, hi) = expr.bounds(&wb);
                        if lo >= *rhs && 1 <= wb[idx].1 {
                            wb[idx] = (1, 1);
                            changed = true;
                        } else if hi < *rhs && 0 >= wb[idx].0 {
                            wb[idx] = (0, 0);
                            changed = true;
                        }
                    }
                    for (opt_lb, opt_ub, terms) in &self.exact_rows {
                        let mut min_act = 0i128;
                        let mut max_act = 0i128;
                        for &(col, a) in terms {
                            let (l, u) = wb[col as usize];
                            let a128 = i128::from(a);
                            if a128 > 0 {
                                min_act += a128 * i128::from(l);
                                max_act += a128 * i128::from(u);
                            } else {
                                min_act += a128 * i128::from(u);
                                max_act += a128 * i128::from(l);
                            }
                        }
                        if let Some(lb) = *opt_lb {
                            let lb128 = i128::from(lb);
                            if max_act < lb128 {
                                break 'fbbt;
                            }
                            for &(col, a) in terms {
                                let c_idx = col as usize;
                                let (l, u) = wb[c_idx];
                                if l == u {
                                    continue;
                                }
                                let a128 = i128::from(a);
                                let contrib_max = if a128 > 0 {
                                    a128 * i128::from(u)
                                } else {
                                    a128 * i128::from(l)
                                };
                                let req = lb128 - (max_act - contrib_max);
                                if a128 > 0 {
                                    let new_l = -((-req).div_euclid(a128));
                                    if new_l > i128::from(u) {
                                        wb[c_idx] = (u, u);
                                        break 'fbbt;
                                    }
                                    if new_l > i128::from(l) {
                                        wb[c_idx].0 = new_l as i64;
                                        changed = true;
                                    }
                                } else {
                                    let abs_a = -a128;
                                    let new_u = (-req).div_euclid(abs_a);
                                    if new_u < i128::from(l) {
                                        wb[c_idx] = (l, l);
                                        break 'fbbt;
                                    }
                                    if new_u < i128::from(u) {
                                        wb[c_idx].1 = new_u as i64;
                                        changed = true;
                                    }
                                }
                            }
                        }
                        if let Some(ub) = *opt_ub {
                            let ub128 = i128::from(ub);
                            if min_act > ub128 {
                                break 'fbbt;
                            }
                            for &(col, a) in terms {
                                let c_idx = col as usize;
                                let (l, u) = wb[c_idx];
                                if l == u {
                                    continue;
                                }
                                let a128 = i128::from(a);
                                let contrib_min = if a128 > 0 {
                                    a128 * i128::from(l)
                                } else {
                                    a128 * i128::from(u)
                                };
                                let cap = ub128 - (min_act - contrib_min);
                                if a128 > 0 {
                                    let new_u = cap.div_euclid(a128);
                                    if new_u < i128::from(l) {
                                        wb[c_idx] = (l, l);
                                        break 'fbbt;
                                    }
                                    if new_u < i128::from(u) {
                                        wb[c_idx].1 = new_u as i64;
                                        changed = true;
                                    }
                                } else {
                                    let abs_a = -a128;
                                    let new_l = -(cap.div_euclid(abs_a));
                                    if new_l > i128::from(u) {
                                        wb[c_idx] = (u, u);
                                        break 'fbbt;
                                    }
                                    if new_l > i128::from(l) {
                                        wb[c_idx].0 = new_l as i64;
                                        changed = true;
                                    }
                                }
                            }
                        }
                    }
                    if !changed {
                        break;
                    }
                }
                let mut tightened: Vec<(i32, i64, i64)> = Vec::new();
                for (col_idx, &(nl, nu)) in wb.iter().enumerate() {
                    let prev = self.temp_bounds[col_idx];
                    if (nl, nu) != prev {
                        tightened.push((col_idx as i32, prev.0, prev.1));
                        (self.lib.change_col_bounds)(self.ptr, col_idx as i32, nl as f64, nu as f64);
                    }
                }
                // Clear objective during `presolve = "off"` feasibility check so dual simplex never
                // returns `kHighsModelStatusUnboundedOrInfeasible` (`9`) due to a non-zero cost vector!
                let had_obj = self.col_costs.iter().any(|&c| c != 0.0);
                if had_obj && self.num_cols > 0 {
                    let zeros = vec![0.0f64; self.num_cols as usize];
                    (self.lib.change_cols_cost_by_range)(
                        self.ptr,
                        0,
                        self.num_cols - 1,
                        zeros.as_ptr(),
                    );
                    (self.lib.change_objective_sense)(self.ptr, 1);
                }
                (self.lib.set_string_option)(self.ptr, c"presolve".as_ptr(), c"off".as_ptr());
                (self.lib.set_double_option)(self.ptr, c"time_limit".as_ptr(), rem);
                let rc_off = (self.lib.run)(self.ptr);
                // IMPORTANT: Read `model_status`, `primal_solution_status`, and `solution` BEFORE
                // restoring options/costs/bounds, because any `Highs_changeCol*` call resets `model_status` to `Notset (0)`!
                let st_off = if rc_off == HIGHS_STATUS_ERROR {
                    -1
                } else {
                    (self.lib.get_model_status)(self.ptr)
                };
                let mut sol_off: c_int = 0;
                let info_off = if rc_off == HIGHS_STATUS_ERROR {
                    -1
                } else {
                    (self.lib.get_int_info_value)(
                        self.ptr,
                        c"primal_solution_status".as_ptr(),
                        &mut sol_off,
                    )
                };
                let feasible_off = rc_off != HIGHS_STATUS_ERROR
                    && (st_off == HIGHS_MODEL_STATUS_OPTIMAL
                        || (info_off >= 0 && sol_off == HIGHS_SOLUTION_STATUS_FEASIBLE));
                if feasible_off {
                    let ncols = (self.lib.get_num_col)(self.ptr) as usize;
                    out_cols.resize(ncols, 0.0);
                    (self.lib.get_solution)(
                        self.ptr,
                        out_cols.as_mut_ptr(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                }

                (self.lib.set_string_option)(self.ptr, c"presolve".as_ptr(), c"on".as_ptr());
                if had_obj && self.num_cols > 0 {
                    (self.lib.change_cols_cost_by_range)(
                        self.ptr,
                        0,
                        self.num_cols - 1,
                        self.col_costs.as_ptr(),
                    );
                    (self.lib.change_objective_sense)(self.ptr, self.obj_sense);
                }
                for (b, p_lo, p_hi) in tightened {
                    (self.lib.change_col_bounds)(self.ptr, b, p_lo as f64, p_hi as f64);
                }
                if rc_off == HIGHS_STATUS_ERROR {
                    return HighsSolveResult::Unknown;
                }
                if st_off == HIGHS_MODEL_STATUS_INFEASIBLE {
                    return HighsSolveResult::Infeasible;
                }
                if feasible_off {
                    return HighsSolveResult::Feasible;
                }
                return HighsSolveResult::Unknown;
            }
            let mut sol_status: c_int = 0;
            let info_rc = (self.lib.get_int_info_value)(
                self.ptr,
                c"primal_solution_status".as_ptr(),
                &mut sol_status,
            );
            if st == HIGHS_MODEL_STATUS_OPTIMAL
                || (info_rc >= 0 && sol_status == HIGHS_SOLUTION_STATUS_FEASIBLE)
            {
                let ncols = (self.lib.get_num_col)(self.ptr) as usize;
                out_cols.resize(ncols, 0.0);
                (self.lib.get_solution)(
                    self.ptr,
                    out_cols.as_mut_ptr(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                return HighsSolveResult::Feasible;
            }
            let _ = HIGHS_MODEL_STATUS_TIME_LIMIT;
            HighsSolveResult::Unknown
        }
    }
}

impl Drop for HighsModel {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                (self.lib.destroy)(self.ptr);
            }
            self.ptr = ptr::null_mut();
        }
    }
}
