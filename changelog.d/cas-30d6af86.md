### Added — Skills

- **Generate images with GPT Image 2 through the Home Gateway** — `cas-image-generate` accepts `--provider gateway`, with reference images, aspect and size. It needs no Gemini key or ChatGPT login, and it reports the image's real dimensions. Nano Banana stays the default.

### Fixed — Skills

- **Web image recipe matches its own markup** — Was: the recipe wrote one `hero.webp` while the example listed three files it never made. Now: it writes each listed width from the real source size, never upscales, and the example keeps the intrinsic size and a checked crop.
