use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use serde::Deserialize;
use tracing::{debug, warn};

use crate::config::{load_meltype_config_json, meltype_config_path};
use crate::keys::{alt_vk, is_shift_keysym, resolve_vk_and_char};
use crate::native::{MeltypeHost, MeltypeRuntime};
use crate::types::{
    Candidate, CandidatePagingInfo, CommittedSegment, ConvertOutput, ConvertRequest,
    DeletionRange, InputMode, Intent, PreeditBuffer, PreeditOp, RawKeyEvent, ReadingPreview,
    Segment, SessionIntentOutcome, SessionPhase, SessionState, StyledSpan, TranslitTarget,
};

struct PerSession {
    host: MeltypeHost,
    shift_held: bool,
    alt_down: i32,
    alt_interrupted: bool,
    alt_keys_enabled: bool,
    preedit_visible: bool,
}

#[derive(Default)]
struct PreeditMirror {
    last_buf: PreeditBuffer,
    typed_seq: String,
    is_english: bool,
    host: Option<MeltypeHost>,
    committed: String,
    last_view: Option<MeltypeView>,
    jp_confirmed: String,
    jp_tail_seq: String,
    was_en_or_mixed: bool,
}

impl PreeditMirror {
    fn clear_tracking(&mut self) {
        self.last_buf = PreeditBuffer::default();
        self.typed_seq.clear();
        self.is_english = false;
        self.committed.clear();
        self.last_view = None;
        self.jp_confirmed.clear();
        self.jp_tail_seq.clear();
        self.was_en_or_mixed = false;
        if let Some(ref host) = self.host {
            reset_meltype_host(host);
        }
    }
}

