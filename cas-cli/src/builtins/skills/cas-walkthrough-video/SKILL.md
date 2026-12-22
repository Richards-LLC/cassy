---
name: cas-walkthrough-video
description: Use when a release, delivery or product demo needs a narrated, word-synced MP4 with locally generated speech and verified UI actions.
metadata:
  managed_by: cas
---

# Narrated walkthroughs

Start in the project that owns the demo. Follow [DESIGN.md first](../design-spec/references/design-md-first.md).
Use a disposable local workspace with original or licensed assets, fictional data and a clear opening disclosure.
The runner calls `cas deliverable brand` with the customer audience. Supply a working `DESIGN.md` with a brand mark.
The runner stops and names any font that does not load, whether its file is missing or damaged.

## Local requirements

The Linux run used Python 3.12, Node 22, Playwright 1.66 with Chromium,
FFmpeg 8 with libx264 and AAC, ffprobe and Cassy. On Apple Silicon use the CPU
setup below with native Python and Node. That path remains unverified.
Install Playwright in the project with `npm install -D playwright`
and `npx playwright install chromium`. For a separate installation set
`WALKTHROUGH_PLAYWRIGHT` to its absolute Playwright package directory and
`PLAYWRIGHT_BROWSERS_PATH` to its browser cache.

- **CPU speech** uses [Kokoro-FastAPI](https://github.com/remsky/Kokoro-FastAPI) with
  the stock af_heart voice. Follow its CPU setup and bind the speech endpoint to
  `127.0.0.1:8880`. Use its CPU container on Linux or native CPU setup on macOS.
- **Optional NVIDIA CUDA speech** uses the guarded `qwen3-tts-speak --manifest`
  batch adapter with stock ryan from [Qwen3-TTS CustomVoice](https://github.com/QwenLM/Qwen3-TTS).
  Auto mode tries it first and switches to Kokoro if absent or refused with exit 75.
  This optional command is a host tool separate from the upstream package.
  It takes a JSON array of `text`, `voice` and `out` fields and writes WAVs.
  Keep its GPU guard enabled. Use `--tts qwen` to require it.
- **CPU alignment** uses `qwen3-align` if available. Otherwise install
  `python3 -m pip install torch qwen-asr==0.0.6` in a virtual environment.
  Download [Qwen3-ForcedAligner-0.6B](https://huggingface.co/Qwen/Qwen3-ForcedAligner-0.6B)
  and set `QWEN3_ALIGNER_MODEL_DIR` to the local model directory.
- **CPU verification** needs [whisper.cpp](https://github.com/ggml-org/whisper.cpp).
  Build `whisper-cli` using its CMake instructions or install `whisper-cpp` with Homebrew.
  Put the executable on PATH or set `WHISPER_CLI`. Download
  [ggml-large-v3-turbo.bin](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-large-v3-turbo.bin)
  and set `WHISPER_MODEL` to that file.

## Render and review

Run the installed [example](example/walkthrough.json) to check the toolchain.
Choose the skills directory of your harness. Keep the output on a disk supporting hard links.
The two verification models and browser used about 4 GiB on Linux, plus the
speech engine and dependencies. The example cached about 24 MiB of WAVs and JPEGs.

```sh
SKILL="$PWD/.codex/skills/cas-walkthrough-video"
python3 "${SKILL}/scripts/render.py" "${SKILL}/example/walkthrough.json" --root . --out ./review --tts kokoro --srt
```

Copy the JSON for your own script. Each chapter starts fresh at a file relative
to the manifest or a loopback URL. For a web app set a chapter `revision` and
change it with the build or data. Write short English beats with unique IDs
and a cue word occurring once in the line. Keep both the narration and its
`say` substitutions within 160 characters. Set `pause_after` in seconds.
Use `focus` on a visible container, `scroll` to center it, or `click` with
a `result_selector` that becomes visible only after success.

Rerun with the same output directory. A changed line regenerates its own
WAV. Force a new reading with `--regen seats` or a new capture with
`--recapture seats`. The latter replays prerequisites and records again
from that beat through its chapter. Keep `.cache` for edits. Update `revision`
when assets outside the HTML change. Every export realigns the normalized narration
and checks the decoded MP4. A failed run leaves the previous movie in place.

Review `walkthrough.mp4` against `SCRIPT.md`, `audio_qc.json`, `sync-strip.png`
and `contact-sheet.jpg`. Listen for names and homographs. The optional
`--srt` writes `walkthrough.srt` separately using canonical text and final
word timings. Omitting the flag on a successful rerun removes that sidecar.
Stop only services you started. Obtain approval before sharing.
