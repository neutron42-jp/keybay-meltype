# keybay-meltype

Meltype backend module for [Keybay](https://github.com/neutron42-jp/keybay-core) powered by [Meltype](https://github.com/yksr-melt/Meltype)'s NativeAOT engine (`libMeltypeNative.so`), bundled Mozc helper, and Zenzai neural kana-kanji conversion.

## Features
- Automatic English / Japanese detection without mode switching
- Retroactive re-correction (`DeleteSurroundingText`) after commit
- Live conversion + Mozc + Zenzai (`zenz-v3.2-small`) clause & candidate generation
- Full sync with `~/.local/share/Meltype/config.json` from `keybay-settings`
- Preserves existing Meltype learning data (`conversions.json`, `languages.json`, `phrases.txt`) and custom `userdict.txt` / `dictionaries/romaji.txt`

## Install Runtime & Import Module
```bash
./scripts/install-runtime.sh
keybayctl import https://github.com/neutron42-jp/keybay-meltype
```
