# Provider reference and boundaries

Research basis: a provider survey compiled 2026-08-29. Verify live provider
documentation before adding an integration; model names, limits, and pricing
change without notice.

## Wired, default: Google Nano Banana

The helper calls Google AI Studio's Gemini image endpoint, with the key
read from `GEMINI_API_KEY`. Nano Banana does not expose a
first-class transparent-background flag; request isolation positively and
verify alpha after decoding. All generated images carry Google's SynthID
watermark. Imagen is retired as of 2026-08-17 and is not a valid fallback.

## Wired, explicit: GPT Image 2 through the Home Gateway

`--provider gateway` sends one `gpt-image-2` request to the Home Gateway. It
never falls back to another provider or to OpenAI directly.

- **Setup:** `endpoint` and `key_file` under `[factory.gateway]` in
  `~/.cas/config.toml`. A project's own gateway settings are ignored, so a
  repository cannot redirect the key. The endpoint must be loopback or tailnet,
  and the key file must be private (`chmod 600`).
- **Tier:** `draft` asks for low quality, `final` for high.
- **Size:** `--aspect` alone means 1K; `--size` needs `--aspect`. The helper
  sends exact pixels, for example `16:9` at 2K is 2560x1440. With neither, the
  model chooses.
- **Real size:** the gateway can return another size (a square request has come
  back 1536x1024). The helper keeps the image, warns, and prints `requested=`
  and `dimensions=`. Trust `dimensions=`, then crop or regenerate.
- **References:** each `--reference` (PNG, JPEG or WebP) goes to the gateway's
  image edit route. GIF is refused.
- **Output:** PNG. The helper has no transparency option.

## Explicitly unwired providers

| Provider | Key it would use | Strength | Why unwired |
|---|---|---|---|
| Recraft V4 / V4.1 | `RECRAFT_API_TOKEN` | production SVG/vector, saved styles, vectorization | no new paid services in scope |
| OpenAI `gpt-image-2`, direct | `OPENAI_API_KEY` | transparency, OG sizes | needs organization verification; no new paid services |
| Ideogram 3.0 | `IDEOGRAM_API_KEY` | exact typography in logos | no new paid services |
| Black Forest Labs FLUX.2 | `BFL_API_KEY` | hex-color control, multi-reference edits | async polling API; no new paid services |
| FLUX.2 klein (local weights) | none | free local path | needs ~13GB VRAM and local setup |

Midjourney has no official public API and Stability has pivoted away from a
competitive image API; neither is a valid integration target.
