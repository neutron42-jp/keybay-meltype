use std::collections::BTreeSet;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{info, warn};

type FnInit = unsafe extern "C" fn(*const c_char) -> c_int;
type FnInitMozc = unsafe extern "C" fn(*const c_char, *const c_char) -> c_int;
type FnStartKeyCount = unsafe extern "C" fn();
type FnShutdown = unsafe extern "C" fn();
type FnImeCreate = unsafe extern "C" fn() -> *mut c_void;
type FnImeHandle = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char;
type FnImeDestroy = unsafe extern "C" fn(*mut c_void);
type FnLegacyHandleKey =
    unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, *const c_char, *const c_char) -> *mut c_char;
type FnLegacyRoleKey = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_char;
type FnLegacyCommit = unsafe extern "C" fn(*mut c_void) -> *mut c_char;
type FnLegacySelectCandidate = unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_char;
type FnLegacySetFlag = unsafe extern "C" fn(*mut c_void, c_int);
type FnDataDirectory = unsafe extern "C" fn() -> *mut c_char;
type FnVersion = unsafe extern "C" fn() -> *mut c_char;
type FnFree = unsafe extern "C" fn(*mut c_char);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RuntimeSource {
    #[default]
    Auto,
    System,
    Managed,
    Custom,
}

impl RuntimeSource {
    pub fn from_str_name(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "managed" => Self::Managed,
            "system" => Self::System,
            "custom" => Self::Custom,
            _ => Self::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::System => "system",
            Self::Managed => "managed",
            Self::Custom => "custom",
        }
    }
}

/// Inspects `dladdr` to find the directory containing the currently loaded `.so`
/// (or binary), returning `None` if unavailable.
pub fn self_library_dir() -> Option<PathBuf> {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    let sym = self_library_dir as *const c_void;
    let ok = unsafe { libc::dladdr(sym, &mut info) };
    if ok == 0 || info.dli_fname.is_null() {
        return None;
    }
    let path_str = unsafe { CStr::from_ptr(info.dli_fname) }.to_str().ok()?;
    Path::new(path_str).parent().map(Path::to_path_buf)
}

/// Walks upward from `self_library_dir()` (or current exe) to locate the module root
/// containing `keybay-module.toml`.
pub fn self_module_root() -> Option<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = self_library_dir() {
        roots.push(dir);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        roots.push(dir.to_path_buf());
    }
    for mut cur in roots {
        for _ in 0..4 {
            if cur.join("keybay-module.toml").is_file() {
                return Some(cur);
            }
            if !cur.pop() {
                break;
            }
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if manifest_dir.join("keybay-module.toml").is_file() {
        return Some(manifest_dir);
    }
    None
}

fn find_worker_bin() -> Option<PathBuf> {
    if std::env::var("KEYBAY_MELTYPE_INPROCESS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return None;
    }

    let mut candidates = Vec::new();
    if let Ok(env) = std::env::var("KEYBAY_MELTYPE_WORKER")
        && !env.trim().is_empty()
    {
        candidates.push(PathBuf::from(env.trim()));
    }
    if let Some(lib_dir) = self_library_dir() {
        candidates.push(lib_dir.join("keybay-meltype-worker"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("keybay-meltype-worker"));
    }
    if let Some(mod_root) = self_module_root() {
        candidates.push(mod_root.join("target/debug/keybay-meltype-worker"));
        candidates.push(mod_root.join("target/release/keybay-meltype-worker"));
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/release/keybay-meltype-worker"),
    );

    candidates.into_iter().find(|p| p.is_file())
}

fn fcitx5_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        dirs.push(PathBuf::from(xdg).join("fcitx5"));
    } else if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        dirs.push(PathBuf::from(home).join(".local/share/fcitx5"));
    }
    if let Ok(xdg_dirs) = std::env::var("XDG_DATA_DIRS") {
        for base in xdg_dirs.split(':').filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(base).join("fcitx5"));
        }
    }
    dirs.push(PathBuf::from("/usr/local/share/fcitx5"));
    dirs.push(PathBuf::from("/usr/share/fcitx5"));
    dirs
}

fn fcitx5_addon_lib_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(addon_dirs) = std::env::var("FCITX_ADDON_DIRS") {
        for p in addon_dirs.split(':').filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(p));
        }
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for bin_dir in std::env::split_paths(&path_os) {
            if bin_dir.join("fcitx5").is_file()
                && let Some(prefix) = bin_dir.parent()
            {
                dirs.push(prefix.join("lib64/fcitx5"));
                dirs.push(prefix.join("lib/fcitx5"));
            }
        }
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let h = PathBuf::from(home);
        dirs.push(h.join(".local/lib64/fcitx5"));
        dirs.push(h.join(".local/lib/fcitx5"));
    }
    for d in [
        "/usr/lib64/fcitx5",
        "/usr/lib/fcitx5",
        "/usr/lib/x86_64-linux-gnu/fcitx5",
        "/usr/lib/aarch64-linux-gnu/fcitx5",
        "/usr/local/lib64/fcitx5",
        "/usr/local/lib/fcitx5",
    ] {
        dirs.push(PathBuf::from(d));
    }
    dirs
}

fn extract_runtime_dirs_from_addon_bytes(bytes: &[u8]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for chunk in bytes.split(|&b| b == 0 || b == b'\n' || b == b'\r' || b == b'"' || b == b'\'') {
        if chunk.len() < 4 || chunk.len() > 512 || chunk[0] != b'/' {
            continue;
        }
        if !chunk.iter().all(|&b| b.is_ascii_graphic() || b == b' ') {
            continue;
        }
        let Ok(s) = std::str::from_utf8(chunk) else {
            continue;
        };
        let p = Path::new(s);
        let dir_opt = if p.file_name().and_then(|n| n.to_str()) == Some("libMeltypeNative.so") {
            p.parent().map(Path::to_path_buf)
        } else if p.join("libMeltypeNative.so").is_file() {
            Some(p.to_path_buf())
        } else {
            None
        };
        if let Some(dir) = dir_opt
            && dir.join("libMeltypeNative.so").is_file()
            && seen.insert(dir.clone())
        {
            out.push(dir);
        }
    }
    out
}