pub struct MeltypeSessionPool {
    sessions: Mutex<HashMap<u64, PerSession>>,
    preedit_mirror: Mutex<PreeditMirror>,
    stateless_host: Mutex<Option<MeltypeHost>>,
    f6_host: Mutex<Option<MeltypeHost>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeltypeOutput {
    state: MeltypeImeState,
    result: MeltypeSessionResult,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeltypeImeState {
    #[allow(dead_code)]
    handles_input: bool,
    #[allow(dead_code)]
    ime_open: bool,
    language_mode: String,
    mode_indicator_ms: i32,
    capture: Option<MeltypeCapture>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeltypeCapture {
    #[serde(default)]
    alt_keys: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeltypeSessionResult {
    consumed: bool,
    #[serde(default)]
    commits: Vec<MeltypeCommit>,
    view: Option<MeltypeView>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeltypeCommit {
    text: String,
    remove_before: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    move_caret_back: i32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeltypeView {
    text: String,
    #[serde(default)]
    converting: bool,
    #[serde(default)]
    clauses: Vec<String>,
    #[serde(default)]
    selected_clause: i32,
    #[serde(default)]
    caret_back: i64,
    #[serde(default)]
    hint: String,
    spelling_suggestion: Option<String>,
    typed_keys: Option<String>,
    candidates: Option<MeltypeCandidates>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MeltypeCandidates {
    #[serde(default)]
    items: Vec<String>,
    #[serde(default)]
    notes: Vec<Option<String>>,
    #[serde(default)]
    numbered: bool,
    selected: i32,
    selected_meaning: Option<String>,
}

impl Default for MeltypeSessionPool {
    fn default() -> Self {
        Self::new()
    }
}

impl MeltypeSessionPool {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            preedit_mirror: Mutex::new(PreeditMirror::default()),
            stateless_host: Mutex::new(None),
            f6_host: Mutex::new(None),
        }
    }

    pub fn warm_up(&self) -> Result<()> {
        MeltypeRuntime::global().warm_up()
    }

    pub fn close_session(&self, session_id: u64) {
        self.sessions
            .lock()
            .expect("meltype sessions lock")
            .remove(&session_id);
    }

    pub fn reset_session(&self, session_id: u64) -> Result<()> {
        let mut guard = self.sessions.lock().expect("meltype sessions lock");
        let Some(sess) = guard.get_mut(&session_id) else {
            return Ok(());
        };
        sess.shift_held = false;
        if sess.alt_down != 0 {
            let vk = sess.alt_down;
            sess.alt_down = 0;
            sess.alt_interrupted = false;
            let rel = serde_json::json!({
                "version": 1,
                "type": "KeyReleased",
                "instance": "keybay",
                "field": { "composing": sess.preedit_visible, "traits": [], "canRemove": false },
                "key": { "vk": vk, "interrupted": true }
            });
            let _ = sess.host.handle_json(&rel.to_string());
        }
        let req = serde_json::json!({
            "version": 1,
            "type": "CommitRequested",
            "instance": "keybay",
            "field": { "composing": sess.preedit_visible, "traits": [], "canRemove": false },
            "caret": { "moved": true, "passedKey": 0, "focusLeft": true }
        });
        let _ = sess.host.handle_json(&req.to_string());
        sess.preedit_visible = false;
        Ok(())
    }

    pub fn handle_intent(
        &self,
        session_id: u64,
        state: &mut SessionState,
        intent: &Intent,
    ) -> Result<SessionIntentOutcome> {
        if matches!(intent, Intent::NoOp) {
            return Ok(SessionIntentOutcome {
                consumed: true,
                commit_text: None,
                deletion_range: None,
            });
        }
        if let Intent::SetCustomState { data } = intent {
            if let (Some(dst), Some(src)) = (state.custom_data.as_object_mut(), data.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            } else {
                state.custom_data = data.clone();
            }
            return Ok(SessionIntentOutcome {
                consumed: true,
                commit_text: None,
                deletion_range: None,
            });
        }
        if let Intent::CommitText { text } = intent {
            state.epoch += 1;
            return Ok(SessionIntentOutcome {
                consumed: true,
                commit_text: Some(text.clone()),
                deletion_range: None,
            });
        }

        // Explicit Keybay ImeOff drops cleanly to Direct (bypassing Meltype until ImeOn).
        if matches!(intent, Intent::ImeOff)
            || matches!(intent, Intent::SetMode { mode: InputMode::Direct })
        {
            let _ = self.reset_session(session_id);
            state.clear_composition();
            state.mode_popup_ms = None;
            state.mode = InputMode::Direct;
            state.epoch += 1;
            return Ok(SessionIntentOutcome {
                consumed: true,
                commit_text: None,
                deletion_range: None,
            });
        }

        let mut guard = self.sessions.lock().expect("meltype sessions lock");
        if guard.get(&session_id).is_some_and(|s| s.host.is_stale()) {
            guard.remove(&session_id);
        }
        if !guard.contains_key(&session_id) {
            let host = MeltypeRuntime::global().create_host()?;
            guard.insert(
                session_id,
                PerSession {
                    host,
                    shift_held: false,
                    alt_down: 0,
                    alt_interrupted: false,
                    alt_keys_enabled: false,
                    preedit_visible: false,
                },
            );
        }
        let sess = guard.get_mut(&session_id).expect("session just inserted");

        let event_json = match build_ime_event(sess, state, intent) {
            EventAction::Send(ev) => ev,
            EventAction::LocalPass => {
                return Ok(SessionIntentOutcome {
                    consumed: false,
                    commit_text: None,
                    deletion_range: None,
                });
            }
        };

        let raw_out = sess.host.handle_json(&event_json.to_string())?;
        let parsed: MeltypeOutput = match serde_json::from_str(&raw_out) {
            Ok(p) => p,
            Err(e) => {
                warn!("failed to decode Meltype output JSON: {e}; raw={raw_out}");
                return Ok(SessionIntentOutcome {
                    consumed: false,
                    commit_text: None,
                    deletion_range: None,
                });
            }
        };

        Ok(apply_meltype_output(sess, state, parsed))
    }

    fn with_stateless_host<T>(&self, f: impl FnOnce(&MeltypeHost) -> Result<T>) -> Result<T> {
        let mut guard = self.stateless_host.lock().expect("stateless_host lock");
        if guard.as_ref().is_none_or(MeltypeHost::is_stale) {
            *guard = Some(MeltypeRuntime::global().create_host()?);
        }
        let host = guard.as_ref().expect("stateless_host populated");
        reset_meltype_host(host);
        f(host)
    }

    fn eval_pure_jp_f6(&self, _host: &MeltypeHost, seq: &str) -> Result<(String, String)> {
        let mut guard = self.f6_host.lock().expect("f6_host lock");
        if guard.as_ref().is_none_or(MeltypeHost::is_stale) {
            *guard = Some(MeltypeRuntime::global().create_host()?);
        }
        let host = guard.as_ref().expect("f6_host populated");
        reset_meltype_host(host);
        let mut last_view: Option<MeltypeView> = None;
        let mut committed = String::new();
        for ch in seq.chars() {
            let vk = if ch == ' ' { 0x20 } else { 0 };
            let ev = serde_json::json!({
                "version": 1,
                "type": "KeyPressed",
                "instance": "keybay-stateless",
                "field": { "before": "", "after": "", "composing": true, "traits": [], "canRemove": false },
                "key": { "vk": vk, "ch": ch as u32, "shift": ch.is_ascii_uppercase(), "ctrl": false, "alt": false, "command": false }
            });
            let raw = host.handle_json(&ev.to_string())?;
            if let Ok(out) = serde_json::from_str::<MeltypeOutput>(&raw) {
                for c in out.result.commits {
                    committed.push_str(&c.text);
                }
                if out.result.view.is_some() {
                    last_view = out.result.view;
                }
            }
        }
        let f6 = serde_json::json!({
            "version": 1,
            "type": "KeyPressed",
            "instance": "keybay-stateless",
            "field": { "before": "", "after": "", "composing": true, "traits": [], "canRemove": false },
            "key": { "vk": 0x75, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
        });
        let f6_raw = host.handle_json(&f6.to_string())?;
        let f6_out: MeltypeOutput = serde_json::from_str(&f6_raw)?;
        let view_text = f6_out
            .result
            .view
            .map(|v| v.text)
            .or_else(|| last_view.map(|v| v.text))
            .unwrap_or_default();
        let combined = format!("{committed}{view_text}");
        let (mut confirmed, mut pending_raw) = split_confirmed_and_pending_ascii(&combined);
        if pending_raw.is_empty()
            && confirmed.ends_with('ん')
            && seq.ends_with('n')
            && !seq.ends_with("nn")
        {
            confirmed.pop();
            pending_raw.push('n');
        }
        Ok((confirmed, pending_raw))
    }

    fn eval_meltype_romaji_seq(&self, seq: &str) -> Result<(String, String, bool)> {
        self.with_stateless_host(|host| {
            let mut last_view: Option<MeltypeView> = None;
            let mut committed = String::new();
            for ch in seq.chars() {
                let vk = if ch == ' ' { 0x20 } else { 0 };
                let ev = serde_json::json!({
                    "version": 1,
                    "type": "KeyPressed",
                    "instance": "keybay-stateless",
                    "field": { "before": "", "after": "", "composing": true, "traits": [], "canRemove": false },
                    "key": { "vk": vk, "ch": ch as u32, "shift": ch.is_ascii_uppercase(), "ctrl": false, "alt": false, "command": false }
                });
                let raw = host.handle_json(&ev.to_string())?;
                if let Ok(out) = serde_json::from_str::<MeltypeOutput>(&raw) {
                    for c in out.result.commits {
                        committed.push_str(&c.text);
                    }
                    if out.result.view.is_some() {
                        last_view = out.result.view;
                    }
                }
            }

            if let Some(ref v) = last_view
                && v.typed_keys.is_none()
                && looks_like_english_word(&v.text)
            {
                return Ok((format!("{committed}{}", v.text), String::new(), true));
            }

            // Preserve any English word recognized by Meltype inside a mixed JP/EN phrase
            // so F6 only converts the surrounding Japanese spans into Hiragana reading.
            if let Some(ref v) = last_view
                && let Some(mixed) = self.split_mixed_jp_en_reading(host, seq, &committed, &v.text)?
            {
                return Ok((mixed.0, mixed.1, false));
            }

            let (confirmed, pending_raw) = self.eval_pure_jp_f6(host, seq)?;
            Ok((confirmed, pending_raw, false))
        })
    }

    fn apply_mirror_char(&self, mirror: &mut PreeditMirror, added: &str, was_empty: bool) -> Result<(String, String, bool)> {
        if mirror.host.as_ref().is_none_or(MeltypeHost::is_stale) {
            let host = MeltypeRuntime::global().create_host()?;
            reset_meltype_host(&host);
            mirror.host = Some(host);
        }
        if was_empty {
            mirror.clear_tracking();
        }
        let host = mirror.host.as_ref().expect("mirror host populated");
        for ch in added.chars() {
            let vk = if ch == ' ' { 0x20 } else { 0 };
            let ev = serde_json::json!({
                "version": 1,
                "type": "KeyPressed",
                "instance": "keybay-stateless",
                "field": { "before": "", "after": "", "composing": true, "traits": [], "canRemove": false },
                "key": { "vk": vk, "ch": ch as u32, "shift": ch.is_ascii_uppercase(), "ctrl": false, "alt": false, "command": false }
            });
            let raw = host.handle_json(&ev.to_string())?;
            if let Ok(out) = serde_json::from_str::<MeltypeOutput>(&raw) {
                for c in out.result.commits {
                    mirror.committed.push_str(&c.text);
                }
                if out.result.view.is_some() {
                    mirror.last_view = out.result.view;
                }
            }
        }
        mirror.typed_seq.push_str(added);

        if let Some(ref v) = mirror.last_view
            && v.typed_keys.is_none()
            && looks_like_english_word(&v.text)
        {
            mirror.was_en_or_mixed = true;
            return Ok((format!("{}{}", mirror.committed, v.text), String::new(), true));
        }

        if let Some(ref v) = mirror.last_view
            && let Some(mixed) =
                self.split_mixed_jp_en_reading(host, &mirror.typed_seq, &mirror.committed, &v.text)?
        {
            mirror.was_en_or_mixed = true;
            mirror.jp_confirmed = mixed.0.clone();
            mirror.jp_tail_seq = mixed.1.clone();
            return Ok((mixed.0, mixed.1, false));
        }

        if !mirror.was_en_or_mixed && mirror.committed.is_empty() {
            mirror.jp_tail_seq.push_str(added);
            let (delta_conf, next_tail) = self.eval_pure_jp_f6(host, &mirror.jp_tail_seq)?;
            mirror.jp_confirmed.push_str(&delta_conf);
            mirror.jp_tail_seq = next_tail.clone();
            return Ok((mirror.jp_confirmed.clone(), next_tail, false));
        }

        let (confirmed, pending_raw) = self.eval_pure_jp_f6(host, &mirror.typed_seq)?;
        mirror.was_en_or_mixed = false;
        mirror.jp_confirmed = confirmed.clone();
        mirror.jp_tail_seq = pending_raw.clone();
        Ok((confirmed, pending_raw, false))
    }

    fn split_mixed_jp_en_reading(
        &self,
        host: &MeltypeHost,
        seq: &str,
        committed: &str,
        view_text: &str,
    ) -> Result<Option<(String, String)>> {
        if view_text.is_empty() || !committed.is_empty() {
            return Ok(None);
        }
        let tokens = extract_confirmed_english_tokens(view_text);
        if tokens.is_empty() {
            return Ok(None);
        }

        let mut search_from = 0usize;
        let mut parts: Vec<(&str, &str)> = Vec::new();
        for tok in &tokens {
            let Some(rel) = seq[search_from..].find(tok.as_str()) else {
                return Ok(None);
            };
            let start = search_from + rel;
            parts.push((&seq[search_from..start], &seq[start..start + tok.len()]));
            search_from = start + tok.len();
        }

        let mut full_confirmed = String::new();
        for (jp_prefix, en_tok) in parts {
            if !jp_prefix.is_empty() {
                let (c, r) = self.eval_pure_jp_f6(host, jp_prefix)?;
                full_confirmed.push_str(&c);
                full_confirmed.push_str(&if r == "n" { "ん".to_string() } else { r });
            }
            full_confirmed.push_str(en_tok);
        }
        let tail = &seq[search_from..];
        let mut tail_raw = String::new();
        if !tail.is_empty() {
            let (c, r) = self.eval_pure_jp_f6(host, tail)?;
            full_confirmed.push_str(&c);
            tail_raw = r;
        }
        Ok(Some((full_confirmed, tail_raw)))
    }

    /// Open-pipeline `PreeditSlot::apply_edit`: uses Meltype's romaji rules and automatic
    /// EN/JP word detection while keeping `PreeditBuffer` editable for any Segmenter/Converter.
    pub fn apply_preedit_edit(&self, state: &PreeditBuffer, op: PreeditOp) -> Result<PreeditBuffer> {
        let mut next = state.clone();
        match op {
            PreeditOp::Clear => {
                self.preedit_mirror.lock().expect("mirror lock").clear_tracking();
                return Ok(PreeditBuffer::default());
            }
            PreeditOp::CommitRaw => {
                self.preedit_mirror.lock().expect("mirror lock").clear_tracking();
                if next.raw.is_empty() {
                    return Ok(next);
                }
                let flushed = if next.raw == "n" {
                    "ん".to_string()
                } else {
                    let (conf, rest, _) = self.eval_meltype_romaji_seq(&next.raw)?;
                    format!("{conf}{rest}")
                };
                splice_text_at_cursor(&mut next, &flushed);
                next.raw.clear();
                return Ok(next);
            }
            PreeditOp::MoveCursor(delta) => {
                self.preedit_mirror.lock().expect("mirror lock").clear_tracking();
                if !next.raw.is_empty() {
                    let flushed = if next.raw == "n" {
                        "ん".to_string()
                    } else {
                        next.raw.clone()
                    };
                    splice_text_at_cursor(&mut next, &flushed);
                    next.raw.clear();
                }
                let max = next.text.chars().count() as isize;
                next.cursor_char = (next.cursor_char as isize + delta as isize).clamp(0, max) as usize;
                return Ok(next);
            }
            PreeditOp::Backspace => {
                let mut mirror = self.preedit_mirror.lock().expect("mirror lock");
                let in_sync = *state == mirror.last_buf && !mirror.typed_seq.is_empty();
                if !next.raw.is_empty() {
                    next.raw.pop();
                    if in_sync && !mirror.jp_tail_seq.is_empty() && !mirror.was_en_or_mixed {
                        mirror.typed_seq.pop();
                        mirror.jp_tail_seq.pop();
                        if let Some(ref host) = mirror.host {
                            let bs = serde_json::json!({
                                "version": 1,
                                "type": "KeyPressed",
                                "instance": "keybay-stateless",
                                "field": { "before": "", "after": "", "composing": true, "traits": [], "canRemove": false },
                                "key": { "vk": 0x08, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
                            });
                            if let Ok(raw) = host.handle_json(&bs.to_string())
                                && let Ok(out) = serde_json::from_str::<MeltypeOutput>(&raw)
                            {
                                mirror.last_view = out.result.view;
                            }
                        }
                        mirror.last_buf = next.clone();
                    } else {
                        mirror.clear_tracking();
                    }
                    return Ok(next);
                }
                if next.cursor_char > 0 {
                    let remove_idx = next.cursor_char - 1;
                    let byte_start = char_to_byte_idx(&next.text, remove_idx);
                    let byte_end = char_to_byte_idx(&next.text, next.cursor_char);
                    next.text.replace_range(byte_start..byte_end, "");
                    next.cursor_char = remove_idx;
                    if in_sync && mirror.is_english {
                        mirror.typed_seq.pop();
                        if let Some(ref host) = mirror.host {
                            let bs = serde_json::json!({
                                "version": 1,
                                "type": "KeyPressed",
                                "instance": "keybay-stateless",
                                "field": { "before": "", "after": "", "composing": true, "traits": [], "canRemove": false },
                                "key": { "vk": 0x08, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
                            });
                            if let Ok(raw) = host.handle_json(&bs.to_string())
                                && let Ok(out) = serde_json::from_str::<MeltypeOutput>(&raw)
                            {
                                mirror.last_view = out.result.view;
                            }
                        }
                        mirror.last_buf = next.clone();
                    } else {
                        mirror.clear_tracking();
                    }
                }
                return Ok(next);
            }
            PreeditOp::Delete => {
                self.preedit_mirror.lock().expect("mirror lock").clear_tracking();
                if !next.raw.is_empty() {
                    let flushed = if next.raw == "n" {
                        "ん".to_string()
                    } else {
                        next.raw.clone()
                    };
                    splice_text_at_cursor(&mut next, &flushed);
                    next.raw.clear();
                }
                let len = next.text.chars().count();
                if next.cursor_char < len {
                    let byte_start = char_to_byte_idx(&next.text, next.cursor_char);
                    let byte_end = char_to_byte_idx(&next.text, next.cursor_char + 1);
                    next.text.replace_range(byte_start..byte_end, "");
                }
                return Ok(next);
            }
            PreeditOp::InsertChar(s) => {
                if s.is_empty() {
                    return Ok(next);
                }
                if !s.is_ascii() {
                    self.preedit_mirror.lock().expect("mirror lock").clear_tracking();
                    if !next.raw.is_empty() {
                        let flushed = if next.raw == "n" {
                            "ん".to_string()
                        } else {
                            next.raw.clone()
                        };
                        splice_text_at_cursor(&mut next, &flushed);
                        next.raw.clear();
                    }
                    splice_text_at_cursor(&mut next, &s);
                    return Ok(next);
                }

                let (use_mirror, was_empty, fallback_seq) = {
                    let mirror = self.preedit_mirror.lock().expect("mirror lock");
                    let at_end = state.cursor_char >= state.text.chars().count();
                    let was_empty = state.text.is_empty() && state.raw.is_empty();
                    if was_empty {
                        (true, true, String::new())
                    } else if at_end && *state == mirror.last_buf && !mirror.typed_seq.is_empty() {
                        (true, false, String::new())
                    } else {
                        (false, false, format!("{}{}", next.raw, s))
                    }
                };

                if use_mirror {
                    let mut mirror = self.preedit_mirror.lock().expect("mirror lock");
                    let (confirmed, pending_raw, is_en) = self.apply_mirror_char(&mut mirror, &s, was_empty)?;
                    let res = PreeditBuffer {
                        raw: pending_raw,
                        cursor_char: confirmed.chars().count(),
                        text: confirmed,
                    };
                    mirror.last_buf = res.clone();
                    mirror.is_english = is_en;
                    return Ok(res);
                }

                self.preedit_mirror.lock().expect("mirror lock").clear_tracking();
                let (confirmed, pending_raw, _) = self.eval_meltype_romaji_seq(&fallback_seq)?;
                if !confirmed.is_empty() {
                    splice_text_at_cursor(&mut next, &confirmed);
                }
                next.raw = pending_raw;
                return Ok(next);
            }
        }
    }

    fn run_method2_clauses(
        &self,
        selection: &str,
        before: &str,
        after: &str,
    ) -> Result<(String, Vec<ClauseData>, Option<String>, Option<String>)> {
        self.with_stateless_host(|host| {
            let conv = serde_json::json!({
                "version": 1,
                "type": "KeyPressed",
                "instance": "keybay-stateless",
                "field": {
                    "before": before,
                    "after": after,
                    "selection": selection,
                    "composing": false,
                    "traits": [],
                    "canRemove": false
                },
                "key": { "vk": 0x1C, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
            });
            let raw = host.handle_json(&conv.to_string())?;
            let out: MeltypeOutput = serde_json::from_str(&raw)?;
            let Some(first_view) = out.result.view else {
                return Ok((selection.to_string(), Vec::new(), None, None));
            };

            let live_surface = if first_view.text.is_empty() {
                selection.to_string()
            } else {
                first_view.text.clone()
            };
            let hint = if first_view.hint.is_empty() {
                None
            } else {
                Some(first_view.hint.clone())
            };
            let spelling = first_view
                .spelling_suggestion
                .clone()
                .filter(|s| !s.is_empty());

            let clause_count = first_view.clauses.len().max(1);
            let mut clauses = Vec::with_capacity(clause_count);
            let mut cur_view = Some(first_view);

            for i in 0..clause_count {
                if let Some(v) = cur_view.take() {
                    let clause_surface = v.clauses.get(i).cloned().unwrap_or_else(|| v.text.clone());
                    let cands = v.candidates.unwrap_or(MeltypeCandidates {
                        items: Vec::new(),
                        notes: Vec::new(),
                        numbered: true,
                        selected: 0,
                        selected_meaning: None,
                    });
                    clauses.push(ClauseData {
                        surface: clause_surface,
                        cands,
                    });
                }
                if i + 1 < clause_count {
                    let right = serde_json::json!({
                        "version": 1,
                        "type": "KeyPressed",
                        "instance": "keybay-stateless",
                        "field": { "before": before, "after": after, "composing": true, "traits": [], "canRemove": false },
                        "key": { "vk": 0x27, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
                    });
                    if let Ok(r_raw) = host.handle_json(&right.to_string())
                        && let Ok(r_out) = serde_json::from_str::<MeltypeOutput>(&r_raw)
                    {
                        cur_view = r_out.result.view;
                    }
                }
            }

            Ok((live_surface, clauses, hint, spelling))
        })
    }

    /// Open-pipeline `SegmenterSlot::segment`: splits un-locked tail using Meltype's
    /// Method 2 clause boundaries and recovers each clause's exact hiragana reading span.
    pub fn segment_text(
        &self,
        text: &str,
        _cursor_byte: usize,
        locked_splits: &[usize],
    ) -> Result<Vec<Segment>> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let mut valid_splits: Vec<usize> = locked_splits
            .iter()
            .copied()
            .filter(|&b| b > 0 && b < text.len() && text.is_char_boundary(b))
            .collect();
        valid_splits.sort_unstable();
        valid_splits.dedup();

        let mut segments = Vec::new();
        let mut offset = 0usize;
        for split in valid_splits {
            segments.push(Segment {
                reading: text[offset..split].to_string(),
                start_byte: offset,
                end_byte: split,
                locked: true,
            });
            offset = split;
        }
        let tail = &text[offset..];
        if tail.is_empty() {
            return Ok(segments);
        }
        if tail.is_ascii() {
            segments.push(Segment {
                reading: tail.to_string(),
                start_byte: offset,
                end_byte: text.len(),
                locked: false,
            });
            return Ok(segments);
        }

        let (_, clauses, _, _) = self.run_method2_clauses(tail, "", "")?;
        if clauses.len() <= 1 {
            segments.push(Segment {
                reading: tail.to_string(),
                start_byte: offset,
                end_byte: text.len(),
                locked: false,
            });
            return Ok(segments);
        }

        let mut local_off = 0usize;
        let mut matched_all = true;
        for (idx, cl) in clauses.iter().enumerate() {
            if idx + 1 == clauses.len() {
                if local_off < tail.len() {
                    segments.push(Segment {
                        reading: tail[local_off..].to_string(),
                        start_byte: offset + local_off,
                        end_byte: text.len(),
                        locked: false,
                    });
                } else {
                    matched_all = false;
                }
                break;
            }
            let rem = &tail[local_off..];
            let literal_match = if (cl.surface.is_ascii() || matches!(cl.surface.as_str(), "、" | "。" | "ー" | "・" | "「" | "」"))
                && !cl.surface.is_empty()
                && cl.surface.len() < rem.len()
                && rem.starts_with(cl.surface.as_str())
            {
                Some(cl.surface.clone())
            } else {
                None
            };
            let matched = literal_match.or_else(|| {
                cl.cands
                    .items
                    .iter()
                    .filter(|item| {
                        !item.is_empty()
                            && item.len() < rem.len()
                            && rem.starts_with(item.as_str())
                            && item.chars().all(is_kana_reading_char)
                    })
                    .min_by_key(|item| item.len())
                    .cloned()
            });
            if let Some(m) = matched {
                let len = m.len();
                segments.push(Segment {
                    reading: m,
                    start_byte: offset + local_off,
                    end_byte: offset + local_off + len,
                    locked: false,
                });
                local_off += len;
            } else {
                matched_all = false;
                break;
            }
        }

        if !matched_all {
            segments.retain(|s| s.locked);
            segments.push(Segment {
                reading: tail.to_string(),
                start_byte: offset,
                end_byte: text.len(),
                locked: false,
            });
        }

        Ok(segments)
    }

    /// Open-pipeline `ConverterSlot::convert`: preserves Meltype live conversion,
    /// multi-clause conversion, candidate notes/meanings, numbered toggle, and EN pass-through.
    pub fn convert_request(&self, req: &ConvertRequest) -> Result<ConvertOutput> {
        if req.segments.is_empty() {
            return Ok(ConvertOutput::default());
        }

        let full_reading: String = req.segments.iter().map(|s| s.reading.as_str()).collect();
        if full_reading.is_ascii() {
            let segment_candidates: Vec<Vec<Candidate>> = if req.is_suggest {
                vec![Vec::new(); req.segments.len()]
            } else {
                req.segments
                    .iter()
                    .map(|seg| {
                        vec![Candidate {
                            text: seg.reading.clone(),
                            reading: seg.reading.clone(),
                            comment: None,
                            source: "meltype".into(),
                            score: 1.0,
                            id: Some(0),
                        }]
                    })
                    .collect()
            };
            return Ok(ConvertOutput {
                segment_candidates,
                preedit_spans: if req.is_suggest {
                    Some(vec![StyledSpan {
                        text: full_reading.clone(),
                        highlight: false,
                        underline: true,
                    }])
                } else {
                    None
                },
                preedit_cursor_byte: if req.is_suggest {
                    Some(full_reading.len())
                } else {
                    None
                },
                live_commit_text: if req.is_suggest {
                    Some(full_reading)
                } else {
                    None
                },
                candidate_paging: if req.is_suggest {
                    None
                } else {
                    Some(CandidatePagingInfo {
                        numbered: Some(true),
                        unfocused: false,
                        ..Default::default()
                    })
                },
                page_size: Some(9),
                ..Default::default()
            });
        }

        let (before, after) = match &req.surrounding_text {
            Some(text) => {
                let chars: Vec<char> = text.chars().collect();
                let cur = (req.surrounding_cursor as usize).min(chars.len());
                (
                    chars[..cur].iter().collect::<String>(),
                    chars[cur..].iter().collect::<String>(),
                )
            }
            None => (String::new(), String::new()),
        };

        let cfg = load_meltype_config_json(&meltype_config_path());
        let live_enabled = cfg
            .as_ref()
            .and_then(|m| m.get("LiveConversion").and_then(|v| v.as_bool()))
            .unwrap_or(true);
        let predictive_enabled = cfg
            .as_ref()
            .and_then(|m| m.get("PredictiveCandidates").and_then(|v| v.as_bool()))
            .unwrap_or(true);

        if req.is_suggest {
            if !live_enabled && !predictive_enabled {
                return Ok(ConvertOutput {
                    segment_candidates: vec![Vec::new(); req.segments.len()],
                    page_size: Some(9),
                    ..Default::default()
                });
            }
            let (live_surface, clauses, _hint, _spelling) =
                self.run_method2_clauses(&full_reading, &before, &after)?;
            let mut seg_cands = vec![Vec::new(); req.segments.len()];
            let mut paging = None;
            if predictive_enabled && !clauses.is_empty() {
                let mut preds = Vec::new();
                if clauses.len() == 1 {
                    preds = build_meltype_clause_candidates(
                        &clauses[0].cands,
                        &live_surface,
                        &full_reading,
                    );
                } else {
                    let first = &clauses[0];
                    let suffix: String = clauses[1..].iter().map(|c| c.surface.as_str()).collect();
                    for (idx, item) in first.cands.items.iter().enumerate() {
                        let note = first.cands.notes.get(idx).and_then(|n| n.clone());
                        preds.push(Candidate {
                            text: format!("{item}{suffix}"),
                            reading: full_reading.clone(),
                            comment: note,
                            source: "meltype".into(),
                            score: 1.0 - (idx as f32 * 0.005),
                            id: Some(idx as i32),
                        });
                    }
                    if preds.is_empty() {
                        preds.push(Candidate {
                            text: live_surface.clone(),
                            reading: full_reading.clone(),
                            comment: None,
                            source: "meltype".into(),
                            score: 1.0,
                            id: Some(0),
                        });
                    }
                }
                if let Some(slot0) = seg_cands.first_mut() {
                    *slot0 = preds;
                }
                paging = Some(CandidatePagingInfo {
                    total_count: None,
                    page_offset: 0,
                    has_prev: None,
                    has_next: None,
                    footer_label: None,
                    unfocused: true,
                    selection_labels: Vec::new(),
                    numbered: Some(false),
                });
            }
            return Ok(ConvertOutput {
                segment_candidates: seg_cands,
                candidate_paging: paging,
                preedit_spans: if live_enabled {
                    Some(vec![StyledSpan {
                        text: live_surface.clone(),
                        highlight: false,
                        underline: true,
                    }])
                } else {
                    None
                },
                preedit_cursor_byte: if live_enabled {
                    Some(live_surface.len())
                } else {
                    None
                },
                live_commit_text: if live_enabled {
                    Some(live_surface)
                } else {
                    None
                },
                reading_preview: Some(ReadingPreview {
                    before: full_reading,
                    focus: String::new(),
                    after: String::new(),
                }),
                prompt_hint: None,
                page_size: Some(9),
                ..Default::default()
            });
        }

        let (_, clauses, hint, spelling) =
            self.run_method2_clauses(&full_reading, &before, &after)?;
        let mut all_cands = Vec::with_capacity(req.segments.len());
        let mut active_numbered = true;
        let mut active_meaning = None;

        if clauses.len() == req.segments.len() {
            for (i, cl) in clauses.into_iter().enumerate() {
                let seg = &req.segments[i];
                let list = build_meltype_clause_candidates(&cl.cands, &cl.surface, &seg.reading);
                if i == req.active_segment {
                    active_numbered = cl.cands.numbered;
                    active_meaning = cl.cands.selected_meaning.filter(|m| !m.is_empty());
                }
                all_cands.push(list);
            }
        } else {
            let mut ctx_before = before;
            for (i, seg) in req.segments.iter().enumerate() {
                let (surf, seg_clauses, _, _) =
                    self.run_method2_clauses(&seg.reading, &ctx_before, &after)?;
                let mut list = Vec::new();
                if seg_clauses.len() <= 1 {
                    if let Some(cl) = seg_clauses.into_iter().next() {
                        if i == req.active_segment {
                            active_numbered = cl.cands.numbered;
                            active_meaning =
                                cl.cands.selected_meaning.clone().filter(|m| !m.is_empty());
                        }
                        list = build_meltype_clause_candidates(&cl.cands, &cl.surface, &seg.reading);
                    }
                } else {
                    let first = &seg_clauses[0];
                    let suffix: String = seg_clauses[1..].iter().map(|c| c.surface.as_str()).collect();
                    if i == req.active_segment {
                        active_numbered = first.cands.numbered;
                        active_meaning =
                            first.cands.selected_meaning.clone().filter(|m| !m.is_empty());
                    }
                    for (idx, item) in first.cands.items.iter().enumerate() {
                        let note = first.cands.notes.get(idx).and_then(|n| n.clone());
                        list.push(Candidate {
                            text: format!("{item}{suffix}"),
                            reading: seg.reading.clone(),
                            comment: note,
                            source: "meltype".into(),
                            score: 1.0 - (idx as f32 * 0.005),
                            id: Some(idx as i32),
                        });
                    }
                    if list.is_empty() {
                        list.push(Candidate {
                            text: surf.clone(),
                            reading: seg.reading.clone(),
                            comment: None,
                            source: "meltype".into(),
                            score: 0.9,
                            id: Some(0),
                        });
                    }
                }
                if list.is_empty() {
                    list.push(Candidate {
                        text: seg.reading.clone(),
                        reading: seg.reading.clone(),
                        comment: None,
                        source: "meltype".into(),
                        score: 0.1,
                        id: Some(0),
                    });
                }
                ctx_before.push_str(&list[0].text);
                all_cands.push(list);
            }
        }

        let active = req.active_segment.min(req.segments.len().saturating_sub(1));
        let rp_before: String = req.segments[..active]
            .iter()
            .map(|s| s.reading.as_str())
            .collect();
        let rp_focus = req
            .segments
            .get(active)
            .map(|s| s.reading.clone())
            .unwrap_or_default();
        let rp_after: String = req
            .segments
            .get(active + 1..)
            .map(|sl| sl.iter().map(|s| s.reading.as_str()).collect())
            .unwrap_or_default();
        let mut hint_parts = Vec::new();
        if let Some(sp) = spelling {
            hint_parts.push(sp);
        }
        if let Some(h) = hint {
            hint_parts.push(h);
        }

        Ok(ConvertOutput {
            segment_candidates: all_cands,
            candidate_paging: Some(CandidatePagingInfo {
                total_count: None,
                page_offset: 0,
                has_prev: None,
                has_next: None,
                footer_label: None,
                unfocused: false,
                selection_labels: Vec::new(),
                numbered: Some(active_numbered),
            }),
            reading_preview: Some(ReadingPreview {
                before: rp_before,
                focus: rp_focus,
                after: rp_after,
            }),
            prompt_hint: if hint_parts.is_empty() {
                None
            } else {
                Some(hint_parts.join("　"))
            },
            candidate_meaning: active_meaning,
            page_size: Some(9),
            ..Default::default()
        })
    }

    pub fn convert_segments_stateless(&self, segments: &[Segment]) -> Result<Vec<Vec<Candidate>>> {
        let out = self.convert_request(&ConvertRequest {
            segments: segments.to_vec(),
            active_segment: 0,
            surrounding_text: None,
            surrounding_cursor: 0,
            epoch: 0,
            is_suggest: false,
            mode: InputMode::Hiragana,
        })?;
        Ok(out.segment_candidates)
    }

    pub fn on_commit_segments(&self, _committed: &[CommittedSegment]) -> Result<()> {
        Ok(())
    }
}

struct ClauseData {
    surface: String,
    cands: MeltypeCandidates,
}

fn build_meltype_clause_candidates(
    cands: &MeltypeCandidates,
    fallback_surface: &str,
    reading: &str,
) -> Vec<Candidate> {
    let mut list = Vec::with_capacity(cands.items.len().max(1));
    for (idx, item) in cands.items.iter().enumerate() {
        let note = cands.notes.get(idx).and_then(|n| n.clone());
        list.push(Candidate {
            text: item.clone(),
            reading: reading.to_string(),
            comment: note,
            source: "meltype".into(),
            score: 1.0 - (idx as f32 * 0.005),
            id: Some(idx as i32),
        });
    }
    if list.is_empty() {
        list.push(Candidate {
            text: if fallback_surface.is_empty() {
                reading.to_string()
            } else {
                fallback_surface.to_string()
            },
            reading: reading.to_string(),
            comment: None,
            source: "meltype".into(),
            score: 0.9,
            id: Some(0),
        });
    }
    list
}

fn is_kana_reading_char(c: char) -> bool {
    ('\u{3041}'..='\u{3096}').contains(&c)
        || c == 'ー'
        || c == '・'
        || c == '、'
        || c == '。'
        || c == '「'
        || c == '」'
}

fn extract_confirmed_english_tokens(view_text: &str) -> Vec<String> {
    let chars: Vec<char> = view_text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '-' || chars[i] == '_') {
                i += 1;
            }
            let tok: String = chars[start..i].iter().collect();
            let followed_by_non_ascii = i < chars.len() && !chars[i].is_ascii();
            let distinct_en = tok.len() >= 3
                && looks_like_english_word(&tok)
                && (tok.contains('l')
                    || tok.contains('x')
                    || tok.contains('q')
                    || tok.contains('v')
                    || tok.chars().any(|c| c.is_ascii_uppercase()));
            if tok.len() >= 2 && (followed_by_non_ascii || distinct_en) {
                tokens.push(tok);
            }
        } else {
            i += 1;
        }
    }
    tokens
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn splice_text_at_cursor(buf: &mut PreeditBuffer, insert: &str) {
    let byte_pos = char_to_byte_idx(&buf.text, buf.cursor_char);
    buf.text.insert_str(byte_pos, insert);
    buf.cursor_char += insert.chars().count();
}

fn looks_like_english_word(s: &str) -> bool {
    s.is_ascii()
        && s.chars().count() >= 2
        && s.bytes()
            .any(|b| b.is_ascii_uppercase() || matches!(b, b'a' | b'e' | b'i' | b'o' | b'u'))
}

fn split_confirmed_and_pending_ascii(s: &str) -> (String, String) {
    let chars: Vec<char> = s.chars().collect();
    let mut split = chars.len();
    while split > 0 && chars[split - 1].is_ascii_lowercase() {
        split -= 1;
    }
    (
        chars[..split].iter().collect(),
        chars[split..].iter().collect(),
    )
}

enum EventAction {
    Send(serde_json::Value),
    LocalPass,
}

fn build_field_json(sess: &PerSession, state: &SessionState) -> serde_json::Value {
    let (before, after, selection, can_remove) = match &state.surrounding_text {
        Some(text) => {
            let chars: Vec<char> = text.chars().collect();
            let cur = (state.surrounding_cursor as usize).min(chars.len());
            let anc = (state.surrounding_anchor as usize).min(chars.len());
            let start = cur.min(anc);
            let end = cur.max(anc);
            let from = start.saturating_sub(4000);
            let to = (end + 20).min(chars.len());
            let b: String = chars[from..start].iter().collect();
            let a: String = chars[end..to].iter().collect();
            let sel = if end > start {
                Some(chars[start..end].iter().collect::<String>())
            } else {
                None
            };
            (Some(b), Some(a), sel, true)
        }
        None => (None, None, None, false),
    };

    serde_json::json!({
        "before": before,
        "after": after,
        "selection": selection,
        "composing": sess.preedit_visible,
        "app": "keybay",
        "traits": [],
        "canRemove": can_remove,
    })
}

fn key_event_json(
    sess: &PerSession,
    state: &SessionState,
    vk: i32,
    ch: u32,
    shift: bool,
    ctrl: bool,
    alt: bool,
    command: bool,
) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "type": "KeyPressed",
        "instance": "keybay",
        "field": build_field_json(sess, state),
        "key": {
            "vk": vk,
            "ch": ch,
            "shift": shift,
            "ctrl": ctrl,
            "alt": alt,
            "command": command,
        },
    })
}

fn raw_key_to_action(
    sess: &mut PerSession,
    state: &SessionState,
    key: &RawKeyEvent,
) -> EventAction {
    if is_shift_keysym(key.keysym) {
        sess.shift_held = !key.is_release;
        return EventAction::LocalPass;
    }

    if let Some(avk) = alt_vk(key.keysym) {
        if !key.is_release {
            if !sess.alt_keys_enabled {
                return EventAction::LocalPass;
            }
            if sess.alt_down == avk {
                // Consume repeat of held Alt while waiting for release.
                return EventAction::Send(key_event_json(
                    sess, state, avk, 0, key.modifiers.shift, key.modifiers.ctrl,
                    key.modifiers.alt, key.modifiers.super_key,
                ));
            }
            sess.alt_interrupted = sess.alt_down != 0;
            sess.alt_down = avk;
            return EventAction::Send(key_event_json(
                sess,
                state,
                avk,
                0,
                key.modifiers.shift,
                key.modifiers.ctrl,
                key.modifiers.alt,
                key.modifiers.super_key,
            ));
        } else {
            if sess.alt_down != avk {
                return EventAction::LocalPass;
            }
            let interrupted = sess.alt_interrupted;
            sess.alt_down = 0;
            sess.alt_interrupted = false;
            return EventAction::Send(serde_json::json!({
                "version": 1,
                "type": "KeyReleased",
                "instance": "keybay",
                "field": build_field_json(sess, state),
                "key": { "vk": avk, "interrupted": interrupted },
            }));
        }
    }

    if key.is_release {
        return EventAction::LocalPass;
    }

    if sess.alt_down != 0 {
        sess.alt_interrupted = true;
    }

    let Some((vk, ch)) = resolve_vk_and_char(key) else {
        return EventAction::LocalPass;
    };
    let shift = key.modifiers.shift || (vk == 0x20 && sess.shift_held);

    EventAction::Send(key_event_json(
        sess,
        state,
        vk,
        ch,
        shift,
        key.modifiers.ctrl,
        key.modifiers.alt,
        key.modifiers.super_key,
    ))
}

fn build_ime_event(sess: &mut PerSession, state: &SessionState, intent: &Intent) -> EventAction {
    let field = build_field_json(sess, state);
    match intent {
        Intent::RawKey { key } => raw_key_to_action(sess, state, key),
        Intent::ImeOn => EventAction::Send(serde_json::json!({
            "version": 1,
            "type": "JapaneseModeSelected",
            "instance": "keybay",
            "field": field,
        })),
        Intent::ImeToggle => EventAction::Send(serde_json::json!({
            "version": 1,
            "type": "ModeToggleRequested",
            "instance": "keybay",
            "field": field,
        })),
        Intent::SetMode { mode } => match mode {
            InputMode::Hiragana => EventAction::Send(serde_json::json!({
                "version": 1,
                "type": "JapaneseModeSelected",
                "instance": "keybay",
                "field": field,
            })),
            InputMode::HalfAlpha | InputMode::FullAlpha => EventAction::Send(serde_json::json!({
                "version": 1,
                "type": "AlphanumericModeSelected",
                "instance": "keybay",
                "field": field,
            })),
            InputMode::Katakana => EventAction::Send(key_event_json(
                sess, state, 0x76, 0, false, false, false, false,
            )),
            InputMode::HalfKatakana => EventAction::Send(key_event_json(
                sess, state, 0x77, 0, false, false, false, false,
            )),
            _ => EventAction::LocalPass,
        },
        Intent::InputChar { text } => {
            if let Some(c) = text.chars().next() {
                let vk = if c == ' ' { 0x20 } else { 0 };
                EventAction::Send(key_event_json(
                    sess, state, vk, c as u32, false, false, false, false,
                ))
            } else {
                EventAction::LocalPass
            }
        }
        Intent::InsertSpace { halfwidth } => EventAction::Send(key_event_json(
            sess, state, 0x20, 0x20, !*halfwidth, false, false, false,
        )),
        Intent::Backspace => EventAction::Send(key_event_json(
            sess, state, 0x08, 0, false, false, false, false,
        )),
        Intent::Delete => EventAction::Send(key_event_json(
            sess, state, 0x2E, 0, false, false, false, false,
        )),
        Intent::StartConvert | Intent::NextCandidate => EventAction::Send(key_event_json(
            sess, state, 0x20, 0x20, false, false, false, false,
        )),
        Intent::PredictAndConvert => EventAction::Send(key_event_json(
            sess, state, 0x09, 0, false, false, false, false,
        )),
        Intent::PrevCandidate => EventAction::Send(key_event_json(
            sess, state, 0x26, 0, false, false, false, false,
        )),
        Intent::NextPage => EventAction::Send(key_event_json(
            sess, state, 0x22, 0, false, false, false, false,
        )),
        Intent::PrevPage => EventAction::Send(key_event_json(
            sess, state, 0x21, 0, false, false, false, false,
        )),
        Intent::MoveSegment { delta } => {
            let vk = if *delta < 0 { 0x25 } else { 0x27 };
            EventAction::Send(key_event_json(
                sess, state, vk, 0, false, false, false, false,
            ))
        }
        Intent::ResizeSegment { delta } => {
            let vk = if *delta < 0 { 0x25 } else { 0x27 };
            EventAction::Send(key_event_json(
                sess, state, vk, 0, true, false, false, false,
            ))
        }
        Intent::MoveCursor { delta } => {
            let vk = if *delta < 0 { 0x25 } else { 0x27 };
            EventAction::Send(key_event_json(
                sess, state, vk, 0, false, false, false, false,
            ))
        }
        Intent::CursorHome => EventAction::Send(key_event_json(
            sess, state, 0x24, 0, false, false, false, false,
        )),
        Intent::CursorEnd => EventAction::Send(key_event_json(
            sess, state, 0x23, 0, false, false, false, false,
        )),
        Intent::CommitAll | Intent::CommitRaw => EventAction::Send(key_event_json(
            sess, state, 0x0D, 0, false, false, false, false,
        )),
        Intent::CommitFirstSegment => EventAction::Send(key_event_json(
            sess, state, 0x0D, 0, true, false, false, false,
        )),
        Intent::Cancel => EventAction::Send(key_event_json(
            sess, state, 0x1B, 0, false, false, false, false,
        )),
        Intent::ClearAll => EventAction::Send(serde_json::json!({
            "version": 1,
            "type": "CommitRequested",
            "instance": "keybay",
            "field": field,
            "caret": { "moved": true, "passedKey": 0, "focusLeft": false },
        })),
        Intent::SelectCandidate { index } | Intent::SelectPageCandidate { page_index: index } => {
            EventAction::Send(serde_json::json!({
                "version": 1,
                "type": "CandidateClicked",
                "instance": "keybay",
                "field": field,
                "index": *index,
            }))
        }
        Intent::SelectCandidateById { id } => EventAction::Send(serde_json::json!({
            "version": 1,
            "type": "CandidateClicked",
            "instance": "keybay",
            "field": field,
            "index": *id,
        })),
        Intent::Transliterate { target } => {
            let vk = match target {
                TranslitTarget::Hiragana => 0x75,
                TranslitTarget::Katakana => 0x76,
                TranslitTarget::HalfKatakana => 0x77,
                TranslitTarget::FullAlpha => 0x78,
                TranslitTarget::HalfAlpha => 0x79,
            };
            EventAction::Send(key_event_json(
                sess, state, vk, 0, false, false, false, false,
            ))
        }
        _ => EventAction::LocalPass,
    }
}

/// UTF-16 `caret_back` units from the end of `text` -> UTF-8 byte offset.
fn caret_byte_from_back(text: &str, caret_back_utf16: i64) -> usize {
    if caret_back_utf16 <= 0 {
        return text.len();
    }
    let mut rem = caret_back_utf16;
    for (byte_idx, ch) in text.char_indices().rev() {
        rem -= ch.len_utf16() as i64;
        if rem <= 0 {
            return byte_idx;
        }
    }
    0
}

fn apply_meltype_output(
    sess: &mut PerSession,
    state: &mut SessionState,
    out: MeltypeOutput,
) -> SessionIntentOutcome {
    state.epoch += 1;

    sess.alt_keys_enabled = out
        .state
        .capture
        .as_ref()
        .is_some_and(|c| c.alt_keys);

    state.mode = match out.state.language_mode.as_str() {
        "Japanese" => InputMode::Hiragana,
        _ => InputMode::HalfAlpha,
    };

    state.mode_popup_ms = if out.state.mode_indicator_ms > 0 {
        Some(out.state.mode_indicator_ms as u32)
    } else {
        None
    };
    state.reading_preview = None;
    state.typed_keys = None;
    state.prompt_hint = None;
    state.candidate_meaning = None;

    let mut commit_buf = String::new();
    let mut deletion_range: Option<DeletionRange> = None;
    for edit in out.result.commits {
        if let Some(rb) = edit.remove_before
            && !rb.is_empty()
            && deletion_range.is_none()
        {
            let char_len = rb.chars().count() as u32;
            deletion_range = Some(DeletionRange {
                offset: -(char_len as i32),
                length: char_len,
            });
        }
        commit_buf.push_str(&edit.text);
    }

    match out.result.view {
        None => {
            sess.preedit_visible = false;
            state.clear_composition();
        }
        Some(view) => {
            let has_text = !view.text.is_empty();
            sess.preedit_visible = has_text;
            state.phase = if view.converting {
                SessionPhase::Converting
            } else if has_text {
                SessionPhase::Composing
            } else {
                SessionPhase::Idle
            };

            let mut spans = Vec::new();
            let mut segments = Vec::new();
            let mut full_text = String::new();

            if view.converting && !view.clauses.is_empty() {
                let mut byte_pos = 0usize;
                for (idx, clause) in view.clauses.iter().enumerate() {
                    let start = byte_pos;
                    byte_pos += clause.len();
                    spans.push(StyledSpan {
                        text: clause.clone(),
                        highlight: idx as i32 == view.selected_clause,
                        underline: true,
                    });
                    segments.push(Segment {
                        reading: clause.clone(),
                        start_byte: start,
                        end_byte: byte_pos,
                        locked: false,
                    });
                    full_text.push_str(clause);
                }
                state.active_segment = if view.selected_clause >= 0 {
                    (view.selected_clause as usize).min(segments.len().saturating_sub(1))
                } else {
                    0
                };
            } else {
                full_text = view.text.clone();
                if !full_text.is_empty() {
                    spans.push(StyledSpan {
                        text: full_text.clone(),
                        highlight: false,
                        underline: true,
                    });
                    segments.push(Segment {
                        reading: full_text.clone(),
                        start_byte: 0,
                        end_byte: full_text.len(),
                        locked: false,
                    });
                }
                state.active_segment = 0;
            }

            let cursor_byte = caret_byte_from_back(&full_text, view.caret_back);
            state.preedit = PreeditBuffer {
                raw: view.typed_keys.clone().unwrap_or_else(|| view.text.clone()),
                text: full_text.clone(),
                cursor_char: full_text[..cursor_byte].chars().count(),
            };
            state.preedit_spans = if spans.is_empty() { None } else { Some(spans) };
            state.preedit_cursor_byte = Some(cursor_byte);

            let seg_count = segments.len().max(1);
            let active = state.active_segment.min(seg_count - 1);
            state.segments = segments;
            state.segment_candidates = vec![Vec::new(); seg_count];
            state.selected_candidate = vec![0; seg_count];
            state.page_size = 9;
            state.candidate_paging = None;

            state.typed_keys = view.typed_keys.filter(|s| !s.is_empty());
            let mut hint_parts = Vec::new();
            if let Some(sp) = view.spelling_suggestion
                && !sp.is_empty()
            {
                hint_parts.push(sp);
            }
            if !view.hint.is_empty() {
                hint_parts.push(view.hint);
            }
            state.prompt_hint = if hint_parts.is_empty() {
                None
            } else {
                Some(hint_parts.join("　"))
            };

            if let Some(cands) = view.candidates
                && !cands.items.is_empty()
            {
                let total = cands.items.len();
                let mut list = Vec::with_capacity(total);
                for (idx, item) in cands.items.into_iter().enumerate() {
                    let note = cands.notes.get(idx).and_then(|n| n.clone());
                    list.push(Candidate {
                        text: item,
                        reading: view.text.clone(),
                        comment: note,
                        source: "meltype".into(),
                        score: 1.0 - (idx as f32 * 0.005),
                        id: Some(idx as i32),
                    });
                }
                let unfocused = cands.selected < 0;
                let selected_idx = if cands.selected >= 0 {
                    (cands.selected as usize).min(total - 1)
                } else {
                    0
                };
                state.segment_candidates[active] = list;
                state.selected_candidate[active] = selected_idx;
                state.candidate_paging = Some(CandidatePagingInfo {
                    total_count: None,
                    page_offset: 0,
                    has_prev: None,
                    has_next: None,
                    footer_label: None,
                    unfocused,
                    selection_labels: Vec::new(),
                    numbered: Some(cands.numbered),
                });

                state.candidate_meaning = cands.selected_meaning.filter(|m| !m.is_empty());
            }
        }
    }

    debug!(
        consumed = out.result.consumed,
        mode = ?state.mode,
        phase = ?state.phase,
        "meltype output applied"
    );

    SessionIntentOutcome {
        consumed: out.result.consumed,
        commit_text: if commit_buf.is_empty() {
            None
        } else {
            Some(commit_buf)
        },
        deletion_range,
    }
}

fn reset_meltype_host(host: &MeltypeHost) {
    for _ in 0..2 {
        let esc = serde_json::json!({
            "version": 1,
            "type": "KeyPressed",
            "instance": "keybay-stateless",
            "field": { "before": "", "after": "", "composing": true, "traits": [], "canRemove": false },
            "key": { "vk": 0x1B, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
        });
        let _ = host.handle_json(&esc.to_string());
    }
    let _ = host.handle_json(
        &serde_json::json!({
            "version": 1,
            "type": "JapaneseModeSelected",
            "instance": "keybay-stateless",
            "field": { "composing": false, "traits": [], "canRemove": false }
        })
        .to_string(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        build_meltype_converter_schema, meltype_converter_schema, run_custom_action,
    };
    use crate::types::{ConfigFieldKind, Modifiers};

    fn key_ev(keysym: u32, utf8: &str) -> RawKeyEvent {
        RawKeyEvent {
            keysym,
            keycode: 0,
            modifiers: Modifiers::default(),
            is_release: false,
            is_repeat: false,
            timestamp_ms: 1,
            utf8: utf8.to_string(),
        }
    }

    #[test]
    fn schema_has_valid_defaults_and_actions() {
        let schema = meltype_converter_schema(None);
        assert_eq!(schema.plugin_id, "meltype.converter");
        assert!(schema.fields.len() >= 19);
        let action_ids: Vec<&str> = schema.custom_actions.iter().map(|a| a.id.as_str()).collect();
        for expected in [
            "check_runtime",
            "update_runtime",
            "reload_runtime",
            "open_data_dir",
            "edit_userdict",
            "edit_romaji_table",
            "reset_learning",
        ] {
            assert!(action_ids.contains(&expected), "missing action {expected}");
        }
        assert!(schema.fields.iter().any(|f| f.key == "meltype_runtime_source"));
        assert!(schema.fields.iter().any(|f| f.key == "meltype_runtime_dir"));
        for f in &schema.fields {
            if let ConfigFieldKind::Select { options, default } = &f.spec {
                assert!(
                    options.iter().any(|o| o.value == *default),
                    "invalid default '{}' for {}",
                    default,
                    f.key
                );
            }
        }
    }

    #[test]
    fn dynamic_schema_parses_upstream_json_and_filters_platforms() {
        let tmp = std::env::temp_dir().join("keybay-meltype-schema-test.json");
        let sample = serde_json::json!({
            "type": "object",
            "properties": {
                "$schema": { "type": "string", "default": "./config.schema.json" },
                "Enabled": { "type": "boolean", "default": true },
                "WinOnlyOpt": {
                    "type": "boolean",
                    "title": "Windows Only",
                    "x-platforms": ["Windows"],
                    "x-category": "1. 全般",
                    "default": false
                },
                "LinuxOpt": {
                    "type": "boolean",
                    "title": "Linux Supported",
                    "description": "Works on Linux",
                    "x-platforms": ["Windows", "Linux"],
                    "x-category": "5. 変換",
                    "default": true
                },
                "FuturePreset": {
                    "enum": ["Fast", "Smart"],
                    "enumDescriptions": ["Fast Mode", "Smart Mode"],
                    "title": "Future AI Preset",
                    "x-category": "14. Experimental",
                    "default": "Fast"
                },
                "ZenzaiModelPath": {
                    "type": "string",
                    "title": "Model Path",
                    "x-category": "5. 変換",
                    "default": ""
                }
            }
        });
        std::fs::write(&tmp, sample.to_string()).unwrap();
        let mut live = serde_json::Map::new();
        live.insert("FuturePreset".into(), serde_json::json!("Smart"));

        let schema = build_meltype_converter_schema(Some(&live), Some(&tmp));
        let _ = std::fs::remove_file(&tmp);

        let keys: Vec<&str> = schema.fields.iter().map(|f| f.key.as_str()).collect();
        assert!(!keys.contains(&"WinOnlyOpt"));
        assert!(!keys.contains(&"Enabled"));
        assert!(keys.contains(&"LinuxOpt"));
        assert!(keys.contains(&"FuturePreset"));
        assert!(keys.contains(&"ZenzaiModelPath"));
        assert!(keys.contains(&"meltype_runtime_source"));

        let preset = schema
            .fields
            .iter()
            .find(|f| f.key == "FuturePreset")
            .unwrap();
        match &preset.spec {
            ConfigFieldKind::Select { options, default } => {
                assert_eq!(default, "Smart");
                assert_eq!(options.len(), 2);
                assert_eq!(options[1].label, "Smart Mode");
            }
            other => panic!("unexpected spec: {other:?}"),
        }

        let model = schema
            .fields
            .iter()
            .find(|f| f.key == "ZenzaiModelPath")
            .unwrap();
        assert!(matches!(model.spec, ConfigFieldKind::FilePath { .. }));
        assert_eq!(model.scope.as_deref(), Some("module"));
    }

    #[test]
    fn caret_byte_back_handles_utf8_and_utf16() {
        let s = "日本🍒語";
        assert_eq!(caret_byte_from_back(s, 0), s.len());
        assert_eq!(&s[..caret_byte_from_back(s, 1)], "日本🍒");
        // Cherry emoji is a surrogate pair (2 UTF-16 units)
        assert_eq!(&s[..caret_byte_from_back(s, 3)], "日本");
    }

    static TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn live_meltype_japanese_conversion_and_english_detection() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        if crate::native::resolve_runtime_dir().is_none() {
            return;
        }
        let check = run_custom_action("check_runtime", &serde_json::json!({})).unwrap();
        assert_eq!(check["ok"], true, "check_runtime failed: {check}");
        assert_eq!(check["has_mozc_helper"], true, "check: {check}");
        if std::env::var("KEYBAY_MELTYPE_INPROCESS").is_err() {
            assert_eq!(check["mode"], "worker", "expected isolated worker mode: {check}");
        }
        let gen_before = check["generation"].as_u64().unwrap();

        let pool = MeltypeSessionPool::new();
        let mut st = SessionState {
            session_id: 7001,
            epoch: 0,
            phase: SessionPhase::Idle,
            mode: InputMode::Hiragana,
            preedit: PreeditBuffer::default(),
            preedit_spans: None,
            preedit_cursor_byte: None,
            segments: Vec::new(),
            locked_splits: Vec::new(),
            active_segment: 0,
            segment_candidates: Vec::new(),
            selected_candidate: Vec::new(),
            page_size: 9,
            candidate_paging: None,
            reading_preview: None,
            typed_keys: None,
            prompt_hint: None,
            candidate_meaning: None,
            mode_popup_ms: None,
            surrounding_text: None,
            surrounding_cursor: 0,
            surrounding_anchor: 0,
            custom_data: serde_json::Value::Object(Default::default()),
        };

        // 1) Type "nihongo" and press Space -> should produce Japanese conversion candidates without mutating user learning.
        for ch in ['n', 'i', 'h', 'o', 'n', 'g', 'o'] {
            let s = ch.to_string();
            let out = pool
                .handle_intent(7001, &mut st, &Intent::RawKey { key: key_ev(ch as u32, &s) })
                .unwrap();
            assert!(out.consumed);
        }
        let space_out = pool
            .handle_intent(
                7001,
                &mut st,
                &Intent::RawKey {
                    key: key_ev(0x0020, " "),
                },
            )
            .unwrap();
        assert!(space_out.consumed);
        let cands = &st.segment_candidates[st.active_segment];
        assert!(
            st.preedit.text.contains("日本語") || cands.iter().any(|c| c.text.contains("日本語")),
            "expected Japanese conversion for 'nihongo', got preedit='{}', cands={:?}",
            st.preedit.text,
            cands.iter().map(|c| &c.text).collect::<Vec<_>>()
        );

        // Cancel composition cleanly without committing
        pool.reset_session(7001).unwrap();
        st.clear_composition();

        // 2) Auto-detection: type "hello" -> stays English "hello" / "hello" preedit!
        for ch in ['h', 'e', 'l', 'l', 'o'] {
            let s = ch.to_string();
            let out = pool
                .handle_intent(7001, &mut st, &Intent::RawKey { key: key_ev(ch as u32, &s) })
                .unwrap();
            assert!(out.consumed);
        }
        assert!(
            st.preedit.text.eq_ignore_ascii_case("hello"),
            "expected Meltype auto-detection to keep 'hello' as English, got '{}'",
            st.preedit.text
        );

        // 3) Stateless Method 2 reconversion works on hiragana segments directly.
        let stateless = pool
            .convert_segments_stateless(&[Segment {
                reading: "にほんご".into(),
                start_byte: 0,
                end_byte: "にほんご".len(),
                locked: false,
            }])
            .unwrap();
        assert!(
            stateless[0].iter().any(|c| c.text == "日本語"),
            "expected Method 2 stateless conversion to yield 日本語, got {:?}",
            stateless[0].iter().map(|c| &c.text).collect::<Vec<_>>()
        );
        let stateless_multi = pool
            .convert_segments_stateless(&[Segment {
                reading: "にほんごがっこう".into(),
                start_byte: 0,
                end_byte: "にほんごがっこう".len(),
                locked: false,
            }])
            .unwrap();
        assert!(
            stateless_multi[0].iter().any(|c| c.text == "日本語学校"),
            "expected multi-clause stateless conversion to preserve full segment, got {:?}",
            stateless_multi[0].iter().map(|c| &c.text).collect::<Vec<_>>()
        );

        // Verify hot-reloading worker bumps generation and stateless conversion recovers cleanly.
        if check["mode"] == "worker" {
            let reloaded = run_custom_action("reload_runtime", &serde_json::json!({})).unwrap();
            assert_eq!(reloaded["ok"], true, "reload_runtime failed: {reloaded}");
            assert!(
                reloaded["generation"].as_u64().unwrap() > gen_before,
                "expected generation to increment on reload: {reloaded}"
            );
            let after_reload = pool
                .convert_segments_stateless(&[Segment {
                    reading: "にほんご".into(),
                    start_byte: 0,
                    end_byte: "にほんご".len(),
                    locked: false,
                }])
                .unwrap();
            assert!(
                after_reload[0].iter().any(|c| c.text == "日本語"),
                "expected conversion to recover after worker reload"
            );
        }

        pool.close_session(7001);
    }

    #[test]
    fn open_pipeline_preedit_segmenter_converter_work_independently() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        if crate::native::resolve_runtime_dir().is_none() {
            return;
        }
        let pool = MeltypeSessionPool::new();

        // 1a) Preedit Japanese romaji typing + pending raw consonant + 'n' handling.
        let mut jp_buf = PreeditBuffer::default();
        for ch in ["n", "i", "h", "o", "n", "g", "o", "k"] {
            jp_buf = pool
                .apply_preedit_edit(&jp_buf, PreeditOp::InsertChar(ch.into()))
                .unwrap();
        }
        assert_eq!(jp_buf.text, "にほんご");
        assert_eq!(jp_buf.raw, "k");

        let n_buf = pool
            .apply_preedit_edit(&PreeditBuffer::default(), PreeditOp::InsertChar("n".into()))
            .unwrap();
        assert_eq!(n_buf.raw, "n");
        let ni_buf = pool
            .apply_preedit_edit(&n_buf, PreeditOp::InsertChar("i".into()))
            .unwrap();
        assert_eq!(ni_buf.text, "に");
        assert!(ni_buf.raw.is_empty());

        // 1b) Preedit English auto-detection ("hello" -> stays "hello"!).
        let mut en_buf = PreeditBuffer::default();
        for ch in ["h", "e", "l", "l", "o"] {
            en_buf = pool
                .apply_preedit_edit(&en_buf, PreeditOp::InsertChar(ch.into()))
                .unwrap();
        }
        assert!(en_buf.text.eq_ignore_ascii_case("hello"), "got {en_buf:?}");
        assert!(en_buf.raw.is_empty());

        // 2) Segmenter: multi-clause splitting + locked splits.
        let sent = "にほんごがっこうをべんきょうする";
        let segs = pool.segment_text(sent, 0, &[]).unwrap();
        assert_eq!(segs.len(), 2, "expected 2 clauses, got {segs:?}");
        assert_eq!(segs[0].reading, "にほんごがっこうを");
        assert_eq!(segs[1].reading, "べんきょうする");

        let locked = pool.segment_text(sent, 0, &["にほんご".len()]).unwrap();
        assert_eq!(locked[0].reading, "にほんご");
        assert!(locked[0].locked);

        // 3) Converter: live conversion, multi-clause conversion, and EN pass-through.
        let live_out = pool
            .convert_request(&ConvertRequest {
                segments: vec![Segment {
                    reading: "きょうはいいてんき".into(),
                    start_byte: 0,
                    end_byte: "きょうはいいてんき".len(),
                    locked: false,
                }],
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 1,
                is_suggest: true,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert!(
            live_out
                .live_commit_text
                .as_deref()
                .is_some_and(|s| s.contains("天気")),
            "expected live conversion for 'きょうはいいてんき', got {live_out:?}"
        );

        let conv_out = pool
            .convert_request(&ConvertRequest {
                segments: segs,
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 2,
                is_suggest: false,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert_eq!(conv_out.segment_candidates.len(), 2);
        assert!(conv_out.segment_candidates[0].iter().any(|c| c.text.contains("日本語学校")));
        assert!(conv_out.segment_candidates[1].iter().any(|c| c.text.contains("勉強")));

        let en_out = pool
            .convert_request(&ConvertRequest {
                segments: vec![Segment {
                    reading: "hello".into(),
                    start_byte: 0,
                    end_byte: 5,
                    locked: false,
                }],
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 3,
                is_suggest: true,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert_eq!(en_out.live_commit_text.as_deref(), Some("hello"));

        // 4) Mixed JP/EN sentence ("watashihaLinuxwotsukau") preserves "Linux" end-to-end!
        let mut mixed_buf = PreeditBuffer::default();
        for ch in "watashihaLinuxwotsukau".chars() {
            mixed_buf = pool
                .apply_preedit_edit(&mixed_buf, PreeditOp::InsertChar(ch.to_string()))
                .unwrap();
        }
        assert_eq!(mixed_buf.text, "わたしはLinuxをつかう");
        let mixed_segs = pool.segment_text(&mixed_buf.text, 0, &[]).unwrap();
        assert_eq!(
            mixed_segs.iter().map(|s| s.reading.as_str()).collect::<Vec<_>>(),
            vec!["わたしは", "Linux", "を", "つかう"]
        );
        let mixed_out = pool
            .convert_request(&ConvertRequest {
                segments: mixed_segs,
                active_segment: 0,
                surrounding_text: None,
                surrounding_cursor: 0,
                epoch: 4,
                is_suggest: true,
                mode: InputMode::Hiragana,
            })
            .unwrap();
        assert_eq!(mixed_out.live_commit_text.as_deref(), Some("私はLinuxを使う"));
    }

    #[test]
    fn small_kana_and_sokuon_after_backspace_stay_kana() {
        let _guard = TEST_MUTEX.lock().unwrap_or_else(|e| e.into_inner());
        if crate::native::resolve_runtime_dir().is_none() {
            return;
        }
        let pool = MeltypeSessionPool::new();

        // 1) "tesutotta" -> Backspace x2 (erase "った") -> retype "tta" must yield "てすとった", NOT "てすとttあ"
        let mut buf = PreeditBuffer::default();
        for ch in "tesutotta".chars() {
            buf = pool.apply_preedit_edit(&buf, PreeditOp::InsertChar(ch.to_string())).unwrap();
        }
        assert_eq!(buf.text, "てすとった");
        buf = pool.apply_preedit_edit(&buf, PreeditOp::Backspace).unwrap();
        buf = pool.apply_preedit_edit(&buf, PreeditOp::Backspace).unwrap();
        assert_eq!(buf.text, "てすと");
        for ch in "tta".chars() {
            buf = pool.apply_preedit_edit(&buf, PreeditOp::InsertChar(ch.to_string())).unwrap();
        }
        assert_eq!(buf.text, "てすとった");
        assert!(buf.raw.is_empty());

        // 2) Delete only "た" leaving "てすとっ" -> type "ti" => "てすとっち"
        buf = pool.apply_preedit_edit(&buf, PreeditOp::Backspace).unwrap();
        assert_eq!(buf.text, "てすとっ");
        for ch in "ti".chars() {
            buf = pool.apply_preedit_edit(&buf, PreeditOp::InsertChar(ch.to_string())).unwrap();
        }
        assert_eq!(buf.text, "てすとっち");

        // 3) Small kana sequences (xtu/ltu/lya/xtsu/lwa/kka/tcha) after Backspace stay kana
        for (seq, expected) in [
            ("xtu", "てすとっ"),
            ("ltu", "てすとっ"),
            ("lya", "てすとゃ"),
            ("xtsu", "てすとっ"),
            ("ltsu", "てすとっ"),
            ("lwa", "てすとゎ"),
            ("kka", "てすとっか"),
            ("tcha", "てすとっちゃ"),
        ] {
            // Fresh (via mirror)
            let mut m = PreeditBuffer::default();
            for ch in ("tesuto".to_string() + seq).chars() {
                m = pool.apply_preedit_edit(&m, PreeditOp::InsertChar(ch.to_string())).unwrap();
            }
            assert_eq!(m.text, expected, "fresh seq={seq}");
            assert!(m.raw.is_empty(), "fresh seq={seq} left raw={}", m.raw);

            // After Backspace (fallback path)
            let mut b = PreeditBuffer::default();
            for ch in "tesuto".chars() {
                b = pool.apply_preedit_edit(&b, PreeditOp::InsertChar(ch.to_string())).unwrap();
            }
            b = pool.apply_preedit_edit(&b, PreeditOp::Backspace).unwrap();
            for ch in ("to".to_string() + seq).chars() {
                b = pool.apply_preedit_edit(&b, PreeditOp::InsertChar(ch.to_string())).unwrap();
            }
            assert_eq!(b.text, expected, "seq={seq}");
            assert!(b.raw.is_empty(), "seq={seq} left raw={}", b.raw);
        }

        // 4) From empty: "tt" -> sokuon + raw 't', then 'a' -> "った"; "nn"/"xn" -> "ん"; "hello" stays English
        let mut tt = PreeditBuffer::default();
        tt = pool.apply_preedit_edit(&tt, PreeditOp::InsertChar("t".into())).unwrap();
        tt = pool.apply_preedit_edit(&tt, PreeditOp::InsertChar("t".into())).unwrap();
        assert_eq!(tt.text, "っ");
        assert_eq!(tt.raw, "t");
        tt = pool.apply_preedit_edit(&tt, PreeditOp::InsertChar("a".into())).unwrap();
        assert_eq!(tt.text, "った");
        assert!(tt.raw.is_empty());

        let mut en = PreeditBuffer::default();
        for ch in "hello".chars() {
            en = pool.apply_preedit_edit(&en, PreeditOp::InsertChar(ch.to_string())).unwrap();
        }
        assert!(en.text.eq_ignore_ascii_case("hello"));
    }
}
