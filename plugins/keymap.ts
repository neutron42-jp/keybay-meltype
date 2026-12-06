import type { HostContext, KeymapAction, KeymapPlugin, RawKeyEvent, StateSnapshot } from '../../types/keybay';
import {
  createModifierTracker,
  handleGlobalImeBindings,
  matchesCombo,
  parseComboList,
} from 'keybay/shared/keymap';

export const manifest = {
  id: 'meltype.keymap',
  name: 'Configurable Meltype Keymap',
  version: '0.1.0',
  provides: ['keymap'],
  configSchema: {
    plugin_id: 'meltype.keymap',
    display_name: 'Meltype Keymap',
    description: 'Configurable semantic bindings compatible with all pipeline modules while preserving Meltype EN/JP auto-detection',
    fields: [
      {
        key: 'shift_tap_action',
        label: 'Shift Single-Tap Action (When Keybay Direct)',
        spec: {
          kind: 'select',
          options: [
            { value: 'none', label: 'Disabled' },
            { value: 'ime_toggle', label: 'IME On / Off Toggle' },
            { value: 'ime_on', label: 'IME On' },
            { value: 'ime_off', label: 'IME Off' },
          ],
          default: 'none',
        },
      },
      { key: 'shift_tap_max_ms', label: 'Shift Tap Window (ms)', spec: { kind: 'int_range', min: 80, max: 600, step: 10, default: 250 } },
      { key: 'sands', label: 'SandS (Hold Space as Shift)', spec: { kind: 'toggle', default: false } },
      {
        key: 'label_select_keys',
        label: 'Direct Candidate Selection While Converting',
        spec: {
          kind: 'select',
          options: [
            { value: 'numbers_and_alt', label: '1-9 while converting, Alt+1-9 while composing' },
            { value: 'numbers', label: '1-9 while converting' },
            { value: 'off', label: 'Disabled' },
          ],
          default: 'numbers_and_alt',
        },
      },
      { key: 'ime_on', label: 'Wake from Keybay Direct (IME On)', spec: { kind: 'keybind', default: 'Henkan, Hiragana, Zenkaku_Hankaku, Ctrl+Space' } },
      { key: 'ime_off', label: 'Force Keybay Direct Override (Optional)', description: 'Leave empty to let Meltype handle EN/JP switching internally', spec: { kind: 'keybind', default: '' } },
      { key: 'ime_toggle', label: 'IME On / Off Toggle', spec: { kind: 'keybind', default: '' } },
      { key: 'convert', label: 'Start Conversion', spec: { kind: 'keybind', default: 'Space, Henkan' } },
      { key: 'predict_and_convert', label: 'Predict and Convert', spec: { kind: 'keybind', default: 'Tab' } },
      { key: 'commit', label: 'Commit', spec: { kind: 'keybind', default: 'Return, Ctrl+m' } },
      { key: 'commit_first_segment', label: 'Commit First Segment', spec: { kind: 'keybind', default: 'Ctrl+Down' } },
      { key: 'commit_raw', label: 'Commit Raw Reading', spec: { kind: 'keybind', default: '' } },
      { key: 'next_candidate', label: 'Next Candidate', spec: { kind: 'keybind', default: 'Space, Down, Henkan' } },
      { key: 'prev_candidate', label: 'Previous Candidate', spec: { kind: 'keybind', default: 'Shift+Space, Up, Shift+Tab' } },
      { key: 'next_page', label: 'Next Candidate Page', spec: { kind: 'keybind', default: 'Page_Down, Shift+Down' } },
      { key: 'prev_page', label: 'Previous Candidate Page', spec: { kind: 'keybind', default: 'Page_Up, Shift+Up' } },
      { key: 'segment_left', label: 'Move Clause Left', spec: { kind: 'keybind', default: 'Left' } },
      { key: 'segment_right', label: 'Move Clause Right', spec: { kind: 'keybind', default: 'Right' } },
      { key: 'segment_first', label: 'Move to First Clause', spec: { kind: 'keybind', default: 'Home' } },
      { key: 'segment_last', label: 'Move to Last Clause', spec: { kind: 'keybind', default: 'End' } },
      { key: 'segment_shrink', label: 'Shrink Clause', spec: { kind: 'keybind', default: 'Shift+Left' } },
      { key: 'segment_expand', label: 'Expand Clause', spec: { kind: 'keybind', default: 'Shift+Right' } },
      { key: 'cursor_left', label: 'Move Preedit Cursor Left', spec: { kind: 'keybind', default: 'Left' } },
      { key: 'cursor_right', label: 'Move Preedit Cursor Right', spec: { kind: 'keybind', default: 'Right' } },
      { key: 'cursor_home', label: 'Move Preedit Cursor Home', spec: { kind: 'keybind', default: 'Home' } },
      { key: 'cursor_end', label: 'Move Preedit Cursor End', spec: { kind: 'keybind', default: 'End' } },
      { key: 'backspace', label: 'Backspace', spec: { kind: 'keybind', default: 'BackSpace' } },
      { key: 'delete', label: 'Delete at Cursor', spec: { kind: 'keybind', default: 'Delete' } },
      { key: 'cancel', label: 'Cancel / Step Back', spec: { kind: 'keybind', default: 'Escape' } },
      { key: 'convert_to_hiragana', label: 'To Hiragana (F6)', spec: { kind: 'keybind', default: 'F6' } },
      { key: 'convert_to_katakana', label: 'To Katakana (F7)', spec: { kind: 'keybind', default: 'F7' } },
      { key: 'convert_to_half_katakana', label: 'To Halfwidth Katakana (F8)', spec: { kind: 'keybind', default: 'F8' } },
      { key: 'convert_to_full_alpha', label: 'To Fullwidth Alphanumeric (F9)', spec: { kind: 'keybind', default: 'F9' } },
      { key: 'convert_to_half_alpha', label: 'To Halfwidth Alphanumeric (F10)', spec: { kind: 'keybind', default: 'F10' } },
    ],
  },
};

