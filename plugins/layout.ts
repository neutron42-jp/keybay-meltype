import type { HostContext, LayoutPlugin, RenderSnapshot, StateSnapshot } from '../../types/keybay';
import { buildPreeditRender, decideLayoutHint } from 'keybay/shared/layout';

export const manifest = {
  id: 'meltype.layout',
  name: 'Meltype Standard Layout',
  version: '0.1.0',
  provides: ['layout'],
  configSchema: {
    plugin_id: 'meltype.layout',
    display_name: 'Meltype Layout',
    description: 'Renders Meltype clauses, prediction/conversion lists, typedKeys hints, candidate meanings, and cursor mode indicator',
    fields: [
      {
        key: 'layout_mode',
        label: 'Candidate List Orientation',
        spec: {
          kind: 'select',
          options: [
            { value: 'vertical', label: 'Vertical (Meltype default)' },
            { value: 'horizontal', label: 'Horizontal' },
            { value: 'auto', label: 'Auto' },
          ],
          default: 'vertical',
        },
      },
      {
        key: 'preedit_mode',
        label: 'Preedit Display Target',
        spec: {
          kind: 'select',
          options: [
            { value: 'inline', label: 'Inline in Application (ClientPreedit)' },
            { value: 'popup', label: 'Input Panel Popup (Preedit)' },
          ],
          default: 'inline',
        },
      },
      {
        key: 'show_mode_popup',
        label: 'Show Mode Indicator Popup (あ / A)',
        spec: { kind: 'toggle', default: true },
      },
      {
        key: 'default_popup_ms',
        label: 'Fallback Mode Popup Duration (ms)',
        spec: { kind: 'int_range', min: 300, max: 5000, step: 100, default: 1200 },
      },
    ],
  },
};

export function apply(ctx: HostContext): LayoutPlugin {
  const layoutMode = String(ctx.config.layout_mode ?? 'vertical');
  const preeditMode = String(ctx.config.preedit_mode ?? 'inline');
  const showModePopup = ctx.config.show_mode_popup !== false;
  const fallbackMs = Math.max(300, Math.min(5000, Number(ctx.config.default_popup_ms ?? 1200)));

  return {
    render(state: StateSnapshot): RenderSnapshot {
      const preeditRender = buildPreeditRender(state);
      const hasPreedit = preeditRender !== null;

      const items = state.segment_candidates[state.active_segment] || [];
      const curIdx = state.selected_candidate[state.active_segment] ?? 0;
      const paging = state.candidate_paging;
      const numbered = state.custom_data?.meltype_numbered === true;

      let candidatesRender = null;
      if (items.length > 0) {
        const labels = items.map((_, i) => (numbered ? `${(i % 9) + 1}. ` : ''));
        candidatesRender = {
          items,
          cursor_index: paging?.unfocused ? null : curIdx,
          page_size: state.page_size || 9,
          layout_hint: decideLayoutHint(layoutMode, items),
          selection_labels: labels,
          total_count: null,
          page_offset: 0,
          has_prev: null,
          has_next: null,
        };
      }

      const auxDown =
        typeof state.custom_data?.meltype_aux_down === 'string' &&
        state.custom_data.meltype_aux_down.length > 0
          ? (state.custom_data.meltype_aux_down as string)
          : null;

      let auxUp: string | null = null;
      let auxAutoHideMs = 0;
      const nativeMs = Number(state.custom_data?.meltype_mode_popup_ms ?? 0);
      if (showModePopup && !hasPreedit && (nativeMs > 0 || state.mode_changed)) {
        auxUp = state.mode === 'Hiragana' ? 'あ' : state.mode === 'Direct' ? 'A' : 'A';
        auxAutoHideMs = nativeMs > 0 ? nativeMs : fallbackMs;
      }

      return {
        consumed: true,
        client_preedit: preeditMode === 'inline' ? preeditRender : null,
        popup_preedit: preeditMode === 'popup' ? preeditRender : null,
        aux_up: auxUp,
        aux_down: auxDown,
        aux_auto_hide_ms: auxAutoHideMs,
        candidates: candidatesRender,
        epoch: state.epoch,
      };
    },
  };
}
