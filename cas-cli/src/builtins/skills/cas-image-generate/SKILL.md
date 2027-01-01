---
name: cas-image-generate
description: Use when a project needs a hero, background, logo, icon, OG card, illustration, or report art matching its design system; flat or geometric assets become agent-authored SVG, photographic or painterly work goes to Nano Banana or GPT Image 2.
metadata:
  managed_by: cas
---

# Style-aware image generation

Use this skill when an image should belong to an existing product, site, or
report rather than look like an unrelated stock asset. It covers logos, icon sets,
heroes, backgrounds, textures, OG/social cards, report art, illustrations,
and favicons. Read the relevant
references before generating; keep the style decision reusable and inspect the
result at its intended size.

## Local-only projects

When `llm.local_only` is on, use an image tool from
`llm.local.image_mcp_servers` through Cassy's MCP proxy. Check the destination
against `llm.local.image_hosts` before sending a prompt or reference. If the
project has no approved route, report the missing setting. Skip the external
providers and helper script below.

## Workflow

1. Resolve the target project's `DESIGN.md` ([DESIGN.md first](../design-spec/references/design-md-first.md)), then
   harvest its design context using [style-harvest.md](references/style-harvest.md). Produce a concrete style
   token block before writing the final prompt; reuse that style token block in
   every request.
2. Choose the asset row and preset in
   [asset-playbook.md](references/asset-playbook.md). Put the token block in
   every prompt; reference approved assets when consistency matters.
3. Start with NB2 for a draft. Switch to NB Pro for the approved final or any
   composition where exact copy matters. State what must remain unchanged when
   editing a reference.

   ```bash
   scripts/generate-image.sh --prompt "$prompt" --output assets/generated/hero/launch-v1.png \
     --aspect 16:9 --size 2K --reference approved.png
   ```

   Nano Banana is the default. Add `--provider gateway` only when GPT Image 2
   is chosen; it uses the Home Gateway, with no Gemini key or ChatGPT login.
   `--tier draft|final` works for both. Setup, limits and real output sizes are
   in [providers.md](references/providers.md).
4. Store the result using the naming and format rules in
   [output-checklist.md](references/output-checklist.md), then complete its
   review checklist. Record model, tier, prompt, references, and any seed or
   style identifier in the project's asset note.

Choose the asset medium before generating. For geometric, flat,
limited-palette icons, marks, dividers, patterns, and favicons, write
agent-authored SVG directly; the standards, worked examples, and routing table
are in [svg-web-assets.md](references/svg-web-assets.md). Use a raster provider for
photographic, painterly, or complex illustration work. For an organic mark such
as a ribbon-C, generate an approved raster first and follow the raster-to-vector bridge
in that reference when a vector deliverable is required. If no local
vectorizer is installed, follow its manual vectorization fallback. Both providers
produce raster output, not editable SVG, so do not promise production
SVG paths or perfect small-size legibility from a generated raster.