export function apply(ctx: HostContext): KeymapPlugin {
  const cfg = ctx.config;
  const labelMode = String(cfg.label_select_keys ?? 'numbers_and_alt');
  const tracker = createModifierTracker(
    String(cfg.shift_tap_action ?? 'none'),
    Number(cfg.shift_tap_max_ms ?? 250),
    cfg.sands === true,
  );
  ctx.effect(() => tracker.reset());

  const b = {
    imeOn: parseComboList(cfg.ime_on ?? 'Henkan, Hiragana, Zenkaku_Hankaku, Ctrl+Space'),
    imeOff: parseComboList(cfg.ime_off ?? ''),
    imeToggle: parseComboList(cfg.ime_toggle ?? ''),
    convert: parseComboList(cfg.convert ?? 'Space, Henkan'),
    predictAndConvert: parseComboList(cfg.predict_and_convert ?? 'Tab'),
    commit: parseComboList(cfg.commit ?? 'Return, Ctrl+m'),
    commitFirstSegment: parseComboList(cfg.commit_first_segment ?? 'Ctrl+Down'),
    commitRaw: parseComboList(cfg.commit_raw ?? ''),
    nextCandidate: parseComboList(cfg.next_candidate ?? 'Space, Down, Henkan'),
    prevCandidate: parseComboList(cfg.prev_candidate ?? 'Shift+Space, Up, Shift+Tab'),
    nextPage: parseComboList(cfg.next_page ?? 'Page_Down, Shift+Down'),
    prevPage: parseComboList(cfg.prev_page ?? 'Page_Up, Shift+Up'),
    segmentLeft: parseComboList(cfg.segment_left ?? 'Left'),
    segmentRight: parseComboList(cfg.segment_right ?? 'Right'),
    segmentFirst: parseComboList(cfg.segment_first ?? 'Home'),
    segmentLast: parseComboList(cfg.segment_last ?? 'End'),
    segmentShrink: parseComboList(cfg.segment_shrink ?? 'Shift+Left'),
    segmentExpand: parseComboList(cfg.segment_expand ?? 'Shift+Right'),
    cursorLeft: parseComboList(cfg.cursor_left ?? 'Left'),
    cursorRight: parseComboList(cfg.cursor_right ?? 'Right'),
    cursorHome: parseComboList(cfg.cursor_home ?? 'Home'),
    cursorEnd: parseComboList(cfg.cursor_end ?? 'End'),
    backspace: parseComboList(cfg.backspace ?? 'BackSpace'),
    del: parseComboList(cfg.delete ?? 'Delete'),
    cancel: parseComboList(cfg.cancel ?? 'Escape'),
    toHiragana: parseComboList(cfg.convert_to_hiragana ?? 'F6'),
    toKatakana: parseComboList(cfg.convert_to_katakana ?? 'F7'),
    toHalfKatakana: parseComboList(cfg.convert_to_half_katakana ?? 'F8'),
    toFullAlpha: parseComboList(cfg.convert_to_full_alpha ?? 'F9'),
    toHalfAlpha: parseComboList(cfg.convert_to_half_alpha ?? 'F10'),
  };

  function resolveNumberKey(key: RawKeyEvent, inConverting: boolean): number {
    const alt = key.modifiers.alt && !key.modifiers.ctrl && !key.modifiers.super;
    if (alt && key.keysym >= 0x31 && key.keysym <= 0x39 && labelMode !== 'off') {
      return key.keysym - 0x31;
    }
    if (
      inConverting &&
      (labelMode === 'numbers_and_alt' || labelMode === 'numbers') &&
      !key.modifiers.ctrl &&
      !key.modifiers.alt &&
      !key.modifiers.super &&
      key.utf8.length === 1 &&
      key.utf8 >= '1' &&
      key.utf8 <= '9'
    ) {
      return Number(key.utf8) - 1;
    }
    return -1;
  }

  function matchTable(
    key: RawKeyEvent,
    effectiveShift: boolean,
    rules: [typeof b.convert, Record<string, unknown>][],
  ): KeymapAction | null {
    for (const [combos, intent] of rules) {
      if (matchesCombo(key, combos, effectiveShift)) {
        return { type: 'Consumed', intents: [intent as never] };
      }
    }
    return null;
  }

  return {
    handleKey(key: RawKeyEvent, state: StateSnapshot): KeymapAction {
      const pre = tracker.process(key, b.imeOn, b.imeOff, b.imeToggle);
      if (pre.action) return pre.action;
      if (key.is_release) return { type: 'PassThrough' };
      const effectiveShift = pre.effectiveShift;

      const globalIme = handleGlobalImeBindings(key, state, effectiveShift, b.imeOn, b.imeOff, b.imeToggle);
      if (globalIme) return globalIme;

      if (state.mode === 'Direct') {
        return { type: 'PassThrough' };
      }

      const translitRules: [typeof b.convert, Record<string, unknown>][] = [
        [b.toHiragana, { type: 'Transliterate', target: 'Hiragana' }],
        [b.toKatakana, { type: 'Transliterate', target: 'Katakana' }],
        [b.toHalfKatakana, { type: 'Transliterate', target: 'HalfKatakana' }],
        [b.toFullAlpha, { type: 'Transliterate', target: 'FullAlpha' }],
        [b.toHalfAlpha, { type: 'Transliterate', target: 'HalfAlpha' }],
      ];

      if (state.phase === 'Converting') {
        const hit = matchTable(key, effectiveShift, [
          [b.commit, { type: 'CommitAll' }],
          [b.commitFirstSegment, { type: 'CommitFirstSegment' }],
          [b.commitRaw, { type: 'CommitRaw' }],
          [b.nextCandidate, { type: 'NextCandidate' }],
          [b.prevCandidate, { type: 'PrevCandidate' }],
          [b.nextPage, { type: 'NextPage' }],
          [b.prevPage, { type: 'PrevPage' }],
          [b.segmentShrink, { type: 'ResizeSegment', delta: -1 }],
          [b.segmentExpand, { type: 'ResizeSegment', delta: 1 }],
          [b.segmentLeft, { type: 'MoveSegment', delta: -1 }],
          [b.segmentRight, { type: 'MoveSegment', delta: 1 }],
          [b.segmentFirst, { type: 'FocusFirstSegment' }],
          [b.segmentLast, { type: 'FocusLastSegment' }],
          [b.predictAndConvert, { type: 'PredictAndConvert' }],
          ...translitRules,
        ]);
        if (hit) return hit;

        if (matchesCombo(key, b.cancel, effectiveShift) || matchesCombo(key, b.backspace, effectiveShift)) {
          return { type: 'Consumed', intents: [{ type: 'Cancel' }] };
        }
        const numIdx = resolveNumberKey(key, true);
        if (numIdx >= 0) {
          return {
            type: 'Consumed',
            intents: [
              { type: 'SelectPageCandidate', page_index: numIdx },
              { type: 'CommitAll' },
            ],
          };
        }
      }

      if (state.phase === 'Composing') {
        const hit = matchTable(key, effectiveShift, [
          [b.convert, { type: 'StartConvert' }],
          [b.predictAndConvert, { type: 'PredictAndConvert' }],
          [b.commit, { type: 'CommitAll' }],
          [b.commitRaw, { type: 'CommitRaw' }],
          [b.cursorLeft, { type: 'MoveCursor', delta: -1 }],
          [b.cursorRight, { type: 'MoveCursor', delta: 1 }],
          [b.cursorHome, { type: 'CursorHome' }],
          [b.cursorEnd, { type: 'CursorEnd' }],
          [b.backspace, { type: 'Backspace' }],
          [b.del, { type: 'Delete' }],
          [b.cancel, { type: 'Cancel' }],
          ...translitRules,
        ]);
        if (hit) return hit;

        if (
          effectiveShift &&
          key.keysym === 0x0020 &&
          !key.modifiers.ctrl &&
          !key.modifiers.alt &&
          !key.modifiers.super &&
          matchesCombo(key, b.convert, false)
        ) {
          return { type: 'Consumed', intents: [{ type: 'StartConvert' }] };
        }

        const altNumIdx = resolveNumberKey(key, false);
        if (altNumIdx >= 0) {
          return {
            type: 'Consumed',
            intents: [
              { type: 'SelectPageCandidate', page_index: altNumIdx },
              { type: 'CommitAll' },
            ],
          };
        }
      }

      if (state.phase === 'Idle') {
        if (key.keysym === 0x0020 && !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.super) {
          return { type: 'Consumed', intents: [{ type: 'InsertSpace', halfwidth: !effectiveShift }] };
        }
      }

      if (!key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.super && key.utf8 && key.utf8.length > 0) {
        const code = key.utf8.codePointAt(0) ?? 0;
        if (code >= 0x21 && code !== 0x7f) {
          const ch = effectiveShift && key.utf8.length === 1 ? key.utf8.toUpperCase() : key.utf8;
          return { type: 'Consumed', intents: [{ type: 'InputChar', text: ch }] };
        }
      }

      return { type: 'PassThrough' };
    },
  };
}
