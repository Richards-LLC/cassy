## Authoritative Sources

- Commander component skins: a part in `hub-web/surface-tokens.json` may carry `skin` (colours, a gradient or pattern fill, `data:` sprites in named slots, named motion moments). The same table (`skin`, and each part's `moments`) is read by `cas-cli/src/theme/skin.rs` (checks, readability, vocabulary) and `hub-web/src/theme-skin.ts` (`parseSkin`, `skinRules`); `theme-surface.ts` applies it per part, and `scheme.ts` holds the device's Calm switch. Inventory and rails: `docs/design/hub-web/agent-themes.md` section 1b; demo theme: `hub-web/fixtures/skin-demo-spec.json`.
