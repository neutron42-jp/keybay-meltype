import type { HostContext, KeymapAction, KeymapPlugin, RawKeyEvent, StateSnapshot } from '../../types/keybay';
import {
  createModifierTracker,
  matchesCombo,
  parseComboList,
} from 'keybay/shared/keymap';

export const manifest = {
  id: 'meltype.keymap',
  name: 'Meltype Native Keymap (Passthrough to ImeHost)',
  version: '0.1.0',
  provides: ['keymap'],
  configSchema: {
    plugin_id: 'meltype.keymap',
    display_name: 'Meltype Keymap',
    description: 'Forwards raw keys to Meltype so automatic EN/JP detection, Alt-tap switching, Esc step-back, and custom bindings follow Meltype settings',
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
          ],
          default: 'none',
        },
      },
      {
        key: 'shift_tap_max_ms',
        label: 'Shift Tap Window (ms)',
        spec: { kind: 'int_range', min: 80, max: 600, step: 10, default: 250 },
      },
      {
        key: 'ime_on',
        label: 'Wake from Keybay Direct (IME On)',
        spec: { kind: 'keybind', default: 'Henkan, Hiragana, Zenkaku_Hankaku, Ctrl+Space' },
      },
      {
        key: 'ime_off',
        label: 'Force Keybay Direct Override (Optional)',
        description: 'Leave empty to let Meltype handle EN/JP switching internally without disabling Meltype',
        spec: { kind: 'keybind', default: '' },
      },
    ],
  },
};

export function apply(ctx: HostContext): KeymapPlugin {
  const cfg = ctx.config;
  const tracker = createModifierTracker(
    String(cfg.shift_tap_action ?? 'none'),
    Number(cfg.shift_tap_max_ms ?? 250),
    false,
  );
  ctx.effect(() => tracker.reset());

  const imeOn = parseComboList(cfg.ime_on ?? 'Henkan, Hiragana, Zenkaku_Hankaku, Ctrl+Space');
  const imeOff = parseComboList(cfg.ime_off ?? '');

  return {
    handleKey(key: RawKeyEvent, state: StateSnapshot): KeymapAction {
      if (state.mode === 'Direct') {
        const pre = tracker.process(key, imeOn, [], []);
        if (pre.action) return pre.action;
        if (!key.isRelease && matchesCombo(key, imeOn, key.modifiers.shift)) {
          return { type: 'Consumed', intents: [{ type: 'ImeOn' }] };
        }
        return { type: 'PassThrough' };
      }

      if (!key.isRelease && state.phase === 'Idle' && matchesCombo(key, imeOff, key.modifiers.shift)) {
        return { type: 'Consumed', intents: [{ type: 'ImeOff' }] };
      }

      return {
        type: 'Consumed',
        intents: [{ type: 'RawKey', key }],
      };
    },
  };
}
