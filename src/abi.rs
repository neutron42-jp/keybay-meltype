use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::{
    load_meltype_config_json, meltype_config_path, meltype_converter_schema, run_custom_action,
    runtime_prefs_from_converter_json, sync_config_to_meltype_file,
};
use crate::native::MeltypeRuntime;
use crate::session::MeltypeSessionPool;
use crate::types::{
    CommittedSegment, ConfigSchema, ConvertRequest, NativeModuleManifest, PluginMetadata,
    PreeditBuffer, PreeditOp, SessionIntentContextOwned, SessionIntentOutcome, SessionState,
    SlotKind,
};

fn build_manifest() -> NativeModuleManifest {
    let cfg_path = meltype_config_path();
    let live_cfg = load_meltype_config_json(&cfg_path);

    NativeModuleManifest {
        plugins: vec![
            PluginMetadata {
                id: "meltype.preedit".into(),
                name: "Meltype Preedit (EN/JP Auto-Detect)".into(),
                version: "0.1.0".into(),
                provides: vec![SlotKind::Preedit],
                config_schema: ConfigSchema {
                    plugin_id: "meltype.preedit".into(),
                    display_name: "Meltype Preedit".into(),
                    description: Some(
                        "Uses Meltype NativeAOT composition, EN/JP auto-detection, and retroactive commit rewrite".into(),
                    ),
                    fields: Vec::new(),
                    custom_actions: Vec::new(),
                },
            },
            PluginMetadata {
                id: "meltype.segmenter".into(),
                name: "Meltype Segmenter (Mozc + Zenzai)".into(),
                version: "0.1.0".into(),
                provides: vec![SlotKind::Segmenter],
                config_schema: ConfigSchema {
                    plugin_id: "meltype.segmenter".into(),
                    display_name: "Meltype Segmenter".into(),
                    description: Some("Uses Meltype clause segmentation".into()),
                    fields: Vec::new(),
                    custom_actions: Vec::new(),
                },
            },
            PluginMetadata {
                id: "meltype.converter".into(),
                name: "Meltype Converter (Auto EN/JP + Mozc + Zenzai)".into(),
                version: "0.1.0".into(),
                provides: vec![SlotKind::Converter],
                config_schema: meltype_converter_schema(live_cfg.as_ref()),
            },
        ],
    }
}

struct ModuleHandle {
    pool: MeltypeSessionPool,
}

