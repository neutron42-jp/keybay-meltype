use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use tracing::warn;

use crate::native::{
    MeltypeRuntime, RuntimeSource, default_meltype_data_dir, resolve_runtime_dir,
    self_module_root,
};
use crate::types::{ConfigField, ConfigFieldKind, ConfigSchema, CustomAction, SelectOption};

pub fn meltype_config_path() -> PathBuf {
    default_meltype_data_dir().join("config.json")
}

pub fn meltype_schema_json_path() -> PathBuf {
    default_meltype_data_dir().join("config.schema.json")
}

pub fn load_meltype_config_json(path: &Path) -> Option<Map<String, Value>> {
    let raw = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&raw).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

pub fn runtime_prefs_from_converter_json(conv: &Value) -> (RuntimeSource, Option<PathBuf>) {
    let source = conv
        .get("meltype_runtime_source")
        .and_then(|v| v.as_str())
        .map(RuntimeSource::from_str_name)
        .unwrap_or(RuntimeSource::Auto);
    let custom_dir = conv
        .get("meltype_runtime_dir")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    (source, custom_dir)
}

fn opt(value: &str, label: &str) -> SelectOption {
    SelectOption {
        value: value.to_string(),
        label: label.to_string(),
    }
}

fn meltype_field_scope(key: &str) -> Option<String> {
    if matches!(
        key,
        "meltype_runtime_source"
            | "meltype_runtime_dir"
            | "RomajiTable"
            | "LearningEnabled"
            | "ContextualLearning"
            | "SnippetMark"
            | "ZenzaiServerPath"
            | "ZenzaiModelPath"
            | "ZenzaiDevice"
            | "FileLog"
            | "LogTypedText"
    ) {
        Some("module".to_string())
    } else {
        None
    }
}

fn toggle_field(key: &str, label: &str, cat: &str, desc: &str, default: bool) -> ConfigField {
    ConfigField {
        key: key.to_string(),
        label: label.to_string(),
        description: Some(format!("[{cat}] {desc}")),
        scope: meltype_field_scope(key),
        spec: ConfigFieldKind::Toggle { default },
    }
}

fn select_field(
    key: &str,
    label: &str,
    cat: &str,
    desc: &str,
    options: Vec<SelectOption>,
    default: String,
) -> ConfigField {
    let safe_default = if options.iter().any(|o| o.value == default) {
        default
    } else {
        options.first().map(|o| o.value.clone()).unwrap_or(default)
    };
    ConfigField {
        key: key.to_string(),
        label: label.to_string(),
        description: Some(format!("[{cat}] {desc}")),
        scope: meltype_field_scope(key),
        spec: ConfigFieldKind::Select {
            options,
            default: safe_default,
        },
    }
}

fn text_field(key: &str, label: &str, cat: &str, desc: &str, default: String) -> ConfigField {
    ConfigField {
        key: key.to_string(),
        label: label.to_string(),
        description: Some(format!("[{cat}] {desc}")),
        scope: meltype_field_scope(key),
        spec: ConfigFieldKind::Text { default },
    }
}

fn file_path_field(key: &str, label: &str, cat: &str, desc: &str, default: String) -> ConfigField {
    ConfigField {
        key: key.to_string(),
        label: label.to_string(),
        description: Some(format!("[{cat}] {desc}")),
        scope: meltype_field_scope(key),
        spec: ConfigFieldKind::FilePath { default },
    }
}

fn runtime_management_fields() -> Vec<ConfigField> {
    vec![
        select_field(
            "meltype_runtime_source",
            "Runtime Source Preference",
            "Server",
            "Choose whether Keybay prefers standalone fcitx5 Meltype (/usr/lib*/fcitx5/meltype.so -> /opt/meltype), Keybay managed (~/.local/share/keybay/meltype-runtime), or a custom directory",
            vec![
                opt("auto", "Auto (fcitx5 Standalone > Keybay Managed)"),
                opt("system", "fcitx5 Standalone / System Package"),
                opt("managed", "Keybay Managed (~/.local/share/keybay/meltype-runtime)"),
                opt("custom", "Custom Directory Below"),
            ],
            "auto".to_string(),
        ),
        file_path_field(
            "meltype_runtime_dir",
            "Custom Meltype Runtime Directory",
            "Server",
            "Optional directory path containing libMeltypeNative.so (overrides auto search when set)",
            String::new(),
        ),
    ]
}