/// Automatically discovers Meltype runtime directories installed standalone for `fcitx5`
/// (`fcitx5/inputmethod/meltype*.conf`, `fcitx5/addon/meltype*.conf` -> `meltype.so`).
pub fn discover_fcitx5_meltype_dirs() -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut found = Vec::new();
    let mut addon_libs = BTreeSet::new();

    for data_dir in fcitx5_data_dirs() {
        let im_dir = data_dir.join("inputmethod");
        if let Ok(entries) = std::fs::read_dir(&im_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                let fname = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if !fname.starts_with("meltype") || !fname.ends_with(".conf") {
                    continue;
                }
                if let Ok(raw) = std::fs::read_to_string(&p) {
                    for line in raw.lines() {
                        if let Some(icon_path) = line.trim().strip_prefix("Icon=")
                            && let Some(parent) = Path::new(icon_path.trim()).parent()
                            && parent.join("libMeltypeNative.so").is_file()
                            && seen.insert(parent.to_path_buf())
                        {
                            found.push(parent.to_path_buf());
                        }
                    }
                }
            }
        }

        for sub in ["addon", "addons"] {
            let dir = data_dir.join(sub);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                let fname = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if !fname.starts_with("meltype") || !fname.ends_with(".conf") {
                    continue;
                }
                if let Ok(raw) = std::fs::read_to_string(&p) {
                    for line in raw.lines() {
                        if let Some(lib) = line.trim().strip_prefix("Library=") {
                            let clean = lib.trim();
                            if !clean.is_empty() {
                                addon_libs.insert(clean.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    if addon_libs.is_empty() {
        addon_libs.insert("meltype".to_string());
    }

    let lib_dirs = fcitx5_addon_lib_dirs();
    for lib_name in addon_libs {
        let so_filename = if lib_name.ends_with(".so") {
            lib_name
        } else {
            format!("{lib_name}.so")
        };
        for ldir in &lib_dirs {
            let so_path = ldir.join(&so_filename);
            if !so_path.is_file() {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&so_path) {
                for dir in extract_runtime_dirs_from_addon_bytes(&bytes) {
                    if seen.insert(dir.clone()) {
                        found.push(dir);
                    }
                }
            }
        }
    }

    found
}

fn managed_runtime_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        out.push(PathBuf::from(&xdg).join("keybay/meltype-runtime"));
        out.push(PathBuf::from(&xdg).join("keybay/modules/meltype/runtime"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let h = PathBuf::from(&home);
        out.push(h.join(".local/share/keybay/meltype-runtime"));
        out.push(h.join(".local/share/keybay/modules/meltype/runtime"));
        out.push(h.join(".config/keybay/modules/meltype/runtime"));
    }
    out
}

fn system_runtime_candidates() -> Vec<PathBuf> {
    let mut out = discover_fcitx5_meltype_dirs();
    for fallback in [
        "/opt/meltype",
        "/usr/lib64/meltype",
        "/usr/lib/meltype",
        "/usr/local/lib/meltype",
    ] {
        let p = PathBuf::from(fallback);
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

pub fn resolve_runtime_dir_with(
    source: RuntimeSource,
    custom_dir: Option<&Path>,
) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(custom) = custom_dir
        && !custom.as_os_str().is_empty()
    {
        candidates.push(custom.to_path_buf());
    }
    if let Ok(env) = std::env::var("MELTYPE_DIR")
        && !env.trim().is_empty()
    {
        candidates.push(PathBuf::from(env.trim()));
    }

    match source {
        RuntimeSource::Managed => {
            candidates.extend(managed_runtime_candidates());
            candidates.extend(system_runtime_candidates());
        }
        RuntimeSource::Auto | RuntimeSource::System | RuntimeSource::Custom => {
            candidates.extend(system_runtime_candidates());
            candidates.extend(managed_runtime_candidates());
        }
    }

    candidates
        .into_iter()
        .find(|dir| dir.join("libMeltypeNative.so").is_file())
}

pub fn resolve_runtime_dir() -> Option<PathBuf> {
    resolve_runtime_dir_with(RuntimeSource::Auto, None)
}

pub fn default_meltype_data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MELTYPE_DATA_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("Meltype");
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".local/share/Meltype");
    }
    PathBuf::from("/tmp/Meltype")
}

unsafe fn load_symbol<T: Copy>(handle: *mut c_void, name: &str) -> Result<T> {
    let cname = CString::new(name)?;
    unsafe {
        let ptr = libc::dlsym(handle, cname.as_ptr());
        if ptr.is_null() {
            bail!("missing symbol '{name}' in libMeltypeNative.so");
        }
        Ok(std::mem::transmute_copy(&ptr))
    }
}

unsafe fn try_symbol<T: Copy>(handle: *mut c_void, name: &str) -> Option<T> {
    let cname = CString::new(name).ok()?;
    unsafe {
        let ptr = libc::dlsym(handle, cname.as_ptr());
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute_copy(&ptr))
        }
    }
}

enum MeltypeAbi {
    UnifiedJson {
        fn_shutdown: FnShutdown,
        fn_ime_handle: FnImeHandle,
    },
    LegacyC {
        fn_handle_key: FnLegacyHandleKey,
        fn_role_key: Option<FnLegacyRoleKey>,
        fn_commit: FnLegacyCommit,
        fn_select_candidate: FnLegacySelectCandidate,
        fn_set_direct: FnLegacySetFlag,
        fn_set_can_delete: FnLegacySetFlag,
    },
}

/// Direct NativeAOT `libMeltypeNative.so` C API wrapper supporting both the newer unified
/// JSON ABI (`meltype_ime_handle`) and standalone fcitx5 legacy C ABI (`meltype_handle_key`).
pub struct MeltypeNativeLib {
    _lib_handle: *mut c_void,
    runtime_dir: PathBuf,
    abi: MeltypeAbi,
    fn_ime_create: FnImeCreate,
    fn_ime_destroy: FnImeDestroy,
    fn_data_directory: Option<FnDataDirectory>,
    fn_version: Option<FnVersion>,
    fn_free: FnFree,
}

unsafe impl Send for MeltypeNativeLib {}
unsafe impl Sync for MeltypeNativeLib {}

static GLOBAL_DIRECT_MELTYPE: OnceLock<std::result::Result<Arc<MeltypeNativeLib>, String>> =
    OnceLock::new();

impl MeltypeNativeLib {
    pub fn global() -> Result<Arc<Self>> {
        let res = GLOBAL_DIRECT_MELTYPE
            .get_or_init(|| Self::load_from_default(None).map(Arc::new).map_err(|e| e.to_string()));
        match res {
            Ok(lib) => Ok(lib.clone()),
            Err(msg) => Err(anyhow!("{msg}")),
        }
    }

    pub fn load_from_default(override_dir: Option<&Path>) -> Result<Self> {
        let dir = resolve_runtime_dir_with(RuntimeSource::Auto, override_dir).ok_or_else(|| {
            anyhow!(
                "libMeltypeNative.so not found (checked fcitx5 standalone addons, /opt/meltype, keybay/meltype-runtime, and MELTYPE_DIR)"
            )
        })?;
        Self::load_from_dir(&dir)
    }

    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        let so_path = dir.join("libMeltypeNative.so");
        let c_so = CString::new(so_path.to_string_lossy().as_bytes())
            .context("invalid libMeltypeNative.so path")?;

        let handle = unsafe { libc::dlopen(c_so.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            let err = unsafe {
                let p = libc::dlerror();
                if p.is_null() {
                    "unknown dlopen error".to_string()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            };
            bail!("failed to dlopen {}: {err}", so_path.display());
        }

        let fn_free: FnFree = unsafe { load_symbol(handle, "meltype_free")? };
        let fn_data_directory: Option<FnDataDirectory> =
            unsafe { try_symbol(handle, "meltype_data_directory") };
        let fn_version: Option<FnVersion> = unsafe { try_symbol(handle, "meltype_version") };

        let maybe_ime_handle: Option<FnImeHandle> = unsafe { try_symbol(handle, "meltype_ime_handle") };
        if let Some(fn_ime_handle) = maybe_ime_handle {
            let fn_init: FnInit = unsafe { load_symbol(handle, "meltype_init")? };
            let fn_start_key_count: Option<FnStartKeyCount> =
                unsafe { try_symbol(handle, "meltype_start_key_count") };
            let fn_shutdown: FnShutdown = unsafe { load_symbol(handle, "meltype_shutdown")? };
            let fn_ime_create: FnImeCreate = unsafe { load_symbol(handle, "meltype_ime_create")? };
            let fn_ime_destroy: FnImeDestroy =
                unsafe { load_symbol(handle, "meltype_ime_destroy")? };

            let c_dir = CString::new(dir.to_string_lossy().as_bytes())?;
            let ok = unsafe { fn_init(c_dir.as_ptr()) };
            if ok == 0 {
                warn!(
                    dir = %dir.display(),
                    "meltype_init returned 0 (Mozc helper missing; conversion may stay kana)"
                );
            } else {
                info!(dir = %dir.display(), "meltype_init (unified JSON ABI) succeeded");
            }
            if let Some(start_kc) = fn_start_key_count {
                unsafe { start_kc() };
            }

            return Ok(Self {
                _lib_handle: handle,
                runtime_dir: dir.to_path_buf(),
                abi: MeltypeAbi::UnifiedJson {
                    fn_shutdown,
                    fn_ime_handle,
                },
                fn_ime_create,
                fn_ime_destroy,
                fn_data_directory,
                fn_version,
                fn_free,
            });
        }

        // Legacy standalone fcitx5/IBus Meltype ABI (`meltype_init_mozc` + `meltype_handle_key`).
        let fn_init_mozc: FnInitMozc = unsafe { load_symbol(handle, "meltype_init_mozc")? };
        let fn_create: FnImeCreate = unsafe { load_symbol(handle, "meltype_create")? };
        let fn_destroy: FnImeDestroy = unsafe { load_symbol(handle, "meltype_destroy")? };
        let fn_handle_key: FnLegacyHandleKey =
            unsafe { load_symbol(handle, "meltype_handle_key")? };
        let fn_role_key: Option<FnLegacyRoleKey> =
            unsafe { try_symbol(handle, "meltype_role_key") };
        let fn_commit: FnLegacyCommit = unsafe { load_symbol(handle, "meltype_commit")? };
        let fn_select_candidate: FnLegacySelectCandidate =
            unsafe { load_symbol(handle, "meltype_select_candidate")? };
        let fn_set_direct: FnLegacySetFlag = unsafe { load_symbol(handle, "meltype_set_direct")? };
        let fn_set_can_delete: FnLegacySetFlag =
            unsafe { load_symbol(handle, "meltype_set_can_delete")? };

        let mozc_helper = dir.join("mozc/meltype_mozc_helper");
        let c_mozc = CString::new(mozc_helper.to_string_lossy().as_bytes())?;
        let ok = unsafe { fn_init_mozc(c_mozc.as_ptr(), ptr::null()) };
        if ok == 0 {
            warn!(
                dir = %dir.display(),
                "meltype_init_mozc returned 0 (Mozc helper missing; conversion may stay kana)"
            );
        } else {
            info!(dir = %dir.display(), "meltype_init_mozc (legacy standalone fcitx5 ABI) succeeded");
        }

        Ok(Self {
            _lib_handle: handle,
            runtime_dir: dir.to_path_buf(),
            abi: MeltypeAbi::LegacyC {
                fn_handle_key,
                fn_role_key,
                fn_commit,
                fn_select_candidate,
                fn_set_direct,
                fn_set_can_delete,
            },
            fn_ime_create: fn_create,
            fn_ime_destroy: fn_destroy,
            fn_data_directory,
            fn_version,
            fn_free,
        })
    }

    pub fn abi_name(&self) -> &'static str {
        match &self.abi {
            MeltypeAbi::UnifiedJson { .. } => "unified-json",
            MeltypeAbi::LegacyC { .. } => "legacy-c",
        }
    }

    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    pub fn version(&self) -> Option<String> {
        let f = self.fn_version?;
        unsafe {
            let p = f();
            self.take_c_str(p)
        }
    }

    pub fn data_directory(&self) -> PathBuf {
        if let Some(f) = self.fn_data_directory {
            let p = unsafe { f() };
            if let Some(s) = unsafe { self.take_c_str(p) }
                && !s.is_empty()
            {
                return PathBuf::from(s);
            }
        }
        default_meltype_data_dir()
    }

    pub fn create_direct_host(self: &Arc<Self>) -> Result<MeltypeDirectHost> {
        let ptr = unsafe { (self.fn_ime_create)() };
        if ptr.is_null() {
            bail!("meltype session creation returned null");
        }
        Ok(MeltypeDirectHost {
            lib: self.clone(),
            ptr,
            legacy_state: Mutex::new(LegacySessionState {
                direct: false,
                can_delete: true,
            }),
        })
    }

    pub fn shutdown(&self) {
        if let MeltypeAbi::UnifiedJson { fn_shutdown, .. } = &self.abi {
            unsafe { fn_shutdown() };
        }
    }

    unsafe fn take_c_str(&self, ptr: *mut c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        unsafe { (self.fn_free)(ptr) };
        Some(s)
    }
}

#[derive(Debug, Clone, Copy)]
struct LegacySessionState {
    direct: bool,
    can_delete: bool,
}

pub struct MeltypeDirectHost {
    lib: Arc<MeltypeNativeLib>,
    ptr: *mut c_void,
    legacy_state: Mutex<LegacySessionState>,
}

unsafe impl Send for MeltypeDirectHost {}

fn kana_to_romaji(input: &str) -> String {
    let chars: Vec<char> = input
        .chars()
        .map(|c| {
            // Normalize fullwidth katakana (ァ..ヶ) to hiragana for romaji lookup.
            if ('\u{30A1}'..='\u{30F6}').contains(&c) {
                char::from_u32(c as u32 - 0x60).unwrap_or(c)
            } else {
                c
            }
        })
        .collect();

    fn lookup_digraph(a: char, b: char) -> Option<&'static str> {
        Some(match (a, b) {
            ('き', 'ゃ') => "kya", ('き', 'ゅ') => "kyu", ('き', 'ょ') => "kyo",
            ('ぎ', 'ゃ') => "gya", ('ぎ', 'ゅ') => "gyu", ('ぎ', 'ょ') => "gyo",
            ('し', 'ゃ') => "sha", ('し', 'ゅ') => "shu", ('し', 'ょ') => "sho",
            ('じ', 'ゃ') => "ja",  ('じ', 'ゅ') => "ju",  ('じ', 'ょ') => "jo",
            ('ち', 'ゃ') => "cha", ('ち', 'ゅ') => "chu", ('ち', 'ょ') => "cho",
            ('ぢ', 'ゃ') => "dya", ('ぢ', 'ゅ') => "dyu", ('ぢ', 'ょ') => "dyo",
            ('に', 'ゃ') => "nya", ('に', 'ゅ') => "nyu", ('に', 'ょ') => "nyo",
            ('ひ', 'ゃ') => "hya", ('ひ', 'ゅ') => "hyu", ('ひ', 'ょ') => "hyo",
            ('び', 'ゃ') => "bya", ('び', 'ゅ') => "byu", ('び', 'ょ') => "byo",
            ('ぴ', 'ゃ') => "pya", ('ぴ', 'ゅ') => "pyu", ('ぴ', 'ょ') => "pyo",
            ('み', 'ゃ') => "mya", ('み', 'ゅ') => "myu", ('み', 'ょ') => "myo",
            ('り', 'ゃ') => "rya", ('り', 'ゅ') => "ryu", ('り', 'ょ') => "ryo",
            ('ふ', 'ぁ') => "fa",  ('ふ', 'ぃ') => "fi",  ('ふ', 'ぇ') => "fe", ('ふ', 'ぉ') => "fo",
            ('て', 'ぃ') => "thi", ('で', 'ぃ') => "dhi",
            ('う', 'ぃ') => "wi",  ('う', 'ぇ') => "we",  ('う', 'ぉ') => "wo",
            _ => return None,
        })
    }

    fn lookup_mono(c: char) -> Option<&'static str> {
        Some(match c {
            'あ' => "a",  'い' => "i",   'う' => "u",   'え' => "e",  'お' => "o",
            'か' => "ka", 'き' => "ki",  'く' => "ku",  'け' => "ke", 'こ' => "ko",
            'が' => "ga", 'ぎ' => "gi",  'ぐ' => "gu",  'げ' => "ge", 'ご' => "go",
            'さ' => "sa", 'し' => "si",  'す' => "su",  'せ' => "se", 'そ' => "so",
            'ざ' => "za", 'じ' => "zi",  'ず' => "zu",  'ぜ' => "ze", 'ぞ' => "zo",
            'た' => "ta", 'ち' => "ti",  'つ' => "tu",  'て' => "te", 'と' => "to",
            'だ' => "da", 'ぢ' => "di",  'づ' => "du",  'で' => "de", 'ど' => "do",
            'な' => "na", 'に' => "ni",  'ぬ' => "nu",  'ね' => "ne", 'の' => "no",
            'は' => "ha", 'ひ' => "hi",  'ふ' => "hu",  'へ' => "he", 'ほ' => "ho",
            'ば' => "ba", 'び' => "bi",  'ぶ' => "bu",  'べ' => "be", 'ぼ' => "bo",
            'ぱ' => "pa", 'ぴ' => "pi",  'ぷ' => "pu",  'ぺ' => "pe", 'ぽ' => "po",
            'ま' => "ma", 'み' => "mi",  'む' => "mu",  'め' => "me", 'も' => "mo",
            'や' => "ya", 'ゆ' => "yu",  'よ' => "yo",
            'ら' => "ra", 'り' => "ri",  'る' => "ru",  'れ' => "re", 'ろ' => "ro",
            'わ' => "wa", 'を' => "wo",  'ん' => "nn",
            'ぁ' => "xa", 'ぃ' => "xi",  'ぅ' => "xu",  'ぇ' => "xe", 'ぉ' => "xo",
            'ゃ' => "xya",'ゅ' => "xyu", 'ょ' => "xyo", 'っ' => "xtu",
            'ー' => "-",  '、' => ",",   '。' => ".",
            _ => return None,
        })
    }

    let mut out = String::with_capacity(chars.len() * 2);
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == 'っ' && i + 1 < chars.len() {
            let next_rom = if i + 2 < chars.len() {
                lookup_digraph(chars[i + 1], chars[i + 2]).or_else(|| lookup_mono(chars[i + 1]))
            } else {
                lookup_mono(chars[i + 1])
            };
            if let Some(r) = next_rom
                && let Some(first) = r.chars().next()
                && first.is_ascii_alphabetic()
                && !matches!(first, 'a' | 'i' | 'u' | 'e' | 'o' | 'n')
            {
                out.push(first);
                i += 1;
                continue;
            }
        }
        if i + 1 < chars.len()
            && let Some(r) = lookup_digraph(chars[i], chars[i + 1])
        {
            out.push_str(r);
            i += 2;
            continue;
        }
        if let Some(r) = lookup_mono(chars[i]) {
            out.push_str(r);
        } else {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

fn legacy_vk_for_char(ch: i32) -> i32 {
    if (b'A' as i32..=b'Z' as i32).contains(&ch) || (b'0' as i32..=b'9' as i32).contains(&ch) {
        ch
    } else if (b'a' as i32..=b'z' as i32).contains(&ch) {
        ch - 0x20
    } else {
        match ch as u32 {
            0x2C => 0xBC, // ','
            0x2E => 0xBE, // '.'
            0x2D => 0xBD, // '-'
            0x2F => 0xBF, // '/'
            0x5B => 0xDB, // '['
            0x5D => 0xDD, // ']'
            0x20 => 0x20, // Space
            _ => 0x07,    // OTHER_CHARACTER_KEY
        }
    }
}

fn build_meltype_output_from_legacy(raw_opt: Option<&str>, direct: bool) -> Result<String> {
    let language_mode = if direct { "Alphanumeric" } else { "Japanese" };
    let empty = || {
        serde_json::json!({
            "state": {
                "handlesInput": !direct,
                "imeOpen": !direct,
                "languageMode": language_mode,
                "modeIndicatorMs": 0,
            },
            "result": {
                "consumed": false,
                "commits": [],
                "view": Value::Null,
            }
        })
        .to_string()
    };

    let Some(raw) = raw_opt else {
        return Ok(empty());
    };
    let legacy: Value = serde_json::from_str(raw)
        .with_context(|| format!("invalid legacy Meltype JSON: {raw}"))?;

    let consumed = legacy
        .get("consumed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let mut commits = Vec::new();
    if let Some(arr) = legacy.get("commits").and_then(|v| v.as_array()) {
        for c in arr {
            let text = c
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let delete_before = c
                .get("deleteBefore")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let remove_before = if delete_before > 0 {
                c.get("expect")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            } else {
                None
            };
            commits.push(serde_json::json!({
                "text": text,
                "removeBefore": remove_before,
                "moveCaretBack": 0,
            }));
        }
    }

    let view = legacy.get("view").and_then(|v| v.as_object()).map(|v| {
        let text = v
            .get("committed")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| v.get("text").and_then(|x| x.as_str()))
            .unwrap_or("");
        let converting = v
            .get("converting")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let clauses = v
            .get("clauses")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        let selected_clause = v
            .get("selectedClause")
            .and_then(|x| x.as_i64())
            .unwrap_or(-1);
        let caret_back = v.get("caretBack").and_then(|x| x.as_i64()).unwrap_or(0);
        let hint = v.get("hint").and_then(|x| x.as_str()).unwrap_or("");
        let spelling = v
            .get("suggestion")
            .and_then(|x| x.as_str())
            .map(Value::from)
            .unwrap_or(Value::Null);
        let typed_keys = v
            .get("typedKeys")
            .and_then(|x| x.as_str())
            .map(Value::from)
            .unwrap_or(Value::Null);

        let cand_val = v
            .get("candidates")
            .and_then(|x| x.as_array())
            .filter(|arr| !arr.is_empty())
            .map(|items| {
                let selected = v
                    .get("selectedIndex")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0);
                let meaning = v
                    .get("meaning")
                    .and_then(|x| x.as_str())
                    .map(Value::from)
                    .unwrap_or(Value::Null);
                serde_json::json!({
                    "items": items,
                    "notes": [],
                    "numbered": true,
                    "selected": selected,
                    "selectedMeaning": meaning,
                })
            })
            .unwrap_or(Value::Null);

        serde_json::json!({
            "text": text,
            "converting": converting,
            "clauses": clauses,
            "selectedClause": selected_clause,
            "caretBack": caret_back,
            "hint": hint,
            "spellingSuggestion": spelling,
            "typedKeys": typed_keys,
            "candidates": cand_val,
        })
    });

    Ok(serde_json::json!({
        "state": {
            "handlesInput": !direct,
            "imeOpen": !direct,
            "languageMode": language_mode,
            "modeIndicatorMs": 0,
        },
        "result": {
            "consumed": consumed,
            "commits": commits,
            "view": view,
        }
    })
    .to_string())
}

