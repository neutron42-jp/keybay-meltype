# Keybay Meltype Module

**Meltype** backend module for [Keybay](https://github.com/neutron42-jp/keybay-core), powered by [Meltype](https://github.com/yksr-melt/Meltype)'s NativeAOT engine (`libMeltypeNative.so`), bundled Mozc helper, and Zenzai neural kana-kanji conversion.

## Features

- Automatic English / Japanese detection without manual mode switching
- Retroactive re-correction (`DeleteSurroundingText`) after commit
- Live conversion + Mozc + Zenzai (`zenz-v3.2-small`) clause & candidate generation
- Full sync with `~/.local/share/Meltype/config.json` from `keybay-settings`
- Preserves existing Meltype learning data (`conversions.json`, `languages.json`, `phrases.txt`) and custom `userdict.txt` / `dictionaries/romaji.txt`

## Install Runtime & Import Module

```bash
./scripts/install-runtime.sh
keybayctl import https://github.com/neutron42-jp/keybay-meltype.git
# or from a local clone:
keybayctl import /path/to/keybay-meltype
```

## Provided Slots

| Slot | Plugin ID | Description |
|---|---|---|
| **Keymap** | `meltype.keymap` | Keybindings supporting live conversion & EN/JP workflows (`plugins/keymap.ts`) |
| **Preedit** | `meltype.preedit` | High-speed Meltype composing & auto EN/JP preedit engine |
| **Segmenter** | `meltype.segmenter` | Meltype clause segmentation |
| **Converter** | `meltype.converter` | Mozc + Zenzai conversion, learning & re-correction |
| **Layout** | `meltype.layout` | Clean Meltype preedit, AUX hints & candidate popup (`plugins/layout.ts`) |

## Settings Split

- **Converter Slot Tab (`meltype.converter`)**: Auto EN/JP thresholds, live conversion, Mozc/Zenzai behavior, dictionaries, and input options.
- **Module Settings (`Modules` -> `Settings`)**: Learning toggles (`LearningEnabled`, `ContextualLearning`), romaji table selection (`RomajiTable`), `SnippetMark`, and runtime/file tools (check runtime, open data folder, edit `userdict.txt` / `romaji.txt`, reset learning backup).