fn map_schema_category(raw: Option<&str>) -> (u32, String) {
    let Some(raw_cat) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (999, "Display & Learning".to_string());
    };

    let (order, stripped) = if let Some((num_part, rest)) = raw_cat.split_once('.')
        && let Ok(n) = num_part.trim().parse::<u32>()
    {
        (n, rest.trim())
    } else {
        (500, raw_cat)
    };

    let mapped = match stripped {
        "全般" => "General",
        "入力方式" => "Input Method",
        "入力モード" => "Input Mode",
        "判定" => "EN/JP Auto-Detection",
        "変換" | "候補" => "Conversion & AI",
        "記号・スペース" => "Punctuation & Spaces",
        "キー操作" => "Key Behavior",
        "表示" => "Display & Learning",
        "学習" => "Learning",
        "アプリ" => "Apps",
        "ログ" => "Logging",
        other => other,
    };

    (order, mapped.to_string())
}

fn supports_linux(prop: &Map<String, Value>) -> bool {
    let Some(plats) = prop.get("x-platforms").and_then(|v| v.as_array()) else {
        return true;
    };
    if plats.is_empty() {
        return true;
    }
    plats
        .iter()
        .filter_map(|v| v.as_str())
        .any(|p| p.eq_ignore_ascii_case("linux"))
}

fn primary_schema_type(prop: &Map<String, Value>) -> Option<&str> {
    match prop.get("type") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str())
            .find(|t| *t != "null"),
        _ => None,
    }
}

fn is_path_like_key(key: &str) -> bool {
    key.ends_with("Path") || key.ends_with("Dir") || key.ends_with("File")
}

/// Parses upstream `config.schema.json` into Keybay `ConfigField` items so newly added
/// Meltype settings are automatically exposed in `keybay-settings`.
pub fn parse_meltype_schema_json(
    schema_path: &Path,
    live: Option<&Map<String, Value>>,
) -> Option<Vec<ConfigField>> {
    let raw = std::fs::read_to_string(schema_path).ok()?;
    let root: Value = serde_json::from_str(&raw).ok()?;
    let props = root.get("properties")?.as_object()?;

    let mut ordered: Vec<(u32, String, ConfigField)> = Vec::new();

    for (key, prop_val) in props {
        if matches!(
            key.as_str(),
            "$schema"
                | "Enabled"
                | "SettingsVersion"
                | "ActiveProfile"
                | "EffectiveModeIndicator"
                | "ShowsGuide"
        ) {
            continue;
        }
        let Some(prop) = prop_val.as_object() else {
            continue;
        };
        if !supports_linux(prop) {
            continue;
        }

        let label = prop
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(key.as_str())
            .to_string();
        let desc = prop
            .get("description")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let (cat_order, cat) =
            map_schema_category(prop.get("x-category").and_then(|v| v.as_str()));

        let live_val = live.and_then(|m| m.get(key));
        let default_val = live_val.or_else(|| prop.get("default"));

        let field = if let Some(enums) = prop.get("enum").and_then(|v| v.as_array())
            && !enums.is_empty()
        {
            let enum_descs = prop.get("enumDescriptions").and_then(|v| v.as_array());
            let mut options = Vec::new();
            for (i, item) in enums.iter().enumerate() {
                let Some(val_str) = item.as_str() else {
                    continue;
                };
                let opt_label = enum_descs
                    .and_then(|d| d.get(i))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.chars().count() <= 48)
                    .unwrap_or(val_str);
                options.push(opt(val_str, opt_label));
            }
            if options.is_empty() {
                continue;
            }
            let def = default_val
                .and_then(|v| v.as_str())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| options[0].value.clone());
            select_field(key, &label, &cat, &desc, options, def)
        } else {
            match primary_schema_type(prop) {
                Some("boolean") => {
                    let def = default_val.and_then(|v| v.as_bool()).unwrap_or(false);
                    toggle_field(key, &label, &cat, &desc, def)
                }
                Some("integer") => {
                    let min = prop.get("minimum").and_then(|v| v.as_i64()).unwrap_or(0);
                    let max = prop.get("maximum").and_then(|v| v.as_i64()).unwrap_or(10_000);
                    let def = default_val
                        .and_then(|v| v.as_i64())
                        .unwrap_or(min)
                        .clamp(min, max);
                    ConfigField {
                        key: key.clone(),
                        label,
                        description: Some(format!("[{cat}] {desc}")),
                        scope: meltype_field_scope(key),
                        spec: ConfigFieldKind::IntRange {
                            min,
                            max,
                            step: 1,
                            default: def,
                        },
                    }
                }
                Some("number") => {
                    let min = prop.get("minimum").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let max = prop
                        .get("maximum")
                        .and_then(|v| v.as_f64())
                        .unwrap_or(1000.0);
                    let def = default_val
                        .and_then(|v| v.as_f64())
                        .unwrap_or(min)
                        .clamp(min, max);
                    ConfigField {
                        key: key.clone(),
                        label,
                        description: Some(format!("[{cat}] {desc}")),
                        scope: meltype_field_scope(key),
                        spec: ConfigFieldKind::FloatRange {
                            min,
                            max,
                            step: 0.1,
                            default: def,
                        },
                    }
                }
                Some("string") => {
                    let def = default_val
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    if is_path_like_key(key) {
                        file_path_field(key, &label, &cat, &desc, def)
                    } else {
                        text_field(key, &label, &cat, &desc, def)
                    }
                }
                _ => continue,
            }
        };

        ordered.push((cat_order, key.clone(), field));
    }

    if ordered.is_empty() {
        return None;
    }

    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut fields: Vec<ConfigField> = ordered.into_iter().map(|(_, _, f)| f).collect();
    fields.extend(runtime_management_fields());
    Some(fields)
}

