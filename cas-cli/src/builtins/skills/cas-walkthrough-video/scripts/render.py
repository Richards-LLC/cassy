#!/usr/bin/env python3
"""Render a local, word-cued walkthrough and audit the delivered bytes."""
import argparse
import base64
import difflib
import hashlib
import json
import math
import mimetypes
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit
import urllib.request
import wave

FPS, RATE = 30, 48000
INTRO, OUTRO = 75, 60  # frames
CAPTURE = Path(__file__).with_name("capture.cjs")
LOUDNESS = "loudnorm=I=-16:TP=-1.5:LRA=11"
VOICES = {"qwen": "ryan", "kokoro": "af_heart"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(*args, **options):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, **options).stdout


def tokens(text):
    return re.findall(r"[^\W_]+", text.casefold())


def read_manifest(args):
    data = json.loads(args.manifest.read_text())
    say = data.get("say", {})
    pattern = "|".join(map(re.escape, sorted(say, key=len, reverse=True)))
    beats, ids = [], set()
    for number, chapter in enumerate(data["chapters"], 1):
        url = urlsplit(chapter["url"])
        require(chapter["beats"] and chapter["chapter_pill"].strip(), "empty chapter")
        if url.scheme:
            require(url.scheme in ("http", "https") and url.hostname in ("localhost", "127.0.0.1", "::1")
                    and chapter.get("revision"), "use a loopback URL with a build/data revision")
            address = chapter["url"]
        else:
            source = (args.manifest.parent / url.path).resolve()
            require(source.is_file(), f"missing page {source}")
            address = url._replace(path=source.as_uri()).geturl()
        for beat in chapter["beats"]:
            key, text = beat["id"], beat["narration"]
            require(re.fullmatch(r"[\w-]+", key) and key not in ids, f"invalid or duplicate id {key}")
            ids.add(key)
            spoken = re.sub(r"(?<!\w)(" + pattern + r")(?!\w)", lambda m: say[m[0]], text) if say else text
            require(all(s.strip() and len(s) <= 160 and "\n" not in s for s in (text, spoken)),
                    f"{key}: narration and spoken line must each be 1–160 characters")
            require(tokens(text).count(beat["cue_word"].casefold()) == 1, f"{key}: give one unique cue word")
            require(beat["action"] in ("focus", "scroll", "click") and beat["target_selector"].strip(),
                    f"{key}: need a target and a supported action")
            if beat["action"] == "click":
                require(beat.get("result_selector", "").strip(), f"{key}: click requires result_selector")
            pause = beat.get("pause_after", 0.25)
            require(0 <= pause <= 1.5, f"{key}: pause_after must be 0–1.5 seconds")
            beats.append(dict(beat, spoken=spoken, chapter=number, chapter_pill=chapter["chapter_pill"],
                              url=address, revision=chapter.get("revision"), pause_after=pause))
    require(beats and data["title"] and data["outro"] and data["project"], "empty walkthrough")
    for requested in (args.regen, args.recapture):
        require(not requested or requested in ids, f"unknown beat {requested}")
    return data, beats


def speak(beats, backend, regen, cache, tmp):
    """One guarded Qwen load per batch. Never mix speakers after fallback."""
    voice = VOICES[backend]
    jobs = []
    for beat in beats:
        key = beat["id"]
        fingerprint = hashlib.sha256(f"{backend}:{voice}:{beat['spoken']}".encode()).hexdigest()
        dest = cache / f"{key}-{fingerprint}.wav"
        beat["wav"] = str(dest)
        beat["speech_reused"] = dest.is_file() and key != regen
        if not beat["speech_reused"]:
            jobs.append({"text": beat["spoken"], "voice": voice, "out": str(tmp / f"{key}.wav")})
    if jobs and backend == "qwen":
        batch = tmp / "batch.json"
        batch.write_text(json.dumps(jobs))
        run("qwen3-tts-speak", "--manifest", batch)
    elif jobs:
        local = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        for job in jobs:
            body = dict(model="kokoro", voice=voice, input=job["text"], response_format="wav")
            request = urllib.request.Request("http://127.0.0.1:8880/v1/audio/speech",
                                             json.dumps(body).encode(), {"Content-Type": "application/json"})
            with local.open(request, timeout=120) as response:
                Path(job["out"]).write_bytes(response.read())
    for beat in beats:
        if not beat["speech_reused"]:
            wav = tmp / (beat["id"] + ".wav")
            require(wav.stat().st_size > 44, f"{beat['id']}: empty synthesis")
            wav.replace(beat["wav"])
    return backend


