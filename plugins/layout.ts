import type {
  CandidateListRender,
  HostContext,
  LayoutHint,
  LayoutPlugin,
  RenderSnapshot,
  StateSnapshot,
} from '../../types/keybay';
import {
  buildCandidateLabels,
  buildPreeditRender,
  decideLayoutHint,
  formatCandidateCounter,
  getModeLabel,
} from 'keybay/shared/layout';

export const manifest = {
  id: 'meltype.layout',
  name: 'Meltype Standard Layout',
  version: '0.1.0',
  provides: ['layout'],
  configSchema: {
    plugin_id: 'meltype.layout',
    display_name: 'Meltype Layout (Smart Prediction & Meaning Footer)',
    description:
      'Meltype UX: compact unnumbered horizontal prediction strip while typing, vertical numbered panel when converting, typed keys + meaning in AuxDown, and cursor mode badge',
    fields: [
      {
        key: 'layout_mode',
        label: 'Candidate List Orientation',
        spec: {
          kind: 'select',
          options: [
            { value: 'smart', label: 'Smart (Horizontal while typing, Vertical when converting)' },
            { value: 'vertical', label: 'Always Vertical' },
            { value: 'horizontal', label: 'Always Horizontal' },
            { value: 'auto', label: 'Auto (Content based)' },
          ],
          default: 'smart',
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
      {
        key: 'show_counter_in_converting',
        label: 'Show [N/Total] Counter in AuxUp When Converting',
        spec: { kind: 'toggle', default: false },
      },
    ],
  },
};

export function apply(ctx: HostContext): LayoutPlugin {
  const layoutMode = String(ctx.config.layout_mode ?? 'smart');
  const preeditMode = String(ctx.config.preedit_mode ?? 'inline');
  const showModePopup = ctx.config.show_mode_popup !== false;
  const fallbackMs = Math.max(300, Math.min(5000, Number(ctx.config.default_popup_ms ?? 1200)));
  const showCounter = ctx.config.show_counter_in_converting === true;

  function resolveHint(state: StateSnapshot, items: { text: string; comment?: string | null }[]): LayoutHint {
    if (layoutMode === 'smart') {
      return state.phase === 'Converting' ? 'Vertical' : 'Horizontal';
    }
    return decideLayoutHint(layoutMode, items);
  }

  return {
    render(state: StateSnapshot): RenderSnapshot {
      const preeditRender = buildPreeditRender(state, { showSegmentFallback: true });
      const hasPreedit = preeditRender !== null;

      const items = state.segment_candidates[state.active_segment] || [];
      const curIdx = state.selected_candidate[state.active_segment] ?? 0;
      const paging = state.candidate_paging;
      const pageSize = Math.max(1, Math.min(9, state.page_size || 9));

      let candidatesRender: CandidateListRender | null = null;
      if (items.length > 0) {
        candidatesRender = {
          items,
          cursor_index: paging?.unfocused ? null : curIdx,
          page_size: pageSize,
          layout_hint: resolveHint(state, items),
          selection_labels: buildCandidateLabels(items.length, pageSize, 'backend', state, true),
          total_count: paging?.total_count ?? null,
          page_offset: paging?.page_offset ?? 0,
          has_prev: paging?.has_prev ?? null,
          has_next: paging?.has_next ?? null,
        };
      }

      const keyHint =
        state.typed_keys ||
        (state.phase === 'Composing' ? state.segments[state.active_segment]?.reading : undefined) ||
        undefined;
      const downParts = [keyHint, state.prompt_hint, state.candidate_meaning].filter(
        (v): v is string => typeof v === 'string' && v.length > 0,
      );
      const auxDown = downParts.length > 0 ? downParts.join('　') : null;

      let auxUp: string | null = null;
      let auxAutoHideMs = 0;
      const nativeMs = state.mode_popup_ms ?? 0;
      if (showCounter && state.phase === 'Converting') {
        const counter = formatCandidateCounter(state);
        if (counter) auxUp = `[${counter}]`;
      } else if (showModePopup && !hasPreedit && (nativeMs > 0 || state.mode_changed)) {
        auxUp = getModeLabel(state.mode);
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
