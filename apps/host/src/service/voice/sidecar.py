"""Muxflow voice sidecar (docs/mobile/voice-mode-plan.md §4.2).

Spawned by the host with `uv run`; speaks one JSON header line per message,
optionally followed by exactly `body_bytes` raw bytes, in both directions on
stdin/stdout. Exits on stdin EOF, so a daemon that dies takes the sidecar with
it; on Linux the parent-death signal covers the case where the pipe outlives
the daemon.
"""

import ctypes
import fcntl
import hashlib
import json
import os
import queue
import shutil
import signal
import sys
import threading
import time
import urllib.error
import urllib.request

PROGRESS_INTERVAL = 0.25


class Refusal(Exception):
    def __init__(self, cls, message):
        super().__init__(message)
        self.cls = cls


def set_parent_death_signal():
    if sys.platform != "linux":
        return
    try:
        libc = ctypes.CDLL("libc.so.6", use_errno=True)
        libc.prctl(1, signal.SIGTERM)  # PR_SET_PDEATHSIG
    except OSError:
        pass


def write_frame(header, body=b""):
    if body:
        header["body_bytes"] = len(body)
    out = sys.stdout.buffer
    out.write(json.dumps(header, separators=(",", ":")).encode("utf-8"))
    out.write(b"\n")
    if body:
        out.write(body)
    out.flush()


def read_frame(stream):
    line = stream.readline()
    if not line:
        return None, None
    header = json.loads(line.decode("utf-8"))
    body = b""
    size = int(header.get("body_bytes", 0))
    if size:
        body = stream.read(size)
        if len(body) != size:
            return None, None
    return header, body


class Recognizer:
    def __init__(self):
        self.model = None
        self.session = None
        self.key = None

    def load(self, key):
        import transcribe_cpp

        if not os.path.isfile(key) or os.path.getsize(key) == 0:
            raise Refusal("model", f"model file missing or empty: {os.path.basename(key)}")
        if self.session is not None and self.key == key:
            return 0
        self.close()
        started = time.monotonic()
        model = None
        session = None
        try:
            model = transcribe_cpp.Model(key, backend="auto")
            capabilities = model.capabilities
            if capabilities.native_sample_rate != 16_000 or "en" not in capabilities.languages:
                raise Refusal("model", "model is not the expected 16 kHz English recognizer")
            session = model.session(n_threads=min(4, os.cpu_count() or 1))
        except Exception as error:  # noqa: BLE001 - reported to the host
            if session is not None:
                session.close()
            if model is not None:
                model.close()
            if isinstance(error, Refusal):
                raise
            if isinstance(
                error,
                (transcribe_cpp.ModelFileNotFound, transcribe_cpp.ModelLoadError),
            ):
                raise Refusal("model", f"model failed to load: {error}") from error
            raise Refusal("internal", f"speech runtime failed to load: {error}") from error
        self.model = model
        self.session = session
        self.key = key
        return int((time.monotonic() - started) * 1000)

    def transcribe(self, sample_rate, body):
        if self.session is None:
            raise Refusal("model", "model is not loaded")
        if sample_rate != 16_000:
            raise Refusal("input", f"pcm sample rate must be 16000 Hz, got {sample_rate}")
        if len(body) % 4 or not body:
            raise Refusal("input", "pcm body must be non-empty f32 little-endian")
        import array

        samples = array.array("f")
        samples.frombytes(body)
        if sys.byteorder != "little":
            samples.byteswap()
        import transcribe_cpp

        started = time.monotonic()
        try:
            text = self.session.run(samples, language="en", timestamps="none").text.strip()
        except transcribe_cpp.OutputTruncated as error:
            # A stretch that loops to the decode budget keeps the words before it.
            if error.partial_result is None:
                raise Refusal("internal", f"transcription failed: {error}") from error
            text = error.partial_result.text.strip()
        except Exception as error:  # noqa: BLE001 - reported to the host
            raise Refusal("internal", f"transcription failed: {error}") from error
        return text, int((time.monotonic() - started) * 1000)

    def close(self):
        if self.session is not None:
            self.session.close()
        if self.model is not None:
            self.model.close()
        self.session = None
        self.model = None
        self.key = None


# Replies play on the phone's media volume beside music, which streaming
# services play at about -14 LUFS. Piper only peak-normalizes each sentence,
# which left a reply at -16 to -19 LUFS. The target applies before the 16 kbps
# MP3 encode, whose low-pass takes about another 1 LU off what the phone plays.
SPEECH_TARGET_LUFS = -14.0
# The limiter's sample-peak ceiling. The headroom takes most of the MP3
# encode's overshoot; a decoded peak may still pass 0 dBFS by a fraction of a dB.
SPEECH_CEILING_DBFS = -1.0
# Reaching the target takes about 8 dB on Piper's speech; this bounds how hard
# the limiter works, and keeps near-silent output from being raised into noise.
SPEECH_MAX_GAIN_DB = 12.0
LIMITER_LOOKAHEAD_SECONDS = 0.005
LIMITER_HOLD_SECONDS = 0.05


