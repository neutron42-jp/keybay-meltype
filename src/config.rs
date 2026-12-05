use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use tracing::warn;

use crate::native::{MeltypeNativeLib, default_meltype_data_dir, resolve_runtime_dir};
use crate::types::{ConfigField, ConfigFieldKind, ConfigSchema, CustomAction, SelectOption};

pub fn meltype_config_path() -> PathBuf {
    default_meltype_data_dir().join("config.json")
}

pub fn load_meltype_config_json(path: &Path) -> Option<Map<String, Value>> {
    let raw = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&raw).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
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
        "RomajiTable" | "LearningEnabled" | "ContextualLearning" | "SnippetMark"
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

/// Full `meltype.converter` schema synced with `~/.local/share/Meltype/config.json`.
pub fn meltype_converter_schema(live: Option<&Map<String, Value>>) -> ConfigSchema {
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

    let fields = vec![
        // ---- Input Method ----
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
        // ---- EN/JP Auto-Detection ----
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
            "Rewrite ambiguous committed words (e.g. 'i' -> 'I want') using DeleteSurroundingText when following context clarifies",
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
            "EnglishMentions",
            "Keep @mentions as English",
            "EN/JP Auto-Detection",
            "Keep ASCII characters immediately following '@' in English",
            b("EnglishMentions", true),
        ),
        toggle_field(
            "CodeCommentSlash",
            "Detect EN/JP in // Comments",
            "EN/JP Auto-Detection",
            "Enable automatic Japanese/English detection after '//' in code-editor fields",
            b("CodeCommentSlash", true),
        ),
        toggle_field(
            "CodeCommentBlock",
            "Detect EN/JP in /* ... */ Comments",
            "EN/JP Auto-Detection",
            "Enable automatic Japanese/English detection inside block comments in code fields",
            b("CodeCommentBlock", true),
        ),
        toggle_field(
            "CodeCommentHash",
            "Detect EN/JP in # Comments",
            "EN/JP Auto-Detection",
            "Enable automatic Japanese/English detection after '#' in Python/shell/YAML code fields",
            b("CodeCommentHash", true),
        ),
        toggle_field(
            "CodeCommentDash",
            "Detect EN/JP in -- Comments",
            "EN/JP Auto-Detection",
            "Enable automatic Japanese/English detection after '--' in SQL/Lua/Haskell code fields",
            b("CodeCommentDash", true),
        ),
        toggle_field(
            "CodeCommentHtml",
            "Detect EN/JP in <!-- ... --> Comments",
            "EN/JP Auto-Detection",
            "Enable automatic Japanese/English detection inside HTML/XML/Markdown comments",
            b("CodeCommentHtml", true),
        ),
        toggle_field(
            "CodeCommentRem",
            "Detect EN/JP in REM Comments",
            "EN/JP Auto-Detection",
            "Enable automatic Japanese/English detection after batch REM comments",
            b("CodeCommentRem", true),
        ),
        // ---- Conversion & AI ----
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
            "Show predictive completions while typing (Tab / Shift+Tab to choose)",
            b("PredictiveCandidates", true),
        ),
        toggle_field(
            "EnglishNamePredictions",
            "Predict English Brand & Service Names",
            "Conversion & AI",
            "Include English company/service candidates from kana readings >= 3 chars",
            b("EnglishNamePredictions", false),
        ),
        toggle_field(
            "UseZenzai",
            "Enable Zenzai Neural Conversion",
            "Conversion & AI",
            "Use bundled Zenzai neural kana-kanji model via llama-server with Mozc clause alignment",
            b("UseZenzai", true),
        ),
        text_field(
            "ZenzaiDevice",
            "Zenzai GPU Device",
            "Conversion & AI",
            "Optional --device passed to Zenzai llama-server (e.g. Vulkan0; empty = CPU)",
            s("ZenzaiDevice", ""),
        ),
        toggle_field(
            "KeigoMode",
            "Realtime Keigo (Polite Business Japanese)",
            "Conversion & AI",
            "Automatically transform phrases into polite business keigo",
            b("KeigoMode", false),
        ),
        toggle_field(
            "CalculatorCandidates",
            "Arithmetic Calculator Candidates",
            "Conversion & AI",
            "Evaluate math expressions like 1+2*3 when pressing Space",
            b("CalculatorCandidates", false),
        ),
        toggle_field(
            "ConsonantAbbreviations",
            "Consonant Abbreviation Expansion",
            "Conversion & AI",
            "Offer abbreviated consonant readings (e.g. ast -> 明日, ngt -> ノート)",
            b("ConsonantAbbreviations", false),
        ),
        text_field(
            "GitHubRepository",
            "GitHub Issue/PR Repository (#123 lookup)",
            "Conversion & AI",
            "Optional owner/repo to resolve #123 references during Space conversion",
            s("GitHubRepository", ""),
        ),
        // ---- Punctuation & Spaces ----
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
            "JapanesePunctuationAfterEnglish",
            "Japanese Punctuation After English",
            "Punctuation & Spaces",
            "Convert comma/period right after an English word inside Japanese text",
            b("JapanesePunctuationAfterEnglish", false),
        ),
        toggle_field(
            "SpaceAroundEnglish",
            "Auto Space Around English Words",
            "Punctuation & Spaces",
            "Insert halfwidth spaces around English words inside Japanese sentences on commit",
            b("SpaceAroundEnglish", false),
        ),
        toggle_field(
            "SpaceAroundNumbers",
            "Auto Space Around Halfwidth Numbers",
            "Punctuation & Spaces",
            "Insert halfwidth spaces around halfwidth numbers inside Japanese sentences",
            b("SpaceAroundNumbers", false),
        ),
        select_field(
            "SpaceWidth",
            "Idle Space Width",
            "Punctuation & Spaces",
            "Space width inserted by Space and Shift+Space when idle",
            vec![
                opt("Standard", "Space=Half, Shift+Space=Full"),
                opt("HalfWidth", "Always Halfwidth"),
                opt("FullWidth", "Space=Full, Shift+Space=Half"),
            ],
            s("SpaceWidth", "Standard"),
        ),
        toggle_field(
            "FullWidthParentheses",
            "Fullwidth Parentheses （ ）",
            "Punctuation & Spaces",
            "Output fullwidth parentheses in Japanese mode",
            b("FullWidthParentheses", false),
        ),
        toggle_field(
            "SquareBrackets",
            "Use Corner Square Brackets ［ ］ for [ ]",
            "Punctuation & Spaces",
            "Use ［ ］ instead of 「 」 when pressing bracket keys",
            b("SquareBrackets", false),
        ),
        select_field(
            "Slash",
            "Slash Key After Kana",
            "Punctuation & Spaces",
            "Character produced for '/' immediately following kana",
            vec![
                opt("Slash", "Keep /"),
                opt("MiddleDot", "Middle Dot ・"),
                opt("FullWidth", "Fullwidth ／"),
            ],
            s("Slash", "Slash"),
        ),
        toggle_field(
            "ZSymbols",
            "z + Symbol / hjkl Shortcuts",
            "Punctuation & Spaces",
            "Enable z/ z. z, z- zh zj zk zl symbol and arrow shortcuts",
            b("ZSymbols", true),
        ),
        // ---- Key Behavior ----
        toggle_field(
            "AltKeysSwitchKeyboard",
            "Left Alt = EN / Right Alt = JP",
            "Key Behavior",
            "Single-tap Left Alt for Alphanumeric, Right Alt for Japanese",
            b("AltKeysSwitchKeyboard", false),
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
            "ContinueAfterConversion",
            "Keep Preedit After Typing During Conversion",
            "Key Behavior",
            "Append newly typed text instead of auto-committing when converting",
            b("ContinueAfterConversion", false),
        ),
        toggle_field(
            "SeparateKeyRoles",
            "Separate Space / Henkan / Muhenkan Roles",
            "Key Behavior",
            "Space=open candidates, Henkan=prioritize Japanese, Muhenkan=English",
            b("SeparateKeyRoles", false),
        ),
        toggle_field(
            "NonConvertCyclesKana",
            "Muhenkan Cycles Hiragana / Katakana",
            "Key Behavior",
            "Cycle Hiragana -> Full Katakana -> Half Katakana on Muhenkan",
            b("NonConvertCyclesKana", false),
        ),
        toggle_field(
            "CapsLockTypesCapitals",
            "Type Uppercase on CapsLock in Japanese Mode",
            "Key Behavior",
            "Respect CapsLock for uppercase English while in Japanese mode",
            b("CapsLockTypesCapitals", false),
        ),
        toggle_field(
            "AlphanumericKeyStartsAsTyped",
            "F10 Starts As-Typed Lowercase",
            "Key Behavior",
            "First F10 outputs exact typed lowercase before uppercase cycling",
            b("AlphanumericKeyStartsAsTyped", false),
        ),
        toggle_field(
            "EscStepsBack",
            "Esc Steps Back One Stage",
            "Key Behavior",
            "Step back Kanji -> Hiragana -> Raw Keys -> Clear on Escape",
            b("EscStepsBack", false),
        ),
        toggle_field(
            "EscRevertsSelectedClause",
            "Esc Reverts Only Active Clause to Kana",
            "Key Behavior",
            "Revert only the highlighted clause during multi-clause conversion",
            b("EscRevertsSelectedClause", false),
        ),
        toggle_field(
            "FunctionKeysAffectSelectedClause",
            "F6-F10 Affect Active Clause Only",
            "Key Behavior",
            "Apply F6-F10 script conversion to the focused clause only",
            b("FunctionKeysAffectSelectedClause", false),
        ),
        toggle_field(
            "AtokConversionKeys",
            "ATOK-Style Conversion Arrows",
            "Key Behavior",
            "Left/Right resizes clauses, Shift+Left/Right moves clauses, Down commits focused",
            b("AtokConversionKeys", false),
        ),
        toggle_field(
            "PartialCommit",
            "Shift+Enter Commits Through Active Clause",
            "Key Behavior",
            "Commit clauses up to selection and continue editing the rest",
            b("PartialCommit", false),
        ),
        toggle_field(
            "ConversionStartsAtLastClause",
            "Focus Last Clause When Conversion Starts",
            "Key Behavior",
            "Select the final clause first on Space/conversion start",
            b("ConversionStartsAtLastClause", false),
        ),
        select_field(
            "ControlKeys",
            "Ctrl+Key Shortcut Preset",
            "Key Behavior",
            "Control shortcut style during composition",
            vec![
                opt("Standard", "Standard (Ctrl+U/I/O/P, Ctrl+H)"),
                opt("Atok", "ATOK (adds Ctrl+K/L clause resize)"),
                opt("Mac", "macOS (Ctrl+J/K/L/N/P/B/F/A/E/O/I)"),
            ],
            s("ControlKeys", "Standard"),
        ),
        text_field(
            "ControlKeyBindings",
            "Custom Ctrl Bindings",
            "Key Behavior",
            "Optional semicolon list, e.g. T=F6;Y=F7;U=F8;I=F9;O=F10",
            s("ControlKeyBindings", ""),
        ),
        // ---- Display & Learning ----
        select_field(
            "ModeIndicator",
            "Mode Indicator Popup Timing",
            "Display & Learning",
            "Show 'あ' / 'A' popup near cursor on mode switches",
            vec![
                opt("Default", "Default (Platform)"),
                opt("Never", "Never"),
                opt("OnSwitch", "On Mode Switch"),
                opt("OnSwitchAndFocus", "On Mode Switch & Focus"),
            ],
            s("ModeIndicator", "Default"),
        ),
        select_field(
            "TypedKeys",
            "Typed Keys Hint",
            "Display & Learning",
            "Display raw romaji or segmented reading underneath preedit",
            vec![
                opt("Off", "Off"),
                opt("Keys", "Raw Keys (kyouhagoogle)"),
                opt("Kana", "Kana Reading (きょうはgoogle)"),
            ],
            s("TypedKeys", "Keys"),
        ),
        toggle_field(
            "ShowGuide",
            "Show Conversion Key Guide",
            "Display & Learning",
            "Show fixed shortcut hints (Space Convert, F7 Katakana) in auxiliary text",
            b("ShowGuide", true),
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

    let custom_actions = vec![
        CustomAction {
            id: "check_runtime".into(),
            label: "Check Meltype Runtime Status".into(),
            description: Some(
                "Verify libMeltypeNative.so, Mozc helper, Zenzai llama-server/model, and data folder".into(),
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
            "Syncs directly with ~/.local/share/Meltype/config.json while preserving existing AppRules, Profiles, and learning data".into(),
        ),
        fields,
        custom_actions,
    }
}

/// Patches `~/.local/share/Meltype/config.json` with validated `meltype.converter` settings.
pub fn sync_config_to_meltype_file(conv_json: &Value) -> Result<()> {
    let Some(patch) = conv_json.as_object() else {
        return Ok(());
    };
    if patch.is_empty() {
        return Ok(());
    }

    let path = meltype_config_path();
    let mut current = load_meltype_config_json(&path).unwrap_or_default();
    let before = current.clone();

    for (k, v) in patch {
        current.insert(k.clone(), v.clone());
    }

    if current == before {
        return Ok(());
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
    Ok(())
}

pub fn run_custom_action(action_id: &str, _payload: &Value) -> Result<Value> {
    let data_dir = default_meltype_data_dir();
    match action_id {
        "check_runtime" => {
            let rt_dir = resolve_runtime_dir();
            let lib_res = MeltypeNativeLib::global();
            let (loaded, version, effective_rt, has_mozc, has_zenzai) = match lib_res {
                Ok(lib) => {
                    let rt = lib.runtime_dir();
                    (
                        true,
                        lib.version().unwrap_or_else(|| "unknown".into()),
                        Some(rt.display().to_string()),
                        rt.join("mozc/meltype_mozc_helper").is_file(),
                        rt.join("zenzai/llama-server").is_file()
                            && rt.join("zenzai/zenz-v3.2-small-Q5_K_M.gguf").is_file(),
                    )
                }
                Err(e) => {
                    warn!("meltype runtime check error: {e}");
                    (
                        false,
                        format!("error: {e}"),
                        rt_dir.map(|p| p.display().to_string()),
                        false,
                        false,
                    )
                }
            };
            let msg = if loaded {
                format!(
                    "Meltype {version} ready (Mozc: {}, Zenzai: {})",
                    if has_mozc { "OK" } else { "missing" },
                    if has_zenzai { "OK" } else { "missing" }
                )
            } else {
                format!("Meltype runtime error: {version}")
            };
            Ok(serde_json::json!({
                "ok": loaded,
                "version": version,
                "runtime_dir": effective_rt,
                "data_dir": data_dir.display().to_string(),
                "has_mozc_helper": has_mozc,
                "has_zenzai": has_zenzai,
                "message": msg,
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
