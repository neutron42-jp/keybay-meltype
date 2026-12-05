import type { HostContext, LayoutPlugin, RenderSnapshot, StateSnapshot } from '../../types/keybay';
import { renderStandardLayout } from 'keybay/shared/layout';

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
      return renderStandardLayout(state, {
        layoutMode,
        preeditMode,
        labelStyle: 'backend',
        showAuxUp: false,
        showAuxDown: true,
        showModePopup,
        fallbackPopupMs: fallbackMs,
        showSegmentFallback: true,
        pagedHeader: false,
      });
    },
  };
}