impl MeltypeDirectHost {
    pub fn handle_json(&self, event_json: &str) -> Result<String> {
        match &self.lib.abi {
            MeltypeAbi::UnifiedJson { fn_ime_handle, .. } => {
                let c_in = CString::new(event_json).context("null byte in ImeEvent JSON")?;
                let out_ptr = unsafe { fn_ime_handle(self.ptr, c_in.as_ptr()) };
                if out_ptr.is_null() {
                    bail!("meltype_ime_handle returned null");
                }
                unsafe { self.lib.take_c_str(out_ptr) }
                    .ok_or_else(|| anyhow!("failed to decode meltype_ime_handle output"))
            }
            MeltypeAbi::LegacyC {
                fn_handle_key,
                fn_role_key,
                fn_commit,
                fn_select_candidate,
                fn_set_direct,
                fn_set_can_delete,
            } => {
                let ev: Value = serde_json::from_str(event_json)?;
                let ev_type = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
                let field = ev.get("field");
                let composing = field
                    .and_then(|f| f.get("composing"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let can_remove = field
                    .and_then(|f| f.get("canRemove"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);

                let mut st = self
                    .legacy_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if st.can_delete != can_remove {
                    st.can_delete = can_remove;
                    unsafe { fn_set_can_delete(self.ptr, if can_remove { 1 } else { 0 }) };
                }

                let raw_ptr = match ev_type {
                    "KeyPressed" => {
                        let key = ev.get("key");
                        let raw_vk = key.and_then(|k| k.get("vk")).and_then(|v| v.as_i64()).unwrap_or(0) as c_int;
                        let ch = key.and_then(|k| k.get("ch")).and_then(|v| v.as_i64()).unwrap_or(0) as c_int;
                        let vk = if raw_vk == 0 && ch > 0 {
                            legacy_vk_for_char(ch)
                        } else {
                            raw_vk
                        };
                        let shift = key.and_then(|k| k.get("shift")).and_then(|v| v.as_bool()).unwrap_or(false);
                        let ctrl = key.and_then(|k| k.get("ctrl")).and_then(|v| v.as_bool()).unwrap_or(false);
                        let alt = key.and_then(|k| k.get("alt")).and_then(|v| v.as_bool()).unwrap_or(false);
                        let cmd = key.and_then(|k| k.get("command")).and_then(|v| v.as_bool()).unwrap_or(false);
                        let mods = (if shift { 1 } else { 0 })
                            | (if ctrl { 2 } else { 0 })
                            | (if alt { 4 } else { 0 })
                            | (if cmd { 8 } else { 0 });

                        let selection = field
                            .and_then(|f| f.get("selection"))
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty());

                        if vk == 0x1C
                            && let Some(sel) = selection
                        {
                            let romaji = kana_to_romaji(sel);
                            for c in romaji.chars() {
                                let cvk = legacy_vk_for_char(c as i32);
                                let p = unsafe {
                                    fn_handle_key(
                                        self.ptr,
                                        cvk,
                                        c as c_int,
                                        0,
                                        ptr::null(),
                                        ptr::null(),
                                    )
                                };
                                let _ = unsafe { self.lib.take_c_str(p) };
                            }
                            unsafe {
                                fn_handle_key(self.ptr, 0x20, 0x20, 0, ptr::null(), ptr::null())
                            }
                        } else if !st.direct
                            && matches!(vk, 0x1C | 0x1D | 0x15)
                            && let Some(role_fn) = fn_role_key
                        {
                            let p = unsafe { role_fn(self.ptr, vk) };
                            if !p.is_null() {
                                p
                            } else {
                                ptr::null_mut()
                            }
                        } else {
                            let before_str = (!composing)
                                .then(|| field.and_then(|f| f.get("before")).and_then(|v| v.as_str()))
                                .flatten()
                                .filter(|s| !s.is_empty());
                            let after_str = (!composing)
                                .then(|| field.and_then(|f| f.get("after")).and_then(|v| v.as_str()))
                                .flatten()
                                .filter(|s| !s.is_empty());
                            let c_before = before_str.and_then(|s| CString::new(s).ok());
                            let c_after = after_str.and_then(|s| CString::new(s).ok());
                            unsafe {
                                fn_handle_key(
                                    self.ptr,
                                    vk,
                                    ch,
                                    mods,
                                    c_before.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                                    c_after.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                                )
                            }
                        }
                    }
                    "CommitRequested" => {
                        if composing {
                            unsafe { fn_set_can_delete(self.ptr, 0) };
                        }
                        let p = unsafe { fn_commit(self.ptr) };
                        if composing {
                            unsafe { fn_set_can_delete(self.ptr, if st.can_delete { 1 } else { 0 }) };
                        }
                        p
                    }
                    "CandidateClicked" => {
                        let idx = ev.get("index").and_then(|v| v.as_i64()).unwrap_or(0) as c_int;
                        unsafe { fn_select_candidate(self.ptr, idx) }
                    }
                    "JapaneseModeSelected" => {
                        let p = unsafe { fn_commit(self.ptr) };
                        st.direct = false;
                        unsafe { fn_set_direct(self.ptr, 0) };
                        p
                    }
                    "AlphanumericModeSelected" => {
                        let p = unsafe { fn_commit(self.ptr) };
                        st.direct = true;
                        unsafe { fn_set_direct(self.ptr, 1) };
                        p
                    }
                    "ModeToggleRequested" => {
                        let p = unsafe { fn_commit(self.ptr) };
                        st.direct = !st.direct;
                        unsafe { fn_set_direct(self.ptr, if st.direct { 1 } else { 0 }) };
                        p
                    }
                    _ => ptr::null_mut(),
                };

                let raw_opt = unsafe { self.lib.take_c_str(raw_ptr) };
                build_meltype_output_from_legacy(raw_opt.as_deref(), st.direct)
            }
        }
    }
}

impl Drop for MeltypeDirectHost {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.lib.fn_ime_destroy)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub version: Option<String>,
    pub abi: String,
    pub runtime_dir: PathBuf,
    pub data_dir: PathBuf,
    pub mode: String,
    pub generation: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum WorkerReq<'a> {
    Info,
    Create,
    Handle { host_id: u64, event_json: &'a str },
    Destroy { host_id: u64 },
    Shutdown,
}

#[derive(Debug, Deserialize)]
struct WorkerResp {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    host_id: Option<u64>,
    #[serde(default)]
    raw: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    abi: Option<String>,
    #[serde(default)]
    runtime_dir: Option<String>,
    #[serde(default)]
    data_dir: Option<String>,
}

struct WorkerProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    runtime_dir: PathBuf,
    cached_info: RuntimeInfo,
}

impl WorkerProcess {
    fn spawn(worker_bin: &Path, runtime_dir: &Path, generation: u64) -> Result<Self> {
        let mut cmd = Command::new(worker_bin);
        cmd.arg("--runtime-dir")
            .arg(runtime_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {}", worker_bin.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("meltype worker stdin unavailable"))?;
        let stdout = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| anyhow!("meltype worker stdout unavailable"))?,
        );
        let placeholder = RuntimeInfo {
            version: None,
            abi: "unknown".into(),
            runtime_dir: runtime_dir.to_path_buf(),
            data_dir: default_meltype_data_dir(),
            mode: "worker".into(),
            generation,
        };
        let mut proc = Self {
            child,
            stdin,
            stdout,
            runtime_dir: runtime_dir.to_path_buf(),
            cached_info: placeholder,
        };
        let resp = proc.rpc(&WorkerReq::Info)?;
        proc.cached_info = RuntimeInfo {
            version: resp.version,
            abi: resp.abi.unwrap_or_else(|| "unknown".into()),
            runtime_dir: resp
                .runtime_dir
                .map(PathBuf::from)
                .unwrap_or_else(|| runtime_dir.to_path_buf()),
            data_dir: resp
                .data_dir
                .map(PathBuf::from)
                .unwrap_or_else(default_meltype_data_dir),
            mode: "worker".into(),
            generation,
        };
        info!(
            dir = %proc.cached_info.runtime_dir.display(),
            version = ?proc.cached_info.version,
            abi = %proc.cached_info.abi,
            generation,
            "started meltype worker process"
        );
        Ok(proc)
    }

