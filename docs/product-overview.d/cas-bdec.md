## Authoritative Sources

- Commander theme surface beyond colour: `hub-web/surface-tokens.json` is the one table of knobs (radius, border, type, density, depth, motion, icon stroke) and named parts. `hub-web/src/theme-surface.ts` and `cas-cli/src/theme/surface.rs` read it, `hub-web/scripts/generate-tokens.mjs` derives the tokens, and `hub-web/scripts/lint-surface.mjs` refuses new literals in component CSS. Inventory and guardrails: `docs/design/hub-web/agent-themes.md` section 1a.