def measure(path):
    filters = "aformat=channel_layouts=stereo,silencedetect=n=-38dB:d=1.5," + LOUDNESS + ":print_format=json"
    log = subprocess.run(["ffmpeg", "-hide_banner", "-nostats", "-i", path, "-vn", "-af",
                          filters, "-f", "null", "-"], check=True, text=True, stderr=subprocess.PIPE).stderr
    level = json.loads(log[log.rindex("{"):log.rindex("}") + 1])
    gaps = [[float(start), float(end)] for start, end in zip(
        re.findall(r"silence_start: ([\d.]+)", log), re.findall(r"silence_end: ([\d.]+)", log), strict=True)]
    return level, gaps


def align(audio, text, tmp):
    if shutil.which("qwen3-align"):
        (tmp / "text.txt").write_text(text)
        run("qwen3-align", "--device", "cpu", "--audio", audio, "--text-file", tmp / "text.txt",
            "--out", tmp / "words.json")
        return json.loads((tmp / "words.json").read_text())["words"]
    # The same local model on hosts without a qwen3-align CLI.
    import torch
    from qwen_asr import Qwen3ForcedAligner
    model = Path(os.environ["QWEN3_ALIGNER_MODEL_DIR"])
    require(model.is_dir(), f"missing local forced aligner at {model}")
    engine = Qwen3ForcedAligner.from_pretrained(str(model), device_map="cpu", dtype=torch.float32)
    return [dict(word=w.text, start=float(w.start_time), end=float(w.end_time))
            for w in engine.align(audio=str(audio), text=text, language="English")[0]]