def level_speech(pcm, rate):
    """16-bit mono PCM brought to SPEECH_TARGET_LUFS, peaks limited to SPEECH_CEILING_DBFS."""
    import numpy as np

    samples = np.frombuffer(pcm, dtype="<i2").astype(np.float64) / 32768.0
    weighted = k_weighted(samples, rate)
    loudness = gated_loudness(weighted, rate)
    if loudness is None:
        return pcm
    ceiling = 10.0 ** (SPEECH_CEILING_DBFS / 20.0)
    # Limiting takes back part of the gain (3 dB or more on Piper's speech), and
    # more the harder it limits, so the gain is found by secant steps on the
    # measured loudness, from the unlimited loudness (1 dB per dB) onwards. The
    # limiter's gain moves slowly next to the K-weighting filters, so each try is
    # measured on the source's weighting scaled by it, without filtering again.
    gain_db, previous = SPEECH_TARGET_LUFS - loudness, (0.0, loudness)
    for _ in range(6):
        gain_db = min(gain_db, SPEECH_MAX_GAIN_DB)
        scale = 10.0 ** (gain_db / 20.0)
        scale = scale * limiter_gain(samples * scale, rate, ceiling)
        reached = gated_loudness(weighted * scale, rate)
        if abs(SPEECH_TARGET_LUFS - reached) < 0.1 or gain_db == previous[0]:
            break
        slope = (reached - previous[1]) / (gain_db - previous[0])
        # The limiter took back nearly all of that gain (a reply of a word or
        # two): more would only squash it, so it stays at this try.
        if slope < 0.25:
            break
        previous = (gain_db, reached)
        gain_db += (SPEECH_TARGET_LUFS - reached) / slope
    return np.round(np.clip(samples * scale, -ceiling, ceiling) * 32767.0).astype("<i2").tobytes()


def integrated_loudness(samples, rate):
    """ITU-R BS.1770-4 integrated loudness of mono float samples in LUFS; None when all of it is gated out."""
    return gated_loudness(k_weighted(samples, rate), rate)