fn alloc_c_string(s: String, out_ptr: *mut *mut c_char, out_len: *mut usize) {
    let bytes = s.into_bytes();
    let len = bytes.len();
    let boxed = bytes.into_boxed_slice();
    let raw = Box::into_raw(boxed) as *mut c_char;
    unsafe {
        if !out_ptr.is_null() {
            *out_ptr = raw;
        }
        if !out_len.is_null() {
            *out_len = len;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_abi_version() -> u32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_manifest_json(
    out_ptr: *mut *mut c_char,
    out_len: *mut usize,
) -> bool {
    match serde_json::to_string(&build_manifest()) {
        Ok(json) => {
            alloc_c_string(json, out_ptr, out_len);
            true
        }
        Err(_) => false,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_create(
    config_json: *const c_char,
    config_len: usize,
    err_ptr: *mut *mut c_char,
    err_len: *mut usize,
) -> *mut c_void {
    let cfg_str = if config_json.is_null() || config_len == 0 {
        "{}"
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(config_json as *const u8, config_len) };
        match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                alloc_c_string(e.to_string(), err_ptr, err_len);
                return ptr::null_mut();
            }
        }
    };

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(cfg_str)
        && let Some(conv) = val.get("meltype.converter")
    {
        let (source, custom_dir) = runtime_prefs_from_converter_json(conv);
        if let Err(e) = MeltypeRuntime::global().configure_and_ensure(source, custom_dir) {
            tracing::warn!("failed to configure meltype runtime on module init: {e}");
        }
        match sync_config_to_meltype_file(conv) {
            Ok(true) => {
                if let Err(e) = MeltypeRuntime::global().restart_if_running() {
                    tracing::warn!("failed to reload meltype worker after config change: {e}");
                }
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("failed to sync meltype config on module init: {e}");
            }
        }
    }

    let pool = MeltypeSessionPool::new();
    if let Err(e) = pool.warm_up() {
        tracing::warn!("meltype runtime warm-up warning: {e}");
    }

    Box::into_raw(Box::new(ModuleHandle { pool })) as *mut c_void
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_call(
    handle: *mut c_void,
    slot_id: *const c_char,
    op: *const c_char,
    input_json: *const c_char,
    input_len: usize,
    out_ptr: *mut *mut c_char,
    out_len: *mut usize,
    err_ptr: *mut *mut c_char,
    err_len: *mut usize,
) -> c_int {
    if handle.is_null() || slot_id.is_null() || op.is_null() {
        alloc_c_string(
            "null argument passed to keybay_module_call".into(),
            err_ptr,
            err_len,
        );
        return 1;
    }

    let module = unsafe { &*(handle as *const ModuleHandle) };
    let slot_str = unsafe { CStr::from_ptr(slot_id) }.to_string_lossy();
    let op_str = unsafe { CStr::from_ptr(op) }.to_string_lossy();
    let input_str = if input_json.is_null() || input_len == 0 {
        "{}"
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(input_json as *const u8, input_len) };
        match std::str::from_utf8(bytes) {
            Ok(s) => s,
            Err(e) => {
                alloc_c_string(e.to_string(), err_ptr, err_len);
                return 1;
            }
        }
    };

    match dispatch_call(&module.pool, &slot_str, &op_str, input_str) {
        Ok(out) => {
            alloc_c_string(out, out_ptr, out_len);
            0
        }
        Err(e) => {
            alloc_c_string(e.to_string(), err_ptr, err_len);
            2
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_destroy(handle: *mut c_void) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle as *mut ModuleHandle)) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn keybay_module_free_str(ptr: *mut c_char, len: usize) {
    if !ptr.is_null() {
        unsafe {
            let slice = std::slice::from_raw_parts_mut(ptr as *mut u8, len);
            drop(Box::from_raw(slice as *mut [u8]));
        }
    }
}

fn dispatch_call(
    pool: &MeltypeSessionPool,
    _slot_id: &str,
    op: &str,
    input_json: &str,
) -> Result<String> {
    match op {
        "apply_edit" => {
            #[derive(Deserialize)]
            struct Req {
                state: PreeditBuffer,
                op: PreeditOp,
            }
            let req: Req = serde_json::from_str(input_json)?;
            let next = pool.apply_preedit_edit(&req.state, req.op)?;
            Ok(serde_json::to_string(&next)?)
        }
        "segment" => {
            #[derive(Deserialize)]
            struct Req {
                text: String,
                #[serde(default)]
                cursor_byte: usize,
                #[serde(default)]
                locked_splits: Vec<usize>,
            }
            let req: Req = serde_json::from_str(input_json)?;
            let segs = pool.segment_text(&req.text, req.cursor_byte, &req.locked_splits)?;
            Ok(serde_json::to_string(&segs)?)
        }
        "convert" => {
            let req: ConvertRequest = serde_json::from_str(input_json)?;
            let out = pool.convert_request(&req)?;
            Ok(serde_json::to_string(&out)?)
        }
        "on_commit" => {
            let committed: Vec<CommittedSegment> = serde_json::from_str(input_json)?;
            pool.on_commit_segments(&committed)?;
            Ok("{}".to_string())
        }
        "handle_session_intent" => {
            #[derive(Deserialize)]
            struct Req {
                #[allow(dead_code)]
                session_id: u64,
                state: SessionState,
                #[allow(dead_code)]
                intent: crate::types::Intent,
                #[allow(dead_code)]
                context: SessionIntentContextOwned,
            }
            #[derive(Serialize)]
            struct Resp {
                outcome: Option<SessionIntentOutcome>,
                state: SessionState,
            }
            let req: Req = serde_json::from_str(input_json)?;
            Ok(serde_json::to_string(&Resp {
                outcome: None,
                state: req.state,
            })?)
        }
        "reset_session" => {
            #[derive(Deserialize)]
            struct Req {
                session_id: u64,
            }
            let req: Req = serde_json::from_str(input_json)?;
            pool.reset_session(req.session_id)?;
            Ok("{}".to_string())
        }
        "close_session" => {
            #[derive(Deserialize)]
            struct Req {
                session_id: u64,
            }
            let req: Req = serde_json::from_str(input_json)?;
            pool.close_session(req.session_id);
            Ok("{}".to_string())
        }
        "native_invoke" => {
            #[derive(Deserialize)]
            struct Req {
                method: String,
            }
            let req: Req = serde_json::from_str(input_json)?;
            if req.method == "ping" {
                let info = MeltypeRuntime::global().info()?;
                Ok(serde_json::json!({
                    "ok": true,
                    "backend": "meltype",
                    "version": info.version,
                    "abi": info.abi,
                    "mode": info.mode,
                    "generation": info.generation,
                    "runtime_dir": info.runtime_dir.display().to_string(),
                })
                .to_string())
            } else {
                anyhow::bail!("unknown meltype native method '{}'", req.method)
            }
        }
        "custom_action" => {
            #[derive(Deserialize)]
            struct Req {
                action_id: String,
                #[serde(default)]
                payload: serde_json::Value,
            }
            let req: Req = serde_json::from_str(input_json)?;
            let out = run_custom_action(&req.action_id, &req.payload)?;
            Ok(serde_json::to_string(&out)?)
        }
        other => anyhow::bail!("unsupported meltype module op '{other}'"),
    }
}