def narration(beats, tmp):
    """Quantize each pause to the frame grid, then align the normalized mix once."""
    audio = tmp / "narration.wav"
    samples = RATE // FPS
    cursor = INTRO
    with wave.open(str(tmp / "mix.wav"), "wb") as out:
        out.setparams((1, 2, RATE, 0, "NONE", ""))
        out.writeframes(bytes(INTRO * samples * 2))
        for b in beats:
            pcm = run("ffmpeg", "-v", "error", "-i", b["wav"], "-ac", "1", "-ar", str(RATE), "-f", "s16le", "-")
            require(pcm, f"{b['id']}: empty beat")
            length = math.ceil((len(pcm) // 2 + RATE * b["pause_after"]) / samples)
            out.writeframes(pcm)
            out.writeframes(bytes(length * samples * 2 - len(pcm)))
            b.update(start=cursor, end=cursor + length)
            cursor += length
        out.writeframes(bytes(OUTRO * samples * 2))
    level, _ = measure(tmp / "mix.wav")
    measured = ":".join(f"measured_{k}={level['input_' + k]}" for k in ("i", "tp", "lra", "thresh"))
    run("ffmpeg", "-v", "error", "-i", tmp / "mix.wav", "-ac", "2", "-af",
        f"aformat=channel_layouts=stereo,{LOUDNESS}:{measured}:offset={level['target_offset']}",
        "-ar", str(RATE), audio)
    text = " ".join(b["narration"] for b in beats)
    words = align(audio, text, tmp)
    aligned = [(word, item) for item in words for word in tokens(item["word"])]
    require([w for w, _ in aligned] == tokens(text), "aligner word sequence differs from the script")
    offset = 0
    for b in beats:
        line = tokens(b["narration"])
        cue = aligned[offset + line.index(b["cue_word"].casefold())][1]
        start = max(aligned[offset][1]["start"], b["start"] / FPS)
        end = min(aligned[offset + len(line) - 1][1]["end"], b["end"] / FPS)
        require(start <= cue["start"] < cue["end"] <= end,
                f"{b['id']}: cue outside beat or missing")
        frame = round(cue["start"] * FPS)
        if b["action"] == "click":
            require(b["end"] - frame >= FPS * .7, f"{b['id']}: leave time to see the result")
        b.update(cue=cue["start"], frame=frame, speech_start=start, speech_end=end)
        offset += len(line)
    return words


def brand(root, tmp):
    result = subprocess.run(["cas", "deliverable", "brand", "--root", root, "--audience", "customer",
                             "--json", "--css-out", tmp / "brand.css"], stdout=subprocess.PIPE)
    if result.returncode != 1:  # 1 is a refused brand, whose receipt says why
        result.check_returncode()
    receipt = json.loads(result.stdout)
    # The resolver drops every brand face when one file is missing, so the browser can't report it.
    missing = [w.partition(";")[0] for w in receipt["warnings"] if "font source missing" in w]
    require(not missing, "brand font did not load. " + "; ".join(missing))
    for warning in receipt["warnings"]:
        print(f"Brand: {warning}", file=sys.stderr)
    require(not receipt["findings"], "; ".join(f["message"] for f in receipt["findings"]))
    require(receipt["design"] and receipt["mark"], "DESIGN.md must supply a project brand-mark")
    mark = root / receipt["mark"]["path"]
    uri = f"data:{mimetypes.guess_type(mark)[0]};base64," + base64.b64encode(mark.read_bytes()).decode()
    return receipt["design"], uri


def capture(data, beats, mark, args, cache, tmp):
    plan = dict(project=data["project"], root=str(args.root.resolve()), intro=data["title"], outro=data["outro"],
                disclosure=data.get("disclosure", ""), mark=mark, beats=beats,
                cache=str(cache), recapture=args.recapture)
    (tmp / "plan.json").write_text(json.dumps(plan))
    env = os.environ.copy()
    for name in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XAUTHORITY", "PWDEBUG"):
        env.pop(name, None)
    run("node", CAPTURE.resolve(), cwd=tmp, env=env)
    scenes = json.loads((tmp / "scenes.json").read_text())
    # Use one integer clock. Only compositor deltas within a scene matter,
    # so changing the speech never requires another capture.
    frames = [tmp / "intro.jpg"] * INTRO
    for b, scene in zip(beats, scenes, strict=True):
        files = scene.pop("files")
        b.update(scene=scene, packets=len(files))
        index = 0
        for frame in range(b["start"], b["end"]):
            t = (frame - b["frame"]) / FPS
            while index + 1 < len(files) and files[index + 1]["time"] <= t:
                index += 1
            frames.append(files[index]["path"])
    frames.extend([tmp / "outro.jpg"] * OUTRO)
    for index, source in enumerate(frames):
        os.link(source, tmp / f"{index:07}.jpg")
    return len(frames)


def fast_start(path):
    # Inspect box boundaries rather than searching arbitrary compressed bytes.
    with path.open("rb") as f:
        while box := f.read(8):
            size = int.from_bytes(box[:4], "big")
            if box[4:] in (b"moov", b"mdat"):
                return box[4:] == b"moov"
            if size == 1:
                size = int.from_bytes(f.read(8), "big") - 8
            require(size >= 8, "malformed MP4 box")
            f.seek(size - 8, 1)
    return False


def audit(movie, beats, frames):
    probe = json.loads(run("ffprobe", "-v", "error", "-count_frames", "-show_streams",
                           "-of", "json", movie))
    video, audio = probe["streams"]
    properties = dict(codec_name="h264", pix_fmt="yuv420p", width=1280, height=800,
                      avg_frame_rate="30/1", r_frame_rate="30/1", nb_read_frames=str(frames))
    sound = dict(codec_name="aac", channels=2, sample_rate="48000")
    for stream, expected in [(video, properties), (audio, sound)]:
        for key, value in expected.items():
            require(stream[key] == value, f"{key} must equal {value}, found {stream[key]}")
    delta = abs(float(video["duration"]) - float(audio["duration"]))
    require(delta <= 1 / FPS, f"A/V duration mismatch of {delta:.3f} s")
    size = movie.stat().st_size
    require(size <= 15.5 * 1024**2, f"{size} bytes exceeds 15.5 MiB")
    require(fast_start(movie), "MP4 lacks fast start")
    level, gaps = measure(movie)
    lufs = float(level["input_i"])
    require(abs(lufs + 16) <= 0.5, f"decoded audio is {lufs} LUFS, expected -16 ±0.5")
    internal = [[a, b] for a, b in gaps if min(b, (frames-OUTRO)/FPS) - max(a, INTRO/FPS) > 1.5]
    require(not internal, f"internal silence over 1.5 s: {internal}")
    decoded = movie.with_suffix(".wav")
    # Skip only the deliberately silent outro for ASR. Measure silence and LUFS on the full movie.
    run("ffmpeg", "-v", "error", "-i", movie, "-t", str(beats[-1]["end"]/FPS),
        "-vn", "-ac", "1", "-ar", "16000", decoded)
    model = Path(os.environ["WHISPER_MODEL"])
    require("large-v3-turbo" in model.name, "set WHISPER_MODEL to the large-v3-turbo ggml model")
    run(os.getenv("WHISPER_CLI", "whisper-cli"), "--no-gpu", "-np", "-m", model, "-l", "en", "-oj",
        "-of", movie.with_suffix(""), "-f", decoded, env=dict(os.environ, CUDA_VISIBLE_DEVICES=""))
    transcript = json.loads(movie.with_suffix(".json").read_text())["transcription"]
    heard = tokens(" ".join(seg["text"] for seg in transcript))
    score = max(difflib.SequenceMatcher(None, tokens(" ".join(b[k] for b in beats)),
                                       heard, autojunk=False).ratio() for k in ("narration", "spoken"))
    require(score >= 0.95, f"Whisper word similarity {score:.1%} below 95%: {' '.join(heard)}")
    return dict(video=properties, audio=sound, av_delta_sec=delta, bytes=size, fast_start=True,
                lufs=lufs, internal_silence_over_1_5s=internal, model=model.name,
                transcript=transcript, word_similarity=score)


def timestamp(seconds):
    minutes, ms = divmod(round(seconds * 1000), 60000)
    hours, minutes = divmod(minutes, 60)
    return f"{hours:02}:{minutes:02}:{ms//1000:02},{ms%1000:03}"


def review(movie, data, beats, frames, srt):
    script, subtitles = ["# " + data["title"]], []
    chapter = None
    for n, b in enumerate(beats, 1):
        if chapter != b["chapter"]:
            chapter = b["chapter"]
            script.extend(["", f"## {chapter}. {b['chapter_pill']}"])
        span = f"{timestamp(b['start']/FPS)} – {timestamp(b['end']/FPS)}"
        script.extend(["", f"**{b['id']}** · {span} · {b['cue_word']} at {b['cue']:.3f} s · frame {b['frame']}",
                       "", b["narration"]])
        subtitles.append(f"{n}\n{timestamp(b['speech_start'])} --> {timestamp(b['speech_end'])}\n{b['narration']}\n")
    (movie.parent / "SCRIPT.md").write_text("\n".join(script) + "\n")
    if srt:
        movie.with_suffix(".srt").write_text("\n".join(subtitles))
    for name, ticks, columns in [
        ("sync-strip.png", [b["frame"] for b in beats], 2),
        ("contact-sheet.jpg", [round(i * (frames-1)/11) for i in range(12)], 3),
    ]:
        select = "+".join(f"eq(n,{tick})" for tick in ticks)
        filters = f"select='{select}',scale={1280//columns}:-1,tile={columns}x{math.ceil(len(ticks)/columns)}"
        run("ffmpeg", "-v", "error", "-i", movie, "-vf", filters, "-frames:v", "1",
            "-q:v", "2", "-update", "1", movie.parent / name)


def render(args):
    data, beats = read_manifest(args)
    out = args.out.resolve()
    cache = out / ".cache"
    cache.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out) as work:
        tmp = Path(work)
        design, mark = brand(args.root.resolve(), tmp)
        try:
            engine = speak(beats, "kokoro" if args.tts == "kokoro" else "qwen", args.regen, cache, tmp)
        except (FileNotFoundError, subprocess.CalledProcessError) as e:
            unavailable = e.filename == "qwen3-tts-speak" if isinstance(e, FileNotFoundError) else e.returncode == 75
            if args.tts != "auto" or not unavailable:
                raise
            print("Qwen unavailable, using local Kokoro", file=sys.stderr)
            engine = speak(beats, "kokoro", args.regen, cache, tmp)
        print(f"{engine}: aligning normalized speech", flush=True)
        words = narration(beats, tmp)
        frames = capture(data, beats, mark, args, cache, tmp)
        movie = tmp / "walkthrough.mp4"
        print(f"Encoding {frames} frames", flush=True)
        run("ffmpeg", "-v", "error", "-framerate", str(FPS), "-i", tmp / "%07d.jpg", "-i", tmp / "narration.wav",
            "-vf", "scale=1280:800:flags=lanczos:in_range=full:out_range=tv", "-c:v", "libx264", "-crf", "18", "-pix_fmt", "yuv420p",
            "-c:a", "aac", "-b:a", "128k", "-ar", str(RATE), "-ac", "2", "-movflags", "+faststart", movie)
        qc = audit(movie, beats, frames)
        review(movie, data, beats, frames, args.srt)
        for b in beats:
            del b["wav"], b["url"]
        qc.update(design=design, tts=engine, voice=VOICES[engine], words=words, beats=beats)
        (tmp / "audio_qc.json").write_text(json.dumps(qc, indent=2, ensure_ascii=False) + "\n")
        if args.srt:
            movie.with_suffix(".srt").replace(out / "walkthrough.srt")
        else:
            (out / "walkthrough.srt").unlink(missing_ok=True)
        for name in ["SCRIPT.md", "audio_qc.json", "sync-strip.png", "contact-sheet.jpg", "walkthrough.mp4"]:
            (tmp / name).replace(out / name)
        print(f"Verified {out / movie.name} ({qc['bytes']} bytes, {qc['lufs']} LUFS, {qc['word_similarity']:.1%} words)")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--root", type=Path, default=Path.cwd(), help="project containing DESIGN.md")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--tts", choices=["auto", "qwen", "kokoro"], default="auto")
    parser.add_argument("--regen", metavar="ID", help="regenerate one voice line")
    parser.add_argument("--recapture", metavar="ID", help="re-record from this beat in its chapter")
    parser.add_argument("--srt", action="store_true", help="write a separate subtitle track")
    try:
        render(parser.parse_args())
    except (ValueError, KeyError, OSError, ImportError, subprocess.CalledProcessError) as exc:
        sys.exit(f"Walkthrough stopped: {exc}\nNo new video was exported. Any existing MP4 is from a previous run.")
