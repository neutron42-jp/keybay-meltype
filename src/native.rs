use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, bail};
use tracing::{info, warn};

type FnInit = unsafe extern "C" fn(*const c_char) -> c_int;
type FnStartKeyCount = unsafe extern "C" fn();
type FnShutdown = unsafe extern "C" fn();
type FnImeCreate = unsafe extern "C" fn() -> *mut c_void;
type FnImeHandle = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_char;
type FnImeDestroy = unsafe extern "C" fn(*mut c_void);
type FnDataDirectory = unsafe extern "C" fn() -> *mut c_char;
type FnVersion = unsafe extern "C" fn() -> *mut c_char;
type FnFree = unsafe extern "C" fn(*mut c_char);

/// Loaded NativeAOT `libMeltypeNative.so` C API wrapper.
///
/// Kept alive for the process lifetime because NativeAOT initializes a process-wide
/// .NET runtime (`meltype_init` / GC) that cannot be safely unloaded via `dlclose`.
pub struct MeltypeNativeLib {
    _lib_handle: *mut c_void,
    runtime_dir: PathBuf,
    fn_init: FnInit,
    fn_start_key_count: Option<FnStartKeyCount>,
    fn_shutdown: FnShutdown,
    fn_ime_create: FnImeCreate,
    fn_ime_handle: FnImeHandle,
    fn_ime_destroy: FnImeDestroy,
    fn_data_directory: Option<FnDataDirectory>,
    fn_version: Option<FnVersion>,
    fn_free: FnFree,
}

unsafe impl Send for MeltypeNativeLib {}
unsafe impl Sync for MeltypeNativeLib {}

static GLOBAL_MELTYPE: OnceLock<std::result::Result<MeltypeNativeLib, String>> = OnceLock::new();

pub fn resolve_runtime_dir() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(env) = std::env::var("MELTYPE_DIR")
        && !env.is_empty()
    {
        candidates.push(PathBuf::from(env));
    }
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        candidates.push(PathBuf::from(&xdg).join("keybay/meltype-runtime"));
        candidates.push(PathBuf::from(&xdg).join("keybay/modules/meltype/runtime"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.is_empty()
    {
        let h = PathBuf::from(&home);
        candidates.push(h.join(".local/share/keybay/meltype-runtime"));
        candidates.push(h.join(".local/share/keybay/modules/meltype/runtime"));
        candidates.push(h.join(".config/keybay/modules/meltype/runtime"));
    }
    candidates.push(PathBuf::from("/opt/meltype"));

    for dir in candidates {
        let so = dir.join("libMeltypeNative.so");
        if so.is_file() {
            return Some(dir);
        }
    }
    None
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

impl MeltypeNativeLib {
    pub fn global() -> Result<&'static Self> {
        let res = GLOBAL_MELTYPE.get_or_init(|| Self::load_from_default().map_err(|e| e.to_string()));
        match res {
            Ok(lib) => Ok(lib),
            Err(msg) => Err(anyhow!("{msg}")),
        }
    }

    fn load_from_default() -> Result<Self> {
        let dir = resolve_runtime_dir().ok_or_else(|| {
            anyhow!(
                "libMeltypeNative.so not found. Run scripts/install-runtime.sh or set MELTYPE_DIR"
            )
        })?;
        Self::load_from_dir(&dir)
    }

    fn load_from_dir(dir: &Path) -> Result<Self> {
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

        let lib = unsafe {
            Self {
                _lib_handle: handle,
                runtime_dir: dir.to_path_buf(),
                fn_init: load_symbol(handle, "meltype_init")?,
                fn_start_key_count: try_symbol(handle, "meltype_start_key_count"),
                fn_shutdown: load_symbol(handle, "meltype_shutdown")?,
                fn_ime_create: load_symbol(handle, "meltype_ime_create")?,
                fn_ime_handle: load_symbol(handle, "meltype_ime_handle")?,
                fn_ime_destroy: load_symbol(handle, "meltype_ime_destroy")?,
                fn_data_directory: try_symbol(handle, "meltype_data_directory"),
                fn_version: try_symbol(handle, "meltype_version"),
                fn_free: load_symbol(handle, "meltype_free")?,
            }
        };

        let c_dir = CString::new(dir.to_string_lossy().as_bytes())?;
        let ok = unsafe { (lib.fn_init)(c_dir.as_ptr()) };
        if ok == 0 {
            warn!(
                dir = %dir.display(),
                "meltype_init returned 0 (Mozc helper missing; conversion may stay kana)"
            );
        } else {
            info!(dir = %dir.display(), "meltype_init succeeded");
        }
        if let Some(start_kc) = lib.fn_start_key_count {
            unsafe { start_kc() };
        }
        Ok(lib)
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

    pub fn create_host(&'static self) -> Result<MeltypeHost> {
        let ptr = unsafe { (self.fn_ime_create)() };
        if ptr.is_null() {
            bail!("meltype_ime_create returned null");
        }
        Ok(MeltypeHost { lib: self, ptr })
    }

    pub fn shutdown(&self) {
        unsafe { (self.fn_shutdown)() };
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

pub struct MeltypeHost {
    lib: &'static MeltypeNativeLib,
    ptr: *mut c_void,
}

unsafe impl Send for MeltypeHost {}

impl MeltypeHost {
    pub fn handle_json(&self, event_json: &str) -> Result<String> {
        let c_in = CString::new(event_json).context("null byte in ImeEvent JSON")?;
        let out_ptr = unsafe { (self.lib.fn_ime_handle)(self.ptr, c_in.as_ptr()) };
        if out_ptr.is_null() {
            bail!("meltype_ime_handle returned null");
        }
        unsafe { self.lib.take_c_str(out_ptr) }
            .ok_or_else(|| anyhow!("failed to decode meltype_ime_handle output"))
    }
}

impl Drop for MeltypeHost {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.lib.fn_ime_destroy)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}