def k_weighted(samples, rate):
    """`samples` through BS.1770's K-weighting, applied in the frequency domain. The padding takes the filters' tails."""
    import numpy as np

    size = 1 << int(samples.size + rate // 2 - 1).bit_length()
    z = np.exp(-1j * np.linspace(0.0, np.pi, size // 2 + 1))
    response = np.ones_like(z)
    for b, a in _k_weighting(rate):
        response *= (b[0] + b[1] * z + b[2] * z * z) / (a[0] + a[1] * z + a[2] * z * z)
    return np.fft.irfft(np.fft.rfft(samples, size) * response, size)[: samples.size]


def gated_loudness(weighted, rate):
    """BS.1770's gated loudness of K-weighted samples in LUFS; None when all of it is gated out."""
    import numpy as np

    if weighted.size == 0:
        return None
    # Mean square of 400 ms blocks every 100 ms; a clip shorter than one block is one block.
    block = min(round(0.4 * rate), weighted.size)
    step = max(1, round(0.1 * rate))
    energy = np.concatenate(([0.0], np.cumsum(weighted * weighted)))
    starts = np.arange(0, weighted.size - block + 1, step)
    powers = (energy[starts + block] - energy[starts]) / block
    with np.errstate(divide="ignore"):
        levels = -0.691 + 10.0 * np.log10(powers)
    gated = powers[levels > -70.0]
    if gated.size == 0:
        return None
    relative = -0.691 + 10.0 * np.log10(gated.mean()) - 10.0
    with np.errstate(divide="ignore"):
        gated = gated[-0.691 + 10.0 * np.log10(gated) > relative]
    return float(-0.691 + 10.0 * np.log10(gated.mean()))


def _k_weighting(rate):
    """BS.1770's two K-weighting biquads at `rate`, as (b, a) pairs, from libebur128's analog fits."""
    import math

    k = math.tan(math.pi * 1681.974450955533 / rate)
    q = 0.7071752369554196
    vh = 10.0 ** (3.999843853973347 / 20.0)
    vb = vh**0.4996667741545416
    a0 = 1.0 + k / q + k * k
    shelf = (
        ((vh + vb * k / q + k * k) / a0, 2.0 * (k * k - vh) / a0, (vh - vb * k / q + k * k) / a0),
        (1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0),
    )
    k = math.tan(math.pi * 38.13547087602444 / rate)
    q = 0.5003270373238773
    a0 = 1.0 + k / q + k * k
    high_pass = ((1.0, -2.0, 1.0), (1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0))
    return shelf, high_pass


def limiter_gain(samples, rate, ceiling):
    """A look-ahead peak limiter's gain per sample: times it, no sample is above `ceiling`.

    Each sample needs a gain of at most ceiling/|x|. The gain applied is the
    lowest need from LIMITER_HOLD_SECONDS before to the look-ahead after,
    averaged over the look-ahead: every value in that average already covers
    the sample, so the average never exceeds its need, and the gain ramps over
    the look-ahead instead of jumping.
    """
    import numpy as np

    lookahead = max(1, round(LIMITER_LOOKAHEAD_SECONDS * rate))
    hold = round(LIMITER_HOLD_SECONDS * rate)
    magnitude = np.abs(samples)
    need = np.ones_like(samples)
    loud = magnitude > ceiling
    if not loud.any():
        return need
    need[loud] = ceiling / magnitude[loud]
    padded = np.concatenate((np.ones(hold + lookahead - 1), need, np.ones(lookahead - 1)))
    lowest = _sliding_min(padded, hold + lookahead)
    sums = np.concatenate(([0.0], np.cumsum(lowest)))
    return (sums[lookahead:] - sums[:-lookahead]) / lookahead


def _sliding_min(values, width):
    """The minimum of every `width`-long window of `values`, by doubling windows."""
    import numpy as np

    span, mins = 1, values
    while span * 2 <= width:
        mins = np.minimum(mins[:-span], mins[span:])
        span *= 2
    count = values.size - width + 1
    return np.minimum(mins[:count], mins[width - span : width - span + count])


class Speaker:
    """The Piper voice, loaded once and kept warm like the recognizer."""

    def __init__(self):
        self.voice = None
        self.key = None

    def load(self, key):
        from piper_tts import PiperVoice

        if not os.path.isfile(key) or os.path.getsize(key) == 0:
            raise Refusal("model", f"voice file missing or empty: {os.path.basename(key)}")
        if self.voice is not None and self.key == key:
            return 0
        started = time.monotonic()
        try:
            voice = PiperVoice.load(key)
        except Exception as error:  # noqa: BLE001 - reported to the host
            # The files were hash-verified just before this load, so a failure
            # here is the runtime's, not the download's: keep the voice.
            raise Refusal("internal", f"voice failed to load: {error}") from error
        self.voice = voice
        self.key = key
        return int((time.monotonic() - started) * 1000)

    def speak(self, text):
        """Text to one MP3 clip: Piper's 16-bit PCM, levelled (`level_speech`), encoded at 16 kbps mono."""
        if self.voice is None:
            raise Refusal("model", "voice is not loaded")
        import lameenc

        try:
            pcm = b"".join(chunk.audio_int16_bytes for chunk in self.voice.synthesize(text))
        except Exception as error:  # noqa: BLE001 - reported to the host
            raise Refusal("internal", f"speech synthesis failed: {error}") from error
        if not pcm:
            raise Refusal("input", "the text has nothing speakable in it")
        rate = self.voice.config.sample_rate
        pcm = level_speech(pcm, rate)
        encoder = lameenc.Encoder()
        encoder.set_bit_rate(16)
        encoder.set_in_sample_rate(rate)
        encoder.set_channels(1)
        encoder.set_quality(5)
        return bytes(encoder.encode(pcm) + encoder.flush())


class Provisioner:
    def __init__(self):
        self.cancel = threading.Event()

    def run(self, request, request_id):
        """Downloads every file of every listed model into `root`, then
        installs each model: its files moved into its directory and its
        `.complete` marker written last, so a model is either whole or absent."""
        self.cancel.clear()
        root = request["root"]
        models = request["models"]
        total = sum(int(file["size"]) for model in models for file in model["files"])
        os.makedirs(root, exist_ok=True)
        lock = self.acquire_lock(root)
        staged = []
        try:
            self.sweep_partials(root)
            done = 0
            for model in models:
                for file in model["files"]:
                    partial = os.path.join(root, f".partial-{os.getpid()}-{len(staged)}")
                    staged.append(partial)
                    size = int(file["size"])
                    self.download(file["url"], partial, request_id, size, file["sha256"], done, total)
                    done += size
            self.progress(request_id, "verifying", done, total)
            index = 0
            for model in models:
                model_dir = model["dir"]
                os.makedirs(model_dir, exist_ok=True)
                for file in model["files"]:
                    os.replace(staged[index], os.path.join(model_dir, file["filename"]))
                    index += 1
                marker_tmp = os.path.join(model_dir, f".complete.{os.getpid()}")
                staged.append(marker_tmp)
                with open(marker_tmp, "w", encoding="utf-8") as marker:
                    marker.write(model["marker"])
                    marker.flush()
                    os.fsync(marker.fileno())
                os.replace(marker_tmp, os.path.join(model_dir, ".complete"))
                fsync_dir(model_dir)
            fsync_dir(root)
        finally:
            for path in staged:
                if os.path.exists(path):
                    os.remove(path)
            fcntl.flock(lock.fileno(), fcntl.LOCK_UN)
            lock.close()

    def acquire_lock(self, parent):
        lock = open(os.path.join(parent, ".provision.lock"), "a+b")
        try:
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            lock.close()
            raise Refusal("busy", "another host process is provisioning voice") from error
        return lock

    def sweep_partials(self, parent):
        for name in os.listdir(parent):
            if not name.startswith((".partial-", ".extract-")):
                continue
            path = os.path.join(parent, name)
            if os.path.isfile(path) or os.path.islink(path):
                os.remove(path)
            elif os.path.isdir(path):
                shutil.rmtree(path)

    def progress(self, request_id, phase, transferred, total):
        write_frame(
            {
                "id": request_id,
                "event": "progress",
                "phase": phase,
                "transferred": transferred,
                "total": total,
            }
        )

    def download(self, url, partial, request_id, expected_size, expected_sha256, done, total):
        try:
            response = urllib.request.urlopen(url, timeout=60)
        except (urllib.error.URLError, OSError) as error:
            raise Refusal("network", f"download failed: {error}") from error
        announced_size = int(response.headers.get("Content-Length") or 0)
        if announced_size and announced_size != expected_size:
            response.close()
            raise Refusal(
                "model",
                f"download size changed: expected {expected_size}, server announced {announced_size}",
            )
        transferred = 0
        digest = hashlib.sha256()
        last = 0.0
        self.progress(request_id, "downloading", done, total)
        with response, open(partial, "wb") as out:
            while True:
                if self.cancel.is_set():
                    raise Refusal("cancelled", "provision cancelled")
                try:
                    chunk = response.read(1024 * 1024)
                except (urllib.error.URLError, OSError) as error:
                    raise Refusal("network", f"download interrupted: {error}") from error
                if not chunk:
                    break
                out.write(chunk)
                digest.update(chunk)
                transferred += len(chunk)
                now = time.monotonic()
                if now - last >= PROGRESS_INTERVAL:
                    last = now
                    self.progress(request_id, "downloading", done + transferred, total)
            out.flush()
            os.fsync(out.fileno())

        self.progress(request_id, "downloading", done + transferred, total)
        if transferred != expected_size:
            raise Refusal(
                "model", f"download incomplete: {transferred} of {expected_size} bytes"
            )
        actual_sha256 = digest.hexdigest()
        if actual_sha256 != expected_sha256:
            raise Refusal(
                "model",
                f"download checksum mismatch: expected {expected_sha256}, got {actual_sha256}",
            )


def fsync_dir(path):
    if not hasattr(os, "O_DIRECTORY"):
        return
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def read_requests(stdin, requests, provisioner):
    """Reader thread: frames are parsed as they arrive, so a `cancel` written
    while a download is running is acted on now, not after it finishes."""
    while True:
        header, body = read_frame(stdin)
        if header is None:
            requests.put(None)
            return
        if header.get("op") == "cancel":
            provisioner.cancel.set()
            continue
        requests.put((header, body))


def serve():
    set_parent_death_signal()
    engines = {"recognizer": Recognizer(), "voice": Speaker()}
    provisioner = Provisioner()
    requests = queue.Queue()
    threading.Thread(
        target=read_requests, args=(sys.stdin.buffer, requests, provisioner), daemon=True
    ).start()
    while True:
        item = requests.get()
        if item is None:
            return
        header, body = item
        op = header.get("op")
        request_id = header.get("id")
        try:
            if op == "load":
                millis = engines[header["model"]].load(header["path"])
                write_frame({"id": request_id, "ok": True, "load_millis": millis})
            elif op == "transcribe":
                text, millis = engines["recognizer"].transcribe(int(header["sample_rate"]), body)
                write_frame({"id": request_id, "ok": True, "text": text, "decode_millis": millis})
            elif op == "speak":
                audio = engines["voice"].speak(header["text"])
                write_frame({"id": request_id, "ok": True, "mime": "audio/mpeg"}, audio)
            elif op == "provision":
                provisioner.run(header, request_id)
                write_frame({"id": request_id, "ok": True})
            elif op == "ping":
                write_frame({"id": request_id, "ok": True})
            else:
                raise Refusal("input", f"unknown op {op!r}")
        except Refusal as refusal:
            write_frame({"id": request_id, "ok": False, "class": refusal.cls, "error": str(refusal)})
        except Exception as error:  # noqa: BLE001 - the host restarts us
            write_frame({"id": request_id, "ok": False, "class": "internal", "error": f"{type(error).__name__}: {error}"})


if __name__ == "__main__":
    serve()
