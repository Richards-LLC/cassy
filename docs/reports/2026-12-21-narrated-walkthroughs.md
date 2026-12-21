# Narrated walkthroughs on macOS and Linux: setting up, running and verifying the runner

Date: 2026-12-21. System explainer for developers who already use Cassy.
Runner status on this date: unreleased working tree under review. Nothing here assumes it has shipped.

## Takeaway

One command turns a scene manifest into an audited, narrated MP4 on your own machine. It is proven end to end on one Linux x86_64 host and has not been run on macOS.

- **Verified.** On a Linux x86_64 workstation the runner rendered the Harborview sample with the CPU voice in under a minute from an empty cache, with and without that host's private wrapper commands. It passed its own audit, and it stopped without exporting when a click's promised result was withheld.
- **Not verified.** No macOS render exists. Cassy ships an Apple Silicon binary, but the runner also needs a speech endpoint, an aligner model, whisper.cpp, FFmpeg and Playwright that Cassy does not install.
- **Still yours.** The runner proves that the promised panel appeared and that the voice said the scripted words. It does not check that the number on screen is the number in the script.

## The pipeline, following one cue

Figure 1 follows the cue word `first` from the sample manifest through the six stages. Values are from the reference run in section 13.

| Stage | Tool | What the cue is here | Passes on |
| --- | --- | --- | --- |
| 1. Validate | `render.py` | `"cue_word": "first"`, found once in its line | the beat plan |
| 2. Speak | Kokoro, or Qwen on a free NVIDIA GPU | `first-6505f950….wav`, cached by voice and text | four beat WAVs |
| 3. Mix and align | FFmpeg `loudnorm`, Qwen3 forced aligner | the word starts at 9.120 s, so frame 274 | `narration.wav` and a cue frame per beat |
| 4. Capture | `capture.cjs`, Playwright, headless Chromium | at frame 274: click `#first`, then wait for `#early #availability` | 50 timed JPEG packets |
| 5. Assemble | hard links, FFmpeg `libx264` and AAC | frames 262 to 389 of 749 | `walkthrough.mp4` |
| 6. Audit | ffprobe, FFmpeg, whisper.cpp | tile 2 of `sync-strip.png` is frame 274 | the review files, or a stop |

Any stage can stop the run. A stop prints `Walkthrough stopped: <reason>` and exits non-zero. The files in the output directory are replaced only after the audit passes.

## 1. Choose a host

The comparison covers creating a walkthrough only. "Verified" means observed on the host described in the first column on 2026-12-21. "Not run" means nobody has executed that step on that platform. No minimum CPU, memory or disk figure has been established for either platform. The observed figures below are what one working host had, not a floor.

| Requirement | Linux x86_64: verified on one host | macOS Apple Silicon: not run |
| --- | --- | --- |
| Cassy binary, for `cas deliverable brand` | Release binary. `cas 5.13.0` here. | Release binary exists for Apple Silicon. Intel Macs have no release asset and build from source (`README.md`, Installation). |
| Python | 3.14.4 ran it with the host's `qwen3-align` command, standard library only. 3.12.13 with `torch` 2.6.0 and `qwen-asr` 0.0.6 ran it without that command. | Not run. The skill file says native Python with `torch` and `qwen-asr==0.0.6`. |
| Node, Playwright, Chromium | Node 22.22.1, Playwright 1.66.1 and its Chromium, resolved from the project or from `WALKTHROUGH_PLAYWRIGHT`. | Not run. The skill file says native Node with the same packages. |
| FFmpeg and ffprobe | 8.0.1 with `libx264` and the native `aac` encoder. | Not run. Needs a build with `libx264`. |
| CPU voice | Kokoro-82M v1.0, voice `af_heart`, served by the Kokoro-FastAPI CPU container v0.10.0 on `127.0.0.1:8880`. | Not run. The skill file points to Kokoro-FastAPI's native CPU setup on macOS. Upstream also publishes the CPU container for `linux/arm64`. The address is fixed in the runner. |
| GPU voice, optional | `qwen3-tts-speak`, Qwen3-TTS 1.7B CustomVoice, voice `ryan`, NVIDIA CUDA. This host's wrapper refuses with exit 75 below 7,936 MiB of free VRAM. Under `--tts auto` the runner then switches to Kokoro. | No path. The adapter is a CUDA host tool. Use `--tts kokoro`. |
| Word aligner | Qwen3-ForcedAligner-0.6B on CPU. Ran both ways: through the host's `qwen3-align` command, and through the `qwen_asr` import with `QWEN3_ALIGNER_MODEL_DIR`. | Not run. The `qwen_asr` import is the path. |
| Transcript check | whisper.cpp 1.9.6 `whisper-cli` with `ggml-large-v3-turbo.bin`, forced to CPU. | Not run. Homebrew publishes whisper.cpp 1.9.6 bottles for Apple Silicon. The model file is a separate download. |
| Hardware observed | Intel Core i9-13900K (32 threads), 62 GiB RAM, RTX 4080 16 GB. Ubuntu 26.04.1. The CPU-voice run requests no GPU. | None. |
| Minimums | Not established. | Not established. |