    fn rpc(&mut self, req: &WorkerReq<'_>) -> Result<WorkerResp> {
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .context("failed to write request to meltype worker")?;
        self.stdin
            .flush()
            .context("failed to flush request to meltype worker")?;

        let mut resp_line = String::new();
        let n = self
            .stdout
            .read_line(&mut resp_line)
            .context("failed to read response from meltype worker")?;
        if n == 0 {
            bail!("meltype worker closed stdout unexpectedly");
        }
        let resp: WorkerResp = serde_json::from_str(resp_line.trim_end())
            .with_context(|| format!("invalid worker response JSON: {}", resp_line.trim()))?;
        if !resp.ok {
            bail!(
                "{}",
                resp.error
                    .unwrap_or_else(|| "unknown error in meltype worker".into())
            );
        }
        Ok(resp)
    }
}

impl Drop for WorkerProcess {
    fn drop(&mut self) {
        let _ = self.rpc(&WorkerReq::Shutdown);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum BackendInstance {
    Uninitialized,
    Worker(WorkerProcess),
    Direct(Arc<MeltypeNativeLib>),
}

struct RuntimeState {
    source: RuntimeSource,
    custom_dir: Option<PathBuf>,
    generation: u64,
    backend: BackendInstance,
}

impl RuntimeState {
    fn resolved_dir(&self) -> Option<PathBuf> {
        resolve_runtime_dir_with(self.source, self.custom_dir.as_deref())
    }

    fn ensure_backend(&mut self) -> Result<()> {
        match &mut self.backend {
            BackendInstance::Worker(w) => {
                if matches!(w.child.try_wait(), Ok(None)) {
                    return Ok(());
                }
                warn!("meltype worker exited unexpectedly; respawning");
                self.generation += 1;
                self.backend = BackendInstance::Uninitialized;
            }
            BackendInstance::Direct(_) => return Ok(()),
            BackendInstance::Uninitialized => {}
        }

        let dir = self.resolved_dir().ok_or_else(|| {
            anyhow!(
                "libMeltypeNative.so not found (checked fcitx5 standalone addons, /opt/meltype, keybay/meltype-runtime, and MELTYPE_DIR)"
            )
        })?;

        if let Some(worker_bin) = find_worker_bin() {
            let proc = WorkerProcess::spawn(&worker_bin, &dir, self.generation)?;
            self.backend = BackendInstance::Worker(proc);
            Ok(())
        } else {
            let lib = MeltypeNativeLib::load_from_dir(&dir)
                .map(Arc::new)
                .or_else(|_| MeltypeNativeLib::global())?;
            self.backend = BackendInstance::Direct(lib);
            Ok(())
        }
    }
}

/// Process-isolated Meltype runtime manager with automatic fcitx5 addon discovery and dual-ABI support.
pub struct MeltypeRuntime {
    state: Mutex<RuntimeState>,
}

static GLOBAL_RUNTIME: OnceLock<MeltypeRuntime> = OnceLock::new();

impl MeltypeRuntime {
    pub fn global() -> &'static Self {
        GLOBAL_RUNTIME.get_or_init(|| Self {
            state: Mutex::new(RuntimeState {
                source: RuntimeSource::Auto,
                custom_dir: None,
                generation: 1,
                backend: BackendInstance::Uninitialized,
            }),
        })
    }

    pub fn generation(&self) -> u64 {
        self.state
            .lock()
            .expect("meltype runtime lock poisoned")
            .generation
    }

    pub fn resolved_runtime_dir(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .expect("meltype runtime lock poisoned")
            .resolved_dir()
    }

    pub fn configure_and_ensure(
        &self,
        source: RuntimeSource,
        custom_dir: Option<PathBuf>,
    ) -> Result<bool> {
        let clean_custom = custom_dir.filter(|p| !p.as_os_str().is_empty());
        let mut guard = self.state.lock().expect("meltype runtime lock poisoned");
        guard.source = source;
        guard.custom_dir = clean_custom;
        let next_dir = guard.resolved_dir();

        let needs_restart = match (&guard.backend, &next_dir) {
            (BackendInstance::Worker(w), Some(target)) => {
                let a = std::fs::canonicalize(&w.runtime_dir)
                    .unwrap_or_else(|_| w.runtime_dir.clone());
                let b = std::fs::canonicalize(target).unwrap_or_else(|_| target.clone());
                a != b
            }
            _ => false,
        };

        if needs_restart {
            guard.generation += 1;
            guard.backend = BackendInstance::Uninitialized;
            guard.ensure_backend()?;
            return Ok(true);
        }

        if matches!(guard.backend, BackendInstance::Uninitialized) {
            guard.ensure_backend()?;
        }
        Ok(false)
    }

    pub fn warm_up(&self) -> Result<()> {
        let mut guard = self.state.lock().expect("meltype runtime lock poisoned");
        guard.ensure_backend()
    }

    pub fn restart_if_running(&self) -> Result<bool> {
        let mut guard = self.state.lock().expect("meltype runtime lock poisoned");
        if matches!(guard.backend, BackendInstance::Worker(_)) {
            guard.generation += 1;
            guard.backend = BackendInstance::Uninitialized;
            guard.ensure_backend()?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn restart(&self) -> Result<RuntimeInfo> {
        let mut guard = self.state.lock().expect("meltype runtime lock poisoned");
        if matches!(guard.backend, BackendInstance::Worker(_))
            || matches!(guard.backend, BackendInstance::Uninitialized)
            || find_worker_bin().is_some()
        {
            guard.generation += 1;
            guard.backend = BackendInstance::Uninitialized;
            guard.ensure_backend()?;
        } else {
            bail!(
                "meltype is running in-process without keybay-meltype-worker; restart host to reload libMeltypeNative.so"
            );
        }
        Ok(self.info_from_locked(&guard))
    }

    pub fn info(&self) -> Result<RuntimeInfo> {
        let mut guard = self.state.lock().expect("meltype runtime lock poisoned");
        guard.ensure_backend()?;
        Ok(self.info_from_locked(&guard))
    }

    fn info_from_locked(&self, guard: &RuntimeState) -> RuntimeInfo {
        match &guard.backend {
            BackendInstance::Worker(w) => w.cached_info.clone(),
            BackendInstance::Direct(lib) => RuntimeInfo {
                version: lib.version(),
                abi: lib.abi_name().to_string(),
                runtime_dir: lib.runtime_dir().to_path_buf(),
                data_dir: lib.data_directory(),
                mode: "in-process".into(),
                generation: guard.generation,
            },
            BackendInstance::Uninitialized => RuntimeInfo {
                version: None,
                abi: "uninitialized".into(),
                runtime_dir: guard.resolved_dir().unwrap_or_default(),
                data_dir: default_meltype_data_dir(),
                mode: "uninitialized".into(),
                generation: guard.generation,
            },
        }
    }

    pub fn create_host(&'static self) -> Result<MeltypeHost> {
        let mut guard = self.state.lock().expect("meltype runtime lock poisoned");
        guard.ensure_backend()?;
        let generation = guard.generation;
        match &mut guard.backend {
            BackendInstance::Worker(w) => {
                let resp = w.rpc(&WorkerReq::Create)?;
                let host_id = resp
                    .host_id
                    .ok_or_else(|| anyhow!("meltype worker missing host_id"))?;
                Ok(MeltypeHost {
                    inner: HostInner::Worker {
                        runtime: self,
                        generation,
                        host_id,
                    },
                })
            }
            BackendInstance::Direct(lib) => Ok(MeltypeHost {
                inner: HostInner::Direct {
                    generation,
                    host: lib.create_direct_host()?,
                },
            }),
            BackendInstance::Uninitialized => unreachable!(),
        }
    }

    fn handle_worker_json(&self, generation: u64, host_id: u64, event_json: &str) -> Result<String> {
        let mut guard = self.state.lock().expect("meltype runtime lock poisoned");
        if guard.generation != generation {
            bail!("meltype worker restarted cleanly (stale session host)");
        }
        match &mut guard.backend {
            BackendInstance::Worker(w) => {
                match w.rpc(&WorkerReq::Handle {
                    host_id,
                    event_json,
                }) {
                    Ok(resp) => resp
                        .raw
                        .ok_or_else(|| anyhow!("meltype worker handle missing raw output")),
                    Err(e) => {
                        if !matches!(w.child.try_wait(), Ok(None)) {
                            guard.generation += 1;
                            guard.backend = BackendInstance::Uninitialized;
                        }
                        Err(e)
                    }
                }
            }
            _ => bail!("meltype worker backend unavailable"),
        }
    }

    fn destroy_worker_host(&self, generation: u64, host_id: u64) {
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        if guard.generation != generation {
            return;
        }
        if let BackendInstance::Worker(w) = &mut guard.backend {
            let _ = w.rpc(&WorkerReq::Destroy { host_id });
        }
    }
}

enum HostInner {
    Worker {
        runtime: &'static MeltypeRuntime,
        generation: u64,
        host_id: u64,
    },
    Direct {
        generation: u64,
        host: MeltypeDirectHost,
    },
}

pub struct MeltypeHost {
    inner: HostInner,
}

unsafe impl Send for MeltypeHost {}

impl MeltypeHost {
    pub fn generation(&self) -> u64 {
        match &self.inner {
            HostInner::Worker { generation, .. } | HostInner::Direct { generation, .. } => {
                *generation
            }
        }
    }

    pub fn is_stale(&self) -> bool {
        self.generation() != MeltypeRuntime::global().generation()
    }

    pub fn handle_json(&self, event_json: &str) -> Result<String> {
        match &self.inner {
            HostInner::Worker {
                runtime,
                generation,
                host_id,
            } => runtime.handle_worker_json(*generation, *host_id, event_json),
            HostInner::Direct { host, .. } => host.handle_json(event_json),
        }
    }
}

impl Drop for MeltypeHost {
    fn drop(&mut self) {
        if let HostInner::Worker {
            runtime,
            generation,
            host_id,
        } = &self.inner
        {
            runtime.destroy_worker_host(*generation, *host_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_standalone_fcitx5_meltype_dir_when_installed() {
        let dirs = discover_fcitx5_meltype_dirs();
        if Path::new("/opt/meltype/libMeltypeNative.so").is_file() {
            assert!(
                dirs.iter().any(|d| d == Path::new("/opt/meltype")),
                "expected fcitx5 discovery to find /opt/meltype, got {dirs:?}"
            );
        }
    }

    #[test]
    fn kana_to_romaji_handles_sokuon_and_moraic_n() {
        assert_eq!(kana_to_romaji("にほんご"), "nihonngo");
        assert_eq!(kana_to_romaji("がっこう"), "gakkou");
        assert_eq!(kana_to_romaji("べんきょう"), "bennkyou");
    }
}
