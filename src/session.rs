use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Result;
use serde::Deserialize;
use tracing::{debug, warn};

use crate::keys::{alt_vk, is_shift_keysym, resolve_vk_and_char};
use crate::native::{MeltypeHost, MeltypeNativeLib};
use crate::types::{
    Candidate, CandidatePagingInfo, DeletionRange, InputMode, Intent, PreeditBuffer,
    RawKeyEvent, Segment, SessionIntentOutcome, SessionPhase, SessionState, StyledSpan,
    TranslitTarget,
};

struct PerSession {
    host: MeltypeHost,
    shift_held: bool,
    alt_down: i32,
    alt_interrupted: bool,
    alt_keys_enabled: bool,
    preedit_visible: bool,
}

pub struct MeltypeSessionPool {
    sessions: Mutex<HashMap<u64, PerSession>>,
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
        }
    }

    pub fn warm_up(&self) -> Result<()> {
        let _ = MeltypeNativeLib::global()?;
        Ok(())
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
        if !guard.contains_key(&session_id) {
            let lib = MeltypeNativeLib::global()?;
            let host = lib.create_host()?;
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

    /// Extract editable hiragana reading from the current active Meltype composition via F6.
    pub fn extract_editable_reading(
        &self,
        session_id: u64,
        state: &SessionState,
    ) -> Result<Option<String>> {
        if state.preedit.text.is_empty()
            || state.mode == InputMode::Direct
            || state.preedit.text.is_ascii()
        {
            return Ok(None);
        }
        let mut guard = self.sessions.lock().expect("meltype sessions lock");
        let Some(sess) = guard.get_mut(&session_id) else {
            return Ok(None);
        };
        let f6 = serde_json::json!({
            "version": 1,
            "type": "KeyPressed",
            "instance": "keybay",
            "field": { "composing": true, "traits": [], "canRemove": false },
            "key": { "vk": 0x75, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
        });
        let raw = sess.host.handle_json(&f6.to_string())?;
        let parsed: MeltypeOutput = serde_json::from_str(&raw)?;
        let reading = parsed
            .result
            .view
            .map(|v| v.text)
            .filter(|t| !t.is_empty());

        if reading.is_some() {
            let reset_req = serde_json::json!({
                "version": 1,
                "type": "CommitRequested",
                "instance": "keybay",
                "field": { "composing": sess.preedit_visible, "traits": [], "canRemove": false },
                "caret": { "moved": true, "passedKey": 0, "focusLeft": true }
            });
            let _ = sess.host.handle_json(&reset_req.to_string());
            sess.preedit_visible = false;
            sess.shift_held = false;
        }
        Ok(reading)
    }

    /// Fallback stateless candidate conversion when used alongside external Preedit/Segmenter slots.
    pub fn convert_segments_stateless(&self, segments: &[Segment]) -> Result<Vec<Vec<Candidate>>> {
        let lib = MeltypeNativeLib::global()?;
        let host = lib.create_host()?;
        let mut all = Vec::with_capacity(segments.len());
        let jp = serde_json::json!({
            "version": 1,
            "type": "JapaneseModeSelected",
            "instance": "keybay-stateless",
            "field": { "composing": false, "traits": [], "canRemove": false }
        });
        let _ = host.handle_json(&jp.to_string());

        for seg in segments {
            let mut list = Vec::new();
            // Method 2 reconversion: pass selection reading + vk Convert (0x1C), zero romaji tables needed.
            let conv = serde_json::json!({
                "version": 1,
                "type": "KeyPressed",
                "instance": "keybay-stateless",
                "field": {
                    "before": "",
                    "after": "",
                    "selection": seg.reading,
                    "composing": false,
                    "traits": [],
                    "canRemove": false
                },
                "key": { "vk": 0x1C, "ch": 0, "shift": false, "ctrl": false, "alt": false, "command": false }
            });
            if let Ok(raw) = host.handle_json(&conv.to_string())
                && let Ok(out) = serde_json::from_str::<MeltypeOutput>(&raw)
                && let Some(view) = out.result.view
            {
                let (prefix, suffix) = if view.clauses.len() > 1 {
                    let sel = (view.selected_clause.max(0) as usize).min(view.clauses.len() - 1);
                    (view.clauses[..sel].concat(), view.clauses[sel + 1..].concat())
                } else {
                    (String::new(), String::new())
                };
                if let Some(cands) = view.candidates {
                    for (idx, text) in cands.items.into_iter().enumerate() {
                        let note = cands.notes.get(idx).and_then(|n| n.clone());
                        list.push(Candidate {
                            text: format!("{prefix}{text}{suffix}"),
                            reading: seg.reading.clone(),
                            comment: note,
                            source: "meltype".into(),
                            score: 1.0 - (idx as f32 * 0.01),
                            id: Some(idx as i32),
                        });
                    }
                } else if !view.text.is_empty() {
                    list.push(Candidate {
                        text: view.text,
                        reading: seg.reading.clone(),
                        comment: None,
                        source: "meltype".into(),
                        score: 0.9,
                        id: None,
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
                    id: None,
                });
            }
            all.push(list);
            let reset = serde_json::json!({
                "version": 1,
                "type": "CommitRequested",
                "instance": "keybay-stateless",
                "field": { "composing": true, "traits": [], "canRemove": false },
                "caret": { "moved": true, "passedKey": 0, "focusLeft": true }
            });
            let _ = host.handle_json(&reset.to_string());
        }
        Ok(all)
    }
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
    state.aux_up_text = None;
    state.aux_down_text = None;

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

            let mut aux_parts = Vec::new();
            if let Some(tk) = view.typed_keys
                && !tk.is_empty()
            {
                aux_parts.push(tk);
            }
            if let Some(sp) = view.spelling_suggestion
                && !sp.is_empty()
            {
                aux_parts.push(sp);
            }
            if !view.hint.is_empty() {
                aux_parts.push(view.hint);
            }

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
                    total_count: Some(total as u32),
                    page_offset: 0,
                    has_prev: None,
                    has_next: None,
                    footer_label: None,
                    unfocused,
                    selection_labels: Vec::new(),
                    numbered: Some(cands.numbered),
                });

                if let Some(meaning) = cands.selected_meaning
                    && !meaning.is_empty()
                {
                    aux_parts.push(meaning);
                }
            }

            if !aux_parts.is_empty() {
                state.aux_down_text = Some(aux_parts.join("　"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{meltype_converter_schema, run_custom_action};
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
        assert!(schema.fields.len() >= 40);
        assert_eq!(schema.custom_actions.len(), 5);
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
    fn caret_byte_back_handles_utf8_and_utf16() {
        let s = "日本🍒語";
        assert_eq!(caret_byte_from_back(s, 0), s.len());
        assert_eq!(&s[..caret_byte_from_back(s, 1)], "日本🍒");
        // Cherry emoji is a surrogate pair (2 UTF-16 units)
        assert_eq!(&s[..caret_byte_from_back(s, 3)], "日本");
    }

    #[test]
    fn live_meltype_japanese_conversion_and_english_detection() {
        if crate::native::resolve_runtime_dir().is_none() {
            return;
        }
        let check = run_custom_action("check_runtime", &serde_json::json!({})).unwrap();
        assert_eq!(check["ok"], true, "check_runtime failed: {check}");
        assert_eq!(check["has_mozc_helper"], true, "check: {check}");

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
            aux_up_text: None,
            aux_down_text: None,
            mode_popup_ms: None,
            correction_active: false,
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

        // 4) extract_editable_reading returns None for pure ASCII English preedit, and hiragana for converted Japanese.
        assert_eq!(pool.extract_editable_reading(7001, &st).unwrap(), None);
        pool.reset_session(7001).unwrap();
        st.clear_composition();
        for ch in ['n', 'i', 'h', 'o', 'n', 'g', 'o'] {
            let s = ch.to_string();
            pool.handle_intent(7001, &mut st, &Intent::RawKey { key: key_ev(ch as u32, &s) })
                .unwrap();
        }
        pool.handle_intent(7001, &mut st, &Intent::StartConvert)
            .unwrap();
        let extracted = pool.extract_editable_reading(7001, &st).unwrap();
        assert_eq!(extracted.as_deref(), Some("にほんご"));

        pool.close_session(7001);
    }
}