### What Cassy installs and what you provide

Cassy installs the skill directory (`SKILL.md`, `scripts/render.py`, `scripts/capture.cjs`, `example/`) and the `cas` binary. Everything else is a local tool the runner finds by name, address or environment variable:

| The runner uses | How it finds it | Needed when |
| --- | --- | --- |
| `cas deliverable brand` | `cas` on `PATH` | always |
| `node` with the `playwright` package and Chromium | `WALKTHROUGH_PLAYWRIGHT`, else `playwright` resolved from `--root` | always |
| `ffmpeg`, `ffprobe` | `PATH` | always |
| Kokoro speech endpoint | `http://127.0.0.1:8880/v1/audio/speech`, fixed | `--tts kokoro`, or `auto` after Qwen is absent or exits 75 |
| `qwen3-tts-speak --manifest` | `PATH` | `--tts qwen`, or first choice under `auto` |
| `qwen3-align`, else Python `torch` and `qwen_asr` | `PATH`, else `QWEN3_ALIGNER_MODEL_DIR` | always |
| `whisper-cli` and the large-v3-turbo model | `WHISPER_CLI` or `PATH`, and `WHISPER_MODEL` | always |

`qwen3-tts-speak` and `qwen3-align` are host-provided wrappers on the verified machine. No package installs commands with those names, and neither is required. With both off `PATH`, `--tts auto` printed `Qwen unavailable, using local Kokoro`, the aligner ran through `qwen_asr`, and the render passed.

### Disk observed on the verified host

These are sizes on one machine, not requirements.

| Item | Size on disk |
| --- | ---: |
| Kokoro-FastAPI CPU container image v0.10.0 | 4.87 GB |
| Qwen3-ForcedAligner-0.6B model directory | 1.8 GB |
| Python environment behind `qwen3-align` | 5.8 GB |
| `ggml-large-v3-turbo.bin` | 1.62 GB |
| whisper.cpp 1.9.6 build | 516 MB |
| Playwright browser cache | 722 MB |
| Optional: Qwen3-TTS CustomVoice weights | 4.3 GB |
| Optional: Python environment behind `qwen3-tts-speak` | 6.3 GB |
| `.cache` after the Harborview sample (25-second video) | 23 MB |

The skill file summarizes the same host as about 4 GiB for the aligner model, the Whisper model and the browser, plus the speech engine and Python dependencies.

Every model, image and browser above is a one-time download during setup. The runner itself downloads nothing. Its own code opens one network connection, the loopback POST to Kokoro, and the capture browser aborts every request that is not `file:` or loopback. What the third-party tools do on first start was not audited.

## 2. Set up and check readiness

### Set up what is missing

The steps come from the skill file and from how the verified host is configured. That host already had every tool installed, so the install commands were not rerun for this report. The preflight and the sample render after them were.

| Dependency | Linux x86_64 | macOS Apple Silicon: not run |
| --- | --- | --- |
| Playwright and Chromium | In the project: `npm install -D playwright`, then `npx playwright install chromium`. The verified host instead points `WALKTHROUGH_PLAYWRIGHT` and `PLAYWRIGHT_BROWSERS_PATH` at an existing install. | Same commands. |
| CPU voice | The Kokoro-FastAPI CPU container, published on loopback only. The command below is the one the verified host's service runs. | The skill file says to follow Kokoro-FastAPI's native CPU setup and bind it to `127.0.0.1:8880`. |
| Word aligner | In a virtual environment: `python3 -m pip install torch qwen-asr==0.0.6`. Download the Qwen3-ForcedAligner-0.6B model directory and set `QWEN3_ALIGNER_MODEL_DIR` to it. Start `render.py` with that environment's Python, because the runner imports the aligner in its own process. | Same steps. |
| Transcript check | Build `whisper-cli` from whisper.cpp with its CMake instructions. Download `ggml-large-v3-turbo.bin`. | `brew install whisper-cpp`, per the skill file. Homebrew now lists the formula as `whisper.cpp` and keeps `whisper-cpp` as an old name. Same model file. |
| FFmpeg and ffprobe | Any build whose encoder list has `libx264` and `aac`. The preflight checks it. | Same check. |
| GPU voice, optional | Not packaged. A host command named `qwen3-tts-speak` that takes `--manifest FILE`, reads a JSON array of `text`, `voice` and `out`, writes the WAVs, and exits 75 to refuse. | None. |

```sh
docker run --rm --init --name kokoro-tts \
  --publish 127.0.0.1:8880:8880 \
  -e HOST=0.0.0.0 -e PORT=8880 -e USE_GPU=false -e DEVICE=cpu \
  ghcr.io/remsky/kokoro-fastapi-cpu:v0.10.0
```