fn fallback_meltype_fields(live: Option<&Map<String, Value>>) -> Vec<ConfigField> {
    let b = |k: &str, def: bool| -> bool {
        live.and_then(|m| m.get(k))
            .and_then(|v| v.as_bool())
            .unwrap_or(def)
    };
    let s = |k: &str, def: &str| -> String {
        live.and_then(|m| m.get(k))
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| def.to_string())
    };

    let mut fields = vec![
        select_field(
            "InputStyle",
            "Input Method",
            "Input Method",
            "Romaji or JIS Kana input",
            vec![
                opt("Romaji", "Romaji"),
                opt("Kana", "Kana (JIS experimental)"),
            ],
            s("InputStyle", "Romaji"),
        ),
        select_field(
            "RomajiTable",
            "Romaji Table",
            "Input Method",
            "Built-in romaji table (custom dictionaries/romaji.txt takes precedence)",
            vec![
                opt("Standard", "Standard (MS-IME compatible)"),
                opt("Azik", "AZIK Extended Romaji"),
            ],
            s("RomajiTable", "Standard"),
        ),
        toggle_field(
            "AutoDetection",
            "Automatic English / Japanese Detection",
            "EN/JP Auto-Detection",
            "Automatically keep English words as ASCII while converting Japanese romaji without mode switching",
            b("AutoDetection", true),
        ),
        toggle_field(
            "EnglishFirstInput",
            "English-First Input",
            "EN/JP Auto-Detection",
            "Keep typed text as English until Henkan/Down converts it to Japanese",
            b("EnglishFirstInput", false),
        ),
        toggle_field(
            "DirectModeAutoDetect",
            "Auto-Resume Japanese from Alphanumeric Mode",
            "EN/JP Auto-Detection",
            "Automatically switch back to Japanese when typing romaji from alphanumeric mode",
            b("DirectModeAutoDetect", false),
        ),
        toggle_field(
            "AutoCorrectAfterCommit",
            "Retroactive EN/JP Re-Correction After Commit",
            "EN/JP Auto-Detection",
            "Rewrite ambiguous committed words using DeleteSurroundingText when following context clarifies",
            b("AutoCorrectAfterCommit", true),
        ),
        toggle_field(
            "SigilWordsDirect",
            "Direct Input After / $ @ Sigils",
            "EN/JP Auto-Detection",
            "Pass /command, $var, or @file tokens directly through at word start",
            b("SigilWordsDirect", true),
        ),
        toggle_field(
            "LiveConversion",
            "Live Conversion",
            "Conversion & AI",
            "Convert kana clauses continuously to kanji as you type without pressing Space",
            b("LiveConversion", true),
        ),
        toggle_field(
            "PredictiveCandidates",
            "Predictive Candidates",
            "Conversion & AI",
            "Show predictive completions while typing",
            b("PredictiveCandidates", true),
        ),
        toggle_field(
            "UseZenzai",
            "Enable Zenzai Neural Conversion",
            "Conversion & AI",
            "Use bundled Zenzai neural kana-kanji model via llama-server with Mozc clause alignment",
            b("UseZenzai", true),
        ),
        select_field(
            "Punctuation",
            "Punctuation Style",
            "Punctuation & Spaces",
            "Japanese comma and period output characters",
            vec![
                opt("Japanese", "、。"),
                opt("FullWidthCommaPeriod", "，．"),
                opt("FullWidthCommaKuten", "，。"),
                opt("ToutenFullWidthPeriod", "、．"),
            ],
            s("Punctuation", "Japanese"),
        ),
        toggle_field(
            "SpaceAroundEnglish",
            "Auto Space Around English Words",
            "Punctuation & Spaces",
            "Insert halfwidth spaces around English words inside Japanese sentences on commit",
            b("SpaceAroundEnglish", false),
        ),
        toggle_field(
            "TabConversion",
            "Convert on Tab Key",
            "Key Behavior",
            "Use Tab while composing to start conversion like Space",
            b("TabConversion", true),
        ),
        toggle_field(
            "NumberKeysSelectCandidates",
            "Select Candidates with Number Keys (1-9)",
            "Key Behavior",
            "Pick numbered candidates directly with 1-9 during conversion",
            b("NumberKeysSelectCandidates", true),
        ),
        toggle_field(
            "LearningEnabled",
            "Enable User Learning",
            "Display & Learning",
            "Learn EN/JP choices, selected conversions, and predicted phrases",
            b("LearningEnabled", true),
        ),
        toggle_field(
            "ContextualLearning",
            "Context-Aware EN/JP Learning",
            "Display & Learning",
            "Separate learned EN/JP choices by preceding English vs Japanese context",
            b("ContextualLearning", false),
        ),
        text_field(
            "SnippetMark",
            "Snippet Trigger Prefix",
            "Display & Learning",
            "Prefix character for snippets at word start (e.g. ;sig + Space)",
            s("SnippetMark", ";"),
        ),
    ];
    fields.extend(runtime_management_fields());
    fields
}

pub fn build_meltype_converter_schema(
    live: Option<&Map<String, Value>>,
    schema_json_path: Option<&Path>,
) -> ConfigSchema {
    let fields = schema_json_path
        .and_then(|p| parse_meltype_schema_json(p, live))
        .unwrap_or_else(|| fallback_meltype_fields(live));

    let custom_actions = vec![
        CustomAction {
            id: "check_runtime".into(),
            label: "Check Meltype Runtime Status".into(),
            description: Some(
                "Verify libMeltypeNative.so, worker isolation status, Mozc helper, Zenzai llama-server/model, and data folder".into(),
            ),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "update_runtime".into(),
            label: "Update Meltype Runtime to Latest Release".into(),
            description: Some(
                "Download the latest yksr-melt/Meltype release into ~/.local/share/keybay/meltype-runtime and reload the worker".into(),
            ),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "reload_runtime".into(),
            label: "Reload Meltype Worker Process".into(),
            description: Some(
                "Restart keybay-meltype-worker to apply updated libMeltypeNative.so, config.json, or dictionaries without restarting fcitx5".into(),
            ),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "open_data_dir".into(),
            label: "Open Meltype Data Folder".into(),
            description: Some("Open ~/.local/share/Meltype in file manager".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "edit_userdict".into(),
            label: "Edit User Dictionary (userdict.txt)".into(),
            description: Some("Create if missing and open ~/.local/share/Meltype/userdict.txt".into()),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "edit_romaji_table".into(),
            label: "Edit Custom Romaji Rules (romaji.txt)".into(),
            description: Some(
                "Create if missing and open ~/.local/share/Meltype/dictionaries/romaji.txt".into(),
            ),
            scope: Some("module".into()),
        },
        CustomAction {
            id: "reset_learning".into(),
            label: "Reset Meltype Learning Data (Backup & Clear)".into(),
            description: Some(
                "Back up and clear conversions.json, languages.json, translations.json, and phrases.txt".into(),
            ),
            scope: Some("module".into()),
        },
    ];

    ConfigSchema {
        plugin_id: "meltype.converter".into(),
        display_name: "Meltype Converter (NativeAOT + Mozc + Zenzai)".into(),
        description: Some(
            "Dynamically reads ~/.local/share/Meltype/config.schema.json and syncs ~/.local/share/Meltype/config.json while preserving Profiles and learning data".into(),
        ),
        fields,
        custom_actions,
    }
}

/// Full `meltype.converter` schema synced with `~/.local/share/Meltype/config.schema.json`
/// and `~/.local/share/Meltype/config.json`.
pub fn meltype_converter_schema(live: Option<&Map<String, Value>>) -> ConfigSchema {
    let schema_path = meltype_schema_json_path();
    build_meltype_converter_schema(live, Some(&schema_path))
}

/// Patches `~/.local/share/Meltype/config.json` with validated `meltype.converter` settings,
/// skipping Keybay-internal `meltype_*` control keys. Returns `true` if the file changed.
pub fn sync_config_to_meltype_file(conv_json: &Value) -> Result<bool> {
    let Some(patch) = conv_json.as_object() else {
        return Ok(false);
    };
    if patch.is_empty() {
        return Ok(false);
    }

    let path = meltype_config_path();
    let mut current = load_meltype_config_json(&path).unwrap_or_default();
    let before = current.clone();

    for (k, v) in patch {
        if k.starts_with("meltype_") {
            continue;
        }
        current.insert(k.clone(), v.clone());
    }

    if current == before {
        return Ok(false);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let formatted = serde_json::to_string_pretty(&Value::Object(current))? + "\n";
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, formatted.as_bytes())
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path)
        .with_context(|| format!("failed to replace {}", path.display()))?;
    Ok(true)
}