Upstream sources named by the skill file: [Kokoro-FastAPI](https://github.com/remsky/Kokoro-FastAPI), [Qwen3-ForcedAligner-0.6B](https://huggingface.co/Qwen/Qwen3-ForcedAligner-0.6B), [whisper.cpp](https://github.com/ggml-org/whisper.cpp), [ggml-large-v3-turbo.bin](https://huggingface.co/ggerganov/whisper.cpp/blob/main/ggml-large-v3-turbo.bin).

### Check each dependency

Set the variables once. Replace each `/path/to` with your own location.

```sh
export SKILL="$PWD/.codex/skills/cas-walkthrough-video"   # or .claude/skills/… for your harness
export WHISPER_CLI=/path/to/whisper.cpp/build/bin/whisper-cli   # omit when whisper-cli is on PATH
export WHISPER_MODEL=/path/to/ggml-large-v3-turbo.bin
# Only when Playwright is not a dependency of the project in --root:
export WALKTHROUGH_PLAYWRIGHT=/path/to/node_modules/playwright
export PLAYWRIGHT_BROWSERS_PATH=/path/to/playwright-browsers
# Only without a qwen3-align command; python3 must then import torch and qwen_asr:
export QWEN3_ALIGNER_MODEL_DIR=/path/to/Qwen3-ForcedAligner-0.6B
```

The preflight checks each dependency the way the runner uses it. It ran clean on the verified host. It has not been run on macOS.

```sh
python3 --version && node --version
ffmpeg -hide_banner -encoders | grep -E ' (libx264|aac) '
ffprobe -version | head -n 1
cas deliverable brand --root . --audience customer --json | grep -E '"(path|revision)"'
(cd "$SKILL/scripts" && node -e "require(process.env.WALKTHROUGH_PLAYWRIGHT || 'playwright').chromium.launch({headless: true}).then(b => b.close())") && echo chromium ok
curl -fsS -X POST http://127.0.0.1:8880/v1/audio/speech -H 'Content-Type: application/json' \
  -d '{"model":"kokoro","voice":"af_heart","input":"Ready.","response_format":"wav"}' \
  -o "${TMPDIR:-/tmp}/kokoro-ready.wav" && echo kokoro ok
command -v qwen3-align || python3 -c "import os, torch, qwen_asr; os.environ['QWEN3_ALIGNER_MODEL_DIR']"
"${WHISPER_CLI:-whisper-cli}" --help >/dev/null 2>&1 && test -f "$WHISPER_MODEL" && echo whisper ok
command -v qwen3-tts-speak || echo "no GPU voice: use --tts kokoro"
```

The real readiness check is the sample render in the next section. It exercises every dependency in under a minute on the verified host. `WHISPER_MODEL` is read only at the audit, so an unset variable costs a full render before it fails. The preflight catches it first.

## 3. Run the sample in an existing project

Run from the project root. `--root` is the project whose `DESIGN.md` brands the title card, the closing card and the chapter pill. The brand must include a brand mark, and the bundled default brand is refused.

```sh
python3 "$SKILL/scripts/render.py" "$SKILL/example/walkthrough.json" \
  --root . --out ./review --tts kokoro --srt
```

Observed output on the verified host:

```text
kokoro: aligning normalized speech
Encoding 749 frames
Verified …/review/walkthrough.mp4 (617309 bytes, -16.15 LUFS, 98.3% words)
```

The output directory then holds:

```text
review/
  walkthrough.mp4      1280×800, 30 fps, H.264 yuv420p, AAC 48 kHz stereo, fast start
  walkthrough.srt      only with --srt
  SCRIPT.md            each beat: time span, cue word, cue time, cue frame, narration
  audio_qc.json        audit result, aligned words, Whisper transcript, per-beat plan
  sync-strip.png       one tile per beat, taken at the cue frame
  contact-sheet.jpg    twelve evenly spaced frames
  .cache/              beat WAVs and captured scenes, reused by later runs
```

Options:

| Option | Effect |
| --- | --- |
| `--tts auto` (default) | Try `qwen3-tts-speak`. If it is absent or exits 75, speak every beat with Kokoro instead. One video never mixes voices. |
| `--tts kokoro`, `--tts qwen` | Use that voice or fail. |
| `--regen ID` | Speak that beat again even though its text is unchanged. |
| `--recapture ID` | Record again from that beat to the end of its chapter. |
| `--srt` | Write `walkthrough.srt`. Without it, an existing `walkthrough.srt` is removed. |

Measured on the verified host with the CPU voice: 28.6 s, 46.9 s and 58.1 s from an empty cache in three runs on a shared workstation, with a load average near 14 during the 46.9 s run. An unchanged rerun was about 6 s faster both times it was measured, because alignment, encode and audit always run. The largest process in the run peaked at 5.9 GiB resident. The sample video is 24.97 s long and 0.59 MiB.

## 4. The manifest

This is the complete Harborview sample. The page it films, `ferries.html`, sits beside it. Harborview is fictional and its data is illustrative.

```json
{
  "project": "Harborview",
  "title": "Find a quieter crossing",
  "outro": "Room for the whole group",
  "disclosure": "Demo workspace  /  Illustrative data",
  "say": { "Harborview": "Harbor View" },
  "chapters": [
    {
      "chapter_pill": "Morning departures",
      "url": "ferries.html",
      "beats": [
        {
          "id": "board",
          "narration": "This sample board shows three boats leaving Harborview. The bars compare bookings for each crossing.",
          "cue_word": "bars",
          "action": "focus",
          "target_selector": "#board",
          "pause_after": 0.3
        },
        {
          "id": "first",
          "narration": "Open the first sailing to check how many seats are left on the early boat.",
          "cue_word": "first",
          "action": "click",
          "target_selector": "#first",
          "result_selector": "#early #availability"
        }
      ]
    },
    {
      "chapter_pill": "Compare sailings",
      "url": "ferries.html?trip=early",
      "beats": [
        {
          "id": "compare",
          "narration": "The early boat is almost full. Choose the later sailing to compare the same route.",
          "cue_word": "later",
          "action": "click",
          "target_selector": "#later",
          "result_selector": "#late"
        },
        {
          "id": "seats",
          "narration": "Now forty seats are free. That gives the whole group room to travel together.",
          "cue_word": "forty",
          "action": "focus",
          "target_selector": "#availability"
        }
      ]
    }
  ]
}
```

Rules the runner enforces before it speaks a word:

- **`project`, `title`, `outro`** are required. `title` and `outro` are the two card headlines. `disclosure` is the card footer. A card that overflows 1280×800 stops the run.
- **`say`** maps a written word to its spoken form, whole words only. Only the voice hears it. `SCRIPT.md` and the subtitles keep the written form.
- **`chapters[].url`** is a file path relative to the manifest, or an `http(s)` URL on `localhost`, `127.0.0.1` or `::1`. A loopback URL also needs `revision`, a string you change with the build or the data. Any other host is refused.
- **Each chapter opens a fresh page.** Nothing carries over from the previous chapter except the pointer position, so a chapter's URL must reach its starting state by itself.
- **`beats[].id`** is unique, letters, digits, `_` and `-`.
- **`narration`** is one line of 1 to 160 characters, before and after `say` substitution.
- **`cue_word`** must occur exactly once in its line. Case is ignored.
- **`action`** is `focus`, `scroll` or `click`. There is no typing and no login step.
- **`click` requires `result_selector`**, something that is not visible before the click and is visible after it.
- **`pause_after`** is 0 to 1.5 seconds of silence after the line. The default is 0.25.

When you adapt it:

- Scope the result to the state you promised. `#early #availability` passes only for the 08:00 sailing. `#availability` alone would pass for any sailing.
- Leave the bottom-left corner clear. A target under the chapter pill fails as covered.
- Put the cue word early in a click line. At least 0.7 seconds of the beat must remain after it.
- Serve every asset locally. Fonts, scripts and images from another host are aborted during capture.

## 5. Follow one cue through the pipeline

Beat `first`, from the reference run. Times are seconds on the final soundtrack.

| When | Stage | What happens to `first` |
| --- | --- | --- |
| before speech | Validate | The line has 15 words and `first` occurs once. The action is `click`, so `result_selector` is required and present. |
| before speech | Speak | The line is sent to Kokoro and stored as `first-6505f950….wav`. The file name is the SHA-256 of voice and spoken text. |
| 8.733 to 13.000 | Mix | The beat is placed on the 30 fps grid as frames 262 to 389, after 75 intro frames and the `board` beat. The whole track is normalized to −16 LUFS in two passes. |
| 9.120 | Align | The forced aligner reads the normalized track once and returns `first` from 9.12 to 9.44. The runner checks the aligned word sequence against the script, then rounds 9.12 × 30 to frame 274. |
| −0.4 to 0 | Capture | On a fresh page for chapter 1, the pointer glides to the right of `#first`. The button is checked: fully inside the viewport with a 16 px margin, not under the pill or pointer, hit-tested at 81 points. It measured 186×47 at (970, 367). |
| 0 | Capture | The cue frame is taken, then `#first` is clicked. |
| after click | Capture | `#early #availability` was not visible before the click and becomes visible within the 8-second limit. It is scrolled to the centre and framed by the same check: 330×225 at (124, 395). |
| +0.1 to +0.5 | Capture | The result page, with the click ripple over it, is placed from 0.1 s after the cue: three frames. Page-load time is dropped, so the verified result reaches the screen at that offset however long the page took. |
| frames 262 to 389 | Assemble | Each of the beat's 128 frames is a hard link to the latest of its 50 packets at or before that frame's offset from frame 274. |
| after encode | Audit | Tile 2 of `sync-strip.png` is frame 274 of the decoded MP4: the pointer on `View sailing` for 08:00, at the word "first". |

The capture never looks at the clock of the narration. It records packets relative to its own cue, and the assembler places them on the narration's frame grid. That is why a wording change does not need a new capture.

Figure 2 is the runner's own `sync-strip.png` for the reference run: frames 180, 274, 468 and 554.

## 6. What a click proves, and what it does not

For each `click` beat the capture stage stops the run unless all of these hold:

1. The target is visible, inside the safe viewport and unobstructed when the cue arrives, and has not moved during the pointer glide.
2. The result was not visible before the click. Otherwise: `promised result already visible`.
3. The result becomes visible within 8 seconds of the click. Otherwise: `missing click result <selector>`.
4. The result is inside the safe viewport and unobstructed after being scrolled to the centre.
5. The page raised no uncaught error and returned no HTTP 5xx, and its text does not contain `Reconnecting`, `Service Unavailable` or `Bad Gateway`.

Observed: with the `compare` beat's result changed to `#sold-out`, which never appears, the run printed `compare: missing click result #sold-out. locator.waitFor: Timeout 8000ms exceeded.`, then `No new video was exported. Any existing MP4 is from a previous run.`, and exited 1. The previous `walkthrough.mp4` was byte-for-byte unchanged. It is still in the directory after a failed run, so trust the exit status, not the presence of a file.

Three different things are checked by three different parties. In beat `seats` the voice says "Now forty seats are free":

| Question | Who answers it | Evidence in the reference run |
| --- | --- | --- |
| Did the promised panel appear? | The capture stage | `#late` became visible after the click in `compare`, then `#availability` was framed at the cue in `seats`. |
| Did the voice say the scripted words? | The audit, with Whisper | 98.3% word similarity. Whisper wrote "40" for "forty" and "harbor view" for "Harborview". |
| Does the panel show forty? | Only a reviewer | Tile 4 of `sync-strip.png` shows `40` on the 09:30 sailing. The runner never reads that number. |

If the demo data changed to 38 free seats, the render would still pass every automatic check. Compare each `sync-strip.png` tile with its line in `SCRIPT.md` before you approve a video.

## 7. Edit one line, recapture one scene

Run again with the same `--out`. The cache decides what is redone.

- **Speech** is cached per beat under the SHA-256 of voice and spoken text. A changed line gets a new file. Nothing else is spoken again.
- **Scenes** are cached per beat under a running hash: the capture script, the resolved brand CSS, the page file's bytes or the chapter's `revision`, the chapter URL and pill, the pointer's starting position, then each beat's id, action and selectors in order. A change at one beat invalidates that beat and every later beat in the same chapter. Other chapters stay cached.
- **Reused scenes are still replayed.** When a later beat in a chapter must be recorded again, the earlier beats are performed without recording and must land exactly where they did before. Otherwise: `prerequisite changed, recapture from this beat`.
- **Alignment, assembly, encode and audit always run in full.** There is no partial audit.

Observed on the Harborview sample, in this order on one output directory:

| Run | board | first | compare | seats | Result |
| --- | --- | --- | --- | --- | --- |
| Empty cache | speak, record | speak, record | speak, record | speak, record | 749 frames |
| Unchanged rerun | reuse | reuse | reuse | reuse | byte-identical MP4 |
| `--regen first` | reuse | speak | reuse | reuse | 749 frames, new audio for one beat |
| Edit `compare`: "almost full" to "nearly full" | reuse | reuse | speak | reuse | 751 frames, `seats` cue moves from frame 554 to 557 |
| `--recapture compare` | reuse | reuse | record | record | 751 frames |

After the wording edit, no scene was recorded again. The `seats` scene moved three frames later because its cue word did.

Two things to know:

- Old WAVs stay in `.cache` after a wording change. Delete `.cache` to start clean.
- A capture that fails deletes the cached scenes it was about to redo. The next successful run records them again.

## 8. Subtitles

`--srt` writes `walkthrough.srt` beside the video. Each beat is one entry. The text is the manifest's `narration`, not the `say` form, so the subtitle reads "Harborview" while the voice says "Harbor View". Each entry starts at its first word and ends at its last word on the final normalized soundtrack. The video carries no burned-in captions.

From the reference run:

```text
1
00:00:02,560 --> 00:00:08,080
This sample board shows three boats leaving Harborview. The bars compare bookings for each crossing.

2
00:00:08,800 --> 00:00:12,400
Open the first sailing to check how many seats are left on the early boat.
```

After the wording edit in section 7, entry 3 read "The early boat is nearly full…" and ran 13.040 to 17.680. Entry 4 moved to 18.320.

## 9. The audit and the review files

The audit runs on the encoded MP4, not on intermediate files. Any miss stops the run before the review files are written.

| Check | Must be | Reference run |
| --- | --- | --- |
| Video stream | H.264, yuv420p, 1280×800, 30 fps, frame count equal to the timeline | 749 frames |
| Audio stream | AAC, 2 channels, 48 kHz | as required |
| Audio and video length | within one frame (0.033 s) | 0.001 s apart |
| File size | at most 15.5 MiB | 0.59 MiB |
| Fast start | `moov` box before `mdat` | yes |
| Loudness of decoded audio | −16 LUFS ± 0.5 | −16.15 LUFS |
| Silence between intro and outro | no gap over 1.5 s at −38 dB | none |
| Whisper large-v3-turbo transcript of everything before the outro, CPU | at least 95% word similarity to the narration or its spoken form | 98.3% |

Reading the files:

- **`SCRIPT.md`** has one block per beat: `**first** · 00:00:08,733 – 00:00:13,000 · first at 9.120 s · frame 274`, then the line.
- **`sync-strip.png`** has one 640-pixel tile per beat, two per row, in beat order. Each is the decoded frame at the cue.
- **`contact-sheet.jpg`** has twelve evenly spaced frames, three per row, including both cards.
- **`audio_qc.json`** holds the audit values above, the `DESIGN.md` revision used, the voice, every aligned word with start and end, the Whisper transcript, and for each beat its frames, cue, `speech_reused`, `scene.reused` and the measured bounds of target and result.

Whisper is not exact. Correct audio scored 96.7% to 98.3% across the runs for this report: it writes "40" for "forty", sometimes "3" for "three", and "harbor view" for "Harborview". The 95% bar tolerates that. It also tolerates one wrong word in a short script, so listen to names and numbers.

## 10. When a run stops

Every stop exits non-zero and prints `Walkthrough stopped: <reason>`, then `No new video was exported. Any existing MP4 is from a previous run.` Capture errors print their own line first, and the `Walkthrough stopped` line then only names the failed `node` command.

Four of these stops were reproduced for this report: a repeated cue word, a missing click result, a project without `DESIGN.md` and an unset `WHISPER_MODEL`. The runner's author reproduced an over-long line, a click without a result, a covered target and an off-screen result. The other rows are read from the code.

| Message | Stage | Cause | Fix |
| --- | --- | --- | --- |
| `<id>: give one unique cue word` | Validate | The cue word is missing from the line or occurs more than once. | Choose a word that appears once. |
| `<id>: narration and spoken line must each be 1–160 characters` | Validate | The line, or the line after `say`, is too long, empty or contains a newline. | Split the beat. |
| `<id>: click requires result_selector` | Validate | A click names nothing to wait for. | Add the element that the click reveals. |
| `use a loopback URL with a build/data revision` | Validate | The chapter URL is not on this machine, or has no `revision`. | Serve the build locally and set `revision`. |
| `Command '('cas', 'deliverable', 'brand', …)' returned non-zero exit status 1` | Brand | The project in `--root` has no `DESIGN.md` of its own. | Add one. Run `cas deliverable brand --root . --audience customer` to see the finding. |
| `DESIGN.md must supply a project brand-mark` | Brand | The `DESIGN.md` names no brand mark. | Add `brand-mark`. |
| `[Errno 2] … 'qwen3-tts-speak'`, or its exit status | Speak | `--tts qwen` on a host without the adapter or without free VRAM. | Use `--tts kokoro` or `auto`. |
| `URLError … Connection refused` | Speak | Nothing answers on `127.0.0.1:8880`. | Start the Kokoro endpoint. |
| `aligner word sequence differs from the script` | Align | The aligner returned different words from the narration. | Write the line in plain words, as it is said. |
| `<id>: cue outside beat or missing` | Align | The aligner placed the cue word outside its own line. | Listen to the beat WAV. Use `--regen <id>`. |
| `<id>: leave time to see the result` | Align | Under 0.7 s of a click beat remains after the cue. | Move the cue word earlier or raise `pause_after`. |
| `<id> outside safe viewport at {…}` | Capture | Target or result is within 16 px of an edge, off screen or hidden. | Use `scroll`, or target a smaller container. |
| `<id> covered by #pill`, `clipped or covered by <TAG>` | Capture | The chapter pill, the pointer or a page layer overlaps the element. | Move the element or pick another. |
| `<id>: promised result already visible` | Capture | The result selector matched before the click. | Scope it to the post-click state. |
| `<id>: missing click result <selector>` | Capture | Nothing matched within 8 s of the click. | Fix the page or the selector. |
| `<id>: target moved during cue` | Capture | Layout shifted during the pointer glide. | Let the page settle. Remove late-loading content. |
| `Page is not ready`, `<id>: HTTP 5xx`, a page error | Capture | The page shows a reconnect or gateway banner, a request failed, or a script threw. | Fix the local build. |
| `<id>: prerequisite changed, recapture from this beat` | Capture | A cached earlier beat no longer lands where it did. | `--recapture <id>`. |
| `Card overflows the viewport` | Capture | Title, outro or disclosure is too long. | Shorten it. |
| `decoded audio is … LUFS`, `internal silence over 1.5 s` | Audit | Loudness or a silent gap is out of range. | Lower `pause_after`. Check the beat WAVs. |
| `Whisper word similarity …% below 95%` | Audit | The voice did not say the script. The message ends with what Whisper heard. | Add a `say` entry, then `--regen <id>`. |
| `Walkthrough stopped: 'WHISPER_MODEL'` | Audit | The variable is unset. Seen only after the encode. | Point it at `ggml-large-v3-turbo.bin`. |

## 11. Components, boundaries and data

Figure 3 groups the parts by owner.

- **Your project** supplies the manifest, the page to film, and `DESIGN.md` with its brand mark.
- **The installed skill** is two programs. `render.py` validates, speaks, mixes, aligns, assembles, encodes, audits and writes the review files. `capture.cjs` owns the browser: cards, pointer, pill, framing checks, clicks and packet timing. They exchange `plan.json` and `scenes.json` in a temporary directory inside `--out`.
- **Local tools** are called as subprocesses, except Kokoro, which is an HTTP POST to loopback.
- **The output directory** receives the review files and keeps `.cache`.

Data lifecycle:

| Data | Created by | Lives in | Removed |
| --- | --- | --- | --- |
| Beat WAVs | Speak | `.cache/<id>-<sha256>.wav` | never by the runner |
| Scene packets and index | Capture | `.cache/<id>-<n>.jpg`, `.cache/<id>.json` | when the scene is invalidated or its capture fails |
| Mix, normalized track, frame links, plan | Mix, capture, assemble | temporary directory in `--out` | at exit |
| Review files | Audit | `--out` | replaced by the next passing run |

What stays true on every run:

- The browser is headless. `DISPLAY`, `WAYLAND_DISPLAY`, `WAYLAND_SOCKET`, `XAUTHORITY` and `PWDEBUG` are removed from the capture's environment and Chromium starts with `--disable-gpu`.
- The page cannot reach the network. Requests are allowed only to `file:` for file chapters and to loopback for URL chapters. Service workers are blocked.
- Capture is 1920×1200 for a 1280×800 viewport and is scaled down once at encode.
- One voice per video.
- The temporary directory is deleted at exit. The review files are replaced only after the audit passes.

What is not guaranteed:

- Truth of the content. See section 6.
- Pronunciation quality. Whisper checks words, not stress or pauses.
- Reading time. Nothing enforces how long a screen stays up.
- Privacy of what is on screen. The checks look at the target, not at the rest of the page.
- Retention. Nothing deletes `.cache` or old review files.
- Sharing. The runner posts nowhere.

## 12. Verified, untested and planned

| Capability | State on 2026-12-21 | Basis |
| --- | --- | --- |
| Manifest validation | Verified on Linux | repeated-cue run stopped in 0.1 s |
| Kokoro CPU voice, `say`, per-beat cache, `--regen` | Verified on Linux | cache runs in section 7 |
| The whole CPU path without the host's wrapper commands | Verified on Linux | `--tts auto` with neither wrapper on `PATH`: 749 frames, 98.3% |
| Qwen GPU voice | Not rerun for this report | the runner author's GPU-voice render of the same sample on the same host: 759 frames, 98.3% |
| Fallback when the GPU adapter exits 75 | Code only | the absent-adapter fallback ran; the exit-75 branch shares its code |
| Loopback URL chapters with `revision`, the `scroll` action | Code only | the sample uses file chapters, `focus` and `click` |
| Alignment on the normalized track | Verified on Linux | through `qwen3-align` and through `qwen_asr`: the same cue frames, 180, 274, 468 and 554 |
| Headless capture, framing checks, cards, pill, pointer | Verified on Linux | `sync-strip.png`, `contact-sheet.jpg` |
| Click result must appear (addition 1) | Verified on Linux | withheld-result run in section 6; the runner author's probes also stopped a covered target and an off-screen result before encoding |
| Edit one line, recapture one scene (addition 2) | Verified on Linux | section 7 |
| Separate SRT from canonical text (addition 3) | Verified on Linux | section 8 |
| Audit of the decoded MP4 | Verified on Linux | section 9 |
| Any render on macOS | Not run | none |
| Release in a Cassy version | Not released | unreleased working tree |
| Finer word timing, automatic zoom and pan, automated listening | Planned later | issue #2959, phase 2 |

Portability gaps to close before relying on a Mac:

1. The wrapper-free path ran on Linux x86_64 with a CUDA build of `torch` pinned to CPU. Nobody has run `torch`, `qwen-asr` and the aligner model on Apple Silicon.
2. The Kokoro address is fixed at `127.0.0.1:8880`. A Mac needs the endpoint published there from a native install or a container.
3. `whisper-cli` is forced to CPU with `--no-gpu`. Its speed on Apple Silicon without Metal is unmeasured.
4. The frame timeline uses hard links, so `--out` must be on a filesystem that supports them.
5. The GPU voice has no macOS path.
6. Run times and the 5.9 GiB peak are from a 32-thread workstation. Nothing smaller has been tried.

## 13. Evidence and provenance

- **Reference run.** 2026-12-21, 5:19 PM ET, Ubuntu 26.04.1 on x86_64, Python 3.14.4, Node 22.22.1, Playwright 1.66.1, FFmpeg 8.0.1, whisper.cpp 1.9.6, `cas 5.13.0`. CPU voice, `--tts kokoro --srt`, empty cache, 46.9 s. The runner was copied out of its repository and run from another directory, with this repository as `--root` (`DESIGN.md@9f8633afb8`). Result: 749 frames, 617,309 bytes, −16.15 LUFS, 98.3%.
- **Runner snapshot.** Commit `e241aab23e` on the runner's unmerged branch. `render.py` SHA-256 `6c0c31199e4980c5…`, `capture.cjs` `5d87b38339e859c7…`, `SKILL.md` `93d43efb7e0320b1…`, `walkthrough.json` `42065fed62ba365a…`, `ferries.html` `1097beae472fe4b9…`. Unreleased.
- **Experiments.** On the same snapshot, in order on one output directory: the render command in section 3, an unchanged rerun, `--regen first`, one edited line, `--recapture compare`, `result_selector` set to `#sold-out`, and `cue_word` set to `the`. Then separately: the wrapper-free run, a `--root` without `DESIGN.md`, and `WHISPER_MODEL` unset.
- **Wrapper-free run.** `PATH` reduced to `cas`, `node`, `ffmpeg`, `ffprobe` and the system directories. Python 3.12.13, `torch` 2.6.0, `qwen-asr` 0.0.6, `QWEN3_ALIGNER_MODEL_DIR` set, `--tts auto`.
- **Runner author's evidence, not rerun here.** GPU-voice render of the same sample, and stop probes for an over-long line, an over-long `say` form, a click without a result, a covered target, an off-screen result and a missing result. All six stopped with exit 1 before encoding.
- **Host facts.** `uname -srm`, `lscpu`, `free -g`, `nvidia-smi --query-gpu=name,memory.total`, `du -sh` on each model and environment directory, `docker images`, `/usr/bin/time` for peak memory. The Kokoro command is the host service's own start line.
- **Platform support.** `README.md`, Quick Start and Installation: release binaries for Linux x86_64 and macOS Apple Silicon.
- **Upstream facts, not tested here.** Kokoro-FastAPI CPU image architectures: <https://github.com/remsky/Kokoro-FastAPI/pkgs/container/kokoro-fastapi-cpu>. whisper.cpp Homebrew formula, 1.9.6, bottled for Apple Silicon and Linux only, old name `whisper-cpp`: <https://formulae.brew.sh/formula/whisper.cpp>.
- **Design and scope.** <https://github.com/Richards-LLC/cassy/issues/2959>, phase 1, plus the three approved additions: result validation, selective edits and optional subtitles.
- **Rounding.** Times are to 0.1 s. Sizes use the unit each tool printed.

Experiment log, trimmed to the lines the report quotes:

```text
=== E1 cold render
Verified …/review/walkthrough.mp4 (618071 bytes, -16.12 LUFS, 98.3% words)   exit=0 wall=58.1s
=== E2 unchanged rerun                                                       exit=0 wall=52.4s
  mp4 sha dd66be2a1d8d (same as E1); all four beats speech_reused, scene_reused
=== E3 --regen first                                                         exit=0 wall=54.7s
  first speech_reused False; all scenes reused
=== E4 edit one line (almost -> nearly)                                      exit=0 wall=50.7s
  Encoding 751 frames; compare speech_reused False; all scenes reused; seats cue 18.56 frame 557
=== E5 --recapture compare                                                   exit=0 wall=50.7s
  compare, seats scene_reused False; board, first scene_reused True
=== E6 withheld result                                                       exit=1 wall=26.1s
compare: missing click result #sold-out. locator.waitFor: Timeout 8000ms exceeded.
Walkthrough stopped: Command '('node', …/capture.cjs)' returned non-zero exit status 1.
No new video was exported. Any existing MP4 is from a previous run.
  mp4 before=7cc2f33a96a8 after=7cc2f33a96a8
=== E7 repeated cue word                                                     exit=1 wall=0.1s
Walkthrough stopped: first: give one unique cue word
=== E8 wrapper-free, --tts auto                                              exit=0 wall=33.0s
Qwen unavailable, using local Kokoro
Verified …/review-wrapper-free/walkthrough.mp4 (617558 bytes, -16.14 LUFS, 98.3% words)
=== E9 project without DESIGN.md                                             exit=1 wall=0.1s
Walkthrough stopped: Command '('cas', 'deliverable', 'brand', …)' returned non-zero exit status 1.
=== E10 WHISPER_MODEL unset                                                  exit=1 wall=17.4s
Walkthrough stopped: 'WHISPER_MODEL'
```