fn find_install_runtime_script() -> Option<PathBuf> {
    if let Some(root) = self_module_root() {
        let p = root.join("scripts/install-runtime.sh");
        if p.is_file() {
            return Some(p);
        }
    }
    let fallback = default_meltype_data_dir()
        .parent()
        .map(|d| d.join("keybay/modules/meltype/scripts/install-runtime.sh"));
    fallback.filter(|p| p.is_file())
}

pub fn run_custom_action(action_id: &str, payload: &Value) -> Result<Value> {
    let data_dir = default_meltype_data_dir();
    match action_id {
        "check_runtime" => {
            let rt_dir = resolve_runtime_dir();
            let info_res = MeltypeRuntime::global().info();
            let (loaded, version, abi, effective_rt, mode, generation, has_mozc, has_zenzai) =
                match info_res {
                    Ok(info) => {
                        let rt = info.runtime_dir;
                        let has_m = rt.join("mozc/meltype_mozc_helper").is_file();
                        let has_z = rt.join("zenzai/llama-server").is_file()
                            && rt.join("zenzai/zenz-v3.2-small-Q5_K_M.gguf").is_file();
                        (
                            true,
                            info.version.unwrap_or_else(|| "unknown".into()),
                            info.abi,
                            Some(rt.display().to_string()),
                            info.mode,
                            info.generation,
                            has_m,
                            has_z,
                        )
                    }
                    Err(e) => {
                        warn!("meltype runtime check error: {e}");
                        (
                            false,
                            format!("error: {e}"),
                            "unavailable".into(),
                            rt_dir.map(|p| p.display().to_string()),
                            "unavailable".into(),
                            0,
                            false,
                            false,
                        )
                    }
                };
            let msg = if loaded {
                format!(
                    "Meltype {version} ready [{mode}/{abi}, gen {generation}] (Mozc: {}, Zenzai: {})",
                    if has_mozc { "OK" } else { "missing" },
                    if has_zenzai { "OK" } else { "missing" }
                )
            } else {
                format!("Meltype runtime error: {version}")
            };
            Ok(serde_json::json!({
                "ok": loaded,
                "version": version,
                "abi": abi,
                "mode": mode,
                "generation": generation,
                "runtime_dir": effective_rt,
                "data_dir": data_dir.display().to_string(),
                "has_mozc_helper": has_mozc,
                "has_zenzai": has_zenzai,
                "message": msg,
            }))
        }
        "update_runtime" => {
            let Some(script) = find_install_runtime_script() else {
                bail!("scripts/install-runtime.sh not found in Meltype module directory");
            };
            let req_ver = payload
                .get("version")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("latest");

            let out = Command::new("bash")
                .arg(&script)
                .arg(req_ver)
                .output()
                .with_context(|| format!("failed to execute {}", script.display()))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let stdout = String::from_utf8_lossy(&out.stdout);
                bail!("Meltype runtime update failed:\n{stdout}\n{stderr}");
            }
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let reload = MeltypeRuntime::global().restart();
            match reload {
                Ok(info) => {
                    let ver = info.version.unwrap_or_else(|| "unknown".into());
                    Ok(serde_json::json!({
                        "ok": true,
                        "version": ver,
                        "mode": info.mode,
                        "generation": info.generation,
                        "runtime_dir": info.runtime_dir.display().to_string(),
                        "message": format!("Updated & reloaded Meltype {ver} (gen {})", info.generation),
                        "log": stdout,
                    }))
                }
                Err(e) => Ok(serde_json::json!({
                    "ok": true,
                    "restarted": false,
                    "message": format!("Installed latest Meltype runtime (restart fcitx5 to activate: {e})"),
                    "log": stdout,
                })),
            }
        }
        "reload_runtime" => {
            let info = MeltypeRuntime::global().restart()?;
            let ver = info.version.unwrap_or_else(|| "unknown".into());
            Ok(serde_json::json!({
                "ok": true,
                "version": ver,
                "mode": info.mode,
                "generation": info.generation,
                "runtime_dir": info.runtime_dir.display().to_string(),
                "message": format!("Reloaded Meltype worker {ver} (gen {})", info.generation),
            }))
        }
        "open_data_dir" => {
            std::fs::create_dir_all(&data_dir)?;
            Command::new("xdg-open")
                .arg(&data_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(serde_json::json!({
                "ok": true,
                "path": data_dir.display().to_string(),
                "message": format!("Opened {}", data_dir.display()),
            }))
        }
        "edit_userdict" => {
            std::fs::create_dir_all(&data_dir)?;
            let p = data_dir.join("userdict.txt");
            if !p.exists() {
                std::fs::write(
                    &p,
                    "# Meltype user dictionary: reading<Tab>word<Tab>optional_comment\n",
                )?;
            }
            Command::new("xdg-open")
                .arg(&p)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(serde_json::json!({
                "ok": true,
                "path": p.display().to_string(),
                "message": format!("Opened {}", p.display()),
            }))
        }
        "edit_romaji_table" => {
            let dict_dir = data_dir.join("dictionaries");
            std::fs::create_dir_all(&dict_dir)?;
            let p = dict_dir.join("romaji.txt");
            if !p.exists() {
                std::fs::write(
                    &p,
                    "# Meltype custom romaji table: romaji<Tab>kana\n",
                )?;
            }
            Command::new("xdg-open")
                .arg(&p)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(serde_json::json!({
                "ok": true,
                "path": p.display().to_string(),
                "message": format!("Opened {}", p.display()),
            }))
        }
        "reset_learning" => {
            let backup_dir = data_dir.join("learning-backup");
            std::fs::create_dir_all(&backup_dir)?;
            let targets = [
                "conversions.json",
                "languages.json",
                "translations.json",
                "phrases.txt",
                "fieldmodes.json",
                "utility-formats.json",
            ];
            let mut moved = 0usize;
            for name in targets {
                let src = data_dir.join(name);
                if src.is_file() {
                    let dst = backup_dir.join(name);
                    std::fs::rename(&src, &dst)?;
                    moved += 1;
                }
            }
            Ok(serde_json::json!({
                "ok": true,
                "moved_files": moved,
                "backup_dir": backup_dir.display().to_string(),
                "message": format!("Backed up and cleared {moved} learning file(s) to {}", backup_dir.display()),
            }))
        }
        other => bail!("unknown meltype custom action '{other}'"),
    }
}
