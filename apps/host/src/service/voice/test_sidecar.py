import array
import fcntl
import functools
import hashlib
import http.server
import importlib.util
import sys
import tempfile
import threading
import types
import unittest
from pathlib import Path


SIDECAR_PATH = Path(__file__).with_name("sidecar.py")
SPEC = importlib.util.spec_from_file_location("muxflow_voice_sidecar", SIDECAR_PATH)
sidecar = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(sidecar)


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, _format, *_args):
        pass


class _ProgressProvisioner(sidecar.Provisioner):
    def __init__(self):
        super().__init__()
        self.events = []

    def progress(self, _request_id, phase, transferred, total):
        self.events.append((phase, transferred, total))


class _CancellingProvisioner(_ProgressProvisioner):
    def progress(self, request_id, phase, transferred, total):
        super().progress(request_id, phase, transferred, total)
        if phase == "downloading" and transferred > 0:
            self.cancel.set()


def _sine(rate, seconds, amplitude, frequency=997.0):
    import numpy as np

    return amplitude * np.sin(2.0 * np.pi * frequency * np.arange(int(rate * seconds)) / rate)


def _speech_like(rate, seconds, peak):
    """Noise in syllable-length bursts with gaps: speech's high crest factor, peak-normalized like Piper's output."""
    import numpy as np

    rng = np.random.default_rng(7)
    t = np.arange(int(rate * seconds)) / rate
    envelope = np.clip(np.sin(2.0 * np.pi * 3.0 * t), 0.0, None) ** 3
    signal = rng.standard_normal(t.size) * envelope
    return signal * (peak / np.max(np.abs(signal)))


def _int16(samples):
    import numpy as np

    return np.round(samples * 32767.0).astype("<i2").tobytes()


def _float(pcm):
    import numpy as np

    return np.frombuffer(pcm, dtype="<i2").astype(np.float64) / 32768.0


class LevelSpeechTests(unittest.TestCase):
    def test_loudness_matches_the_bs1770_reference_tone(self):
        # BS.1770: a 997 Hz sine at full scale reads -3.01 LUFS, at any sample rate.
        for rate in (48_000, 22_050, 16_000):
            for amplitude_db in (0.0, -20.0):
                loudness = sidecar.integrated_loudness(_sine(rate, 3.0, 10.0 ** (amplitude_db / 20.0)), rate)
                self.assertAlmostEqual(loudness, -3.01 + amplitude_db, delta=0.1, msg=f"rate {rate} level {amplitude_db}")

    def test_loudness_weights_low_and_high_tones_like_the_bs1770_filters(self):
        import cmath
        import math

        # The standard's own 48 kHz coefficients, evaluated directly: 997 Hz alone
        # would pass with a broken shelf or high pass, these tones would not.
        shelf = ((1.53512485958697, -2.69169618940638, 1.19839281085285), (1.0, -1.69065929318241, 0.73248077421585))
        high_pass = ((1.0, -2.0, 1.0), (1.0, -1.99004745483398, 0.99007225036621))
        rate = 48_000
        for frequency in (30.0, 100.0, 6_000.0):
            z = cmath.exp(-2j * math.pi * frequency / rate)
            weight = 1.0
            for b, a in (shelf, high_pass):
                weight *= abs((b[0] + b[1] * z + b[2] * z * z) / (a[0] + a[1] * z + a[2] * z * z))
            expected = -0.691 + 10.0 * math.log10(0.5 * weight * weight)
            loudness = sidecar.integrated_loudness(_sine(rate, 3.0, 1.0, frequency), rate)
            self.assertAlmostEqual(loudness, expected, delta=0.1, msg=f"{frequency} Hz")

    def test_loudness_gates_out_silence_and_quiet_gaps(self):
        import numpy as np

        rate = 22_050
        self.assertIsNone(sidecar.integrated_loudness(np.zeros(rate * 2), rate))
        tone = _sine(rate, 2.0, 0.1)
        with_gap = np.concatenate((tone, np.zeros(rate * 4)))
        # Ungated, the gap would read 4.8 dB quieter; only blocks straddling its edge count.
        self.assertAlmostEqual(sidecar.integrated_loudness(with_gap, rate), sidecar.integrated_loudness(tone, rate), delta=0.5)

    def test_speech_is_raised_to_the_target_with_peaks_under_the_ceiling(self):
        import numpy as np

        rate = 22_050
        source = _speech_like(rate, 6.0, peak=1.0)
        self.assertLess(sidecar.integrated_loudness(source, rate), sidecar.SPEECH_TARGET_LUFS - 2.0)
        levelled = _float(sidecar.level_speech(_int16(source), rate))
        self.assertEqual(levelled.size, source.size)
        # Noise this peaky saturates the limiter short of the target (Piper's speech reaches it).
        self.assertAlmostEqual(sidecar.integrated_loudness(levelled, rate), sidecar.SPEECH_TARGET_LUFS, delta=1.0)
        ceiling = 10.0 ** (sidecar.SPEECH_CEILING_DBFS / 20.0)
        self.assertLessEqual(np.max(np.abs(levelled)), ceiling + 1.0 / 32768.0)
        self.assertGreater(np.max(np.abs(levelled)), ceiling * 0.99)

    def test_levelling_stops_when_the_limiter_takes_back_the_gain(self):
        import numpy as np

        # A reply of a word or two: whatever the gain, the limiter brings it
        # back down. More gain would only squash it, so the first try stands.
        rate = 22_050
        tries = []

        def saturated(samples, _rate, _ceiling):
            tries.append(np.max(np.abs(samples)))
            return np.full_like(samples, 0.1 / np.max(np.abs(samples)))

        real = sidecar.limiter_gain
        sidecar.limiter_gain = saturated
        try:
            sidecar.level_speech(_int16(_sine(rate, 1.0, 0.1)), rate)
        finally:
            sidecar.limiter_gain = real
        self.assertEqual(len(tries), 1)

    def test_loud_input_is_lowered_to_the_target(self):
        rate = 22_050
        levelled = _float(sidecar.level_speech(_int16(_sine(rate, 2.0, 0.8)), rate))
        self.assertAlmostEqual(sidecar.integrated_loudness(levelled, rate), sidecar.SPEECH_TARGET_LUFS, delta=0.2)

    def test_the_limiter_leaves_quiet_passages_alone(self):
        import numpy as np

        rate = 22_050
        quiet = _sine(rate, 1.0, 0.2)
        burst = _sine(rate, 0.05, 2.0)
        signal = np.concatenate((quiet, burst, quiet))
        limited = signal * sidecar.limiter_gain(signal, rate, 0.9)
        self.assertLessEqual(np.max(np.abs(limited)), 0.9 + 1e-9)
        # Beyond the hold and look-ahead around the burst, nothing is touched.
        margin = int(rate * (sidecar.LIMITER_HOLD_SECONDS + sidecar.LIMITER_LOOKAHEAD_SECONDS)) + 1
        np.testing.assert_allclose(limited[: quiet.size - margin], signal[: quiet.size - margin], rtol=0, atol=1e-12)
        np.testing.assert_allclose(limited[-(quiet.size - margin) :], signal[-(quiet.size - margin) :], rtol=0, atol=1e-12)

    def test_silence_and_clips_shorter_than_a_block_are_handled(self):
        rate = 22_050
        silence = bytes(rate * 2)
        self.assertEqual(sidecar.level_speech(silence, rate), silence)
        short = _float(sidecar.level_speech(_int16(_sine(rate, 0.2, 0.1)), rate))
        self.assertAlmostEqual(sidecar.integrated_loudness(short, rate), sidecar.SPEECH_TARGET_LUFS, delta=0.5)

    def test_near_silence_is_raised_no_more_than_the_gain_cap(self):
        import numpy as np

        rate = 22_050
        faint = _sine(rate, 2.0, 0.001)
        levelled = _float(sidecar.level_speech(_int16(faint), rate))
        self.assertAlmostEqual(np.max(np.abs(levelled)) / 0.001, 10.0 ** (sidecar.SPEECH_MAX_GAIN_DB / 20.0), delta=0.2)


class SidecarTests(unittest.TestCase):
    def test_recognizer_keeps_one_english_session_warm(self):
        calls = []

        class FakeSession:
            def run(self, samples, **options):
                calls.append((list(samples), options))
                return types.SimpleNamespace(text="  hello world  ")

            def close(self):
                pass

        class FakeModel:
            def __init__(self, path, backend):
                calls.append((path, backend))
                self.capabilities = types.SimpleNamespace(
                    native_sample_rate=16_000, languages=("en",)
                )

            def session(self, n_threads):
                calls.append(("threads", n_threads))
                return FakeSession()

            def close(self):
                pass

        previous = sys.modules.get("transcribe_cpp")
        sys.modules["transcribe_cpp"] = types.SimpleNamespace(Model=FakeModel)
        try:
            with tempfile.NamedTemporaryFile() as model:
                model.write(b"gguf")
                model.flush()
                recognizer = sidecar.Recognizer()
                self.assertGreaterEqual(recognizer.load(model.name), 0)
                self.assertEqual(recognizer.load(model.name), 0)
                pcm = array.array("f", [0.25, -0.25]).tobytes()
                text, _millis = recognizer.transcribe(16_000, pcm)
                self.assertEqual(text, "hello world")
                self.assertEqual(
                    calls[-1][1], {"language": "en", "timestamps": "none"}
                )
        finally:
            if previous is None:
                sys.modules.pop("transcribe_cpp", None)
            else:
                sys.modules["transcribe_cpp"] = previous

    def test_recognizer_keeps_the_partial_transcript_when_decoding_hits_its_budget(self):
        class FakeOutputTruncated(Exception):
            def __init__(self, partial_result):
                super().__init__("generation budget reached")
                self.partial_result = partial_result

        outcomes = [
            FakeOutputTruncated(types.SimpleNamespace(text=" first words ")),
            FakeOutputTruncated(None),
        ]

        class FakeSession:
            def run(self, _samples, **_options):
                raise outcomes.pop(0)

            def close(self):
                pass

        class FakeModel:
            def __init__(self, _path, backend):
                self.capabilities = types.SimpleNamespace(
                    native_sample_rate=16_000, languages=("en",)
                )

            def session(self, n_threads):
                return FakeSession()

            def close(self):
                pass

        previous = sys.modules.get("transcribe_cpp")
        sys.modules["transcribe_cpp"] = types.SimpleNamespace(
            Model=FakeModel, OutputTruncated=FakeOutputTruncated
        )
        try:
            with tempfile.NamedTemporaryFile() as model:
                model.write(b"gguf")
                model.flush()
                recognizer = sidecar.Recognizer()
                recognizer.load(model.name)
                pcm = array.array("f", [0.25, -0.25]).tobytes()
                text, _millis = recognizer.transcribe(16_000, pcm)
                self.assertEqual(text, "first words")
                with self.assertRaises(sidecar.Refusal) as raised:
                    recognizer.transcribe(16_000, pcm)
                self.assertEqual(raised.exception.cls, "internal")
        finally:
            if previous is None:
                sys.modules.pop("transcribe_cpp", None)
            else:
                sys.modules["transcribe_cpp"] = previous

    def test_recognizer_keeps_verified_model_on_backend_failure(self):
        class FakeModelFileNotFound(Exception):
            pass

        class FakeModelLoadError(Exception):
            pass

        class FakeBackendError(Exception):
            pass

        class FailingModel:
            def __init__(self, _path, *, backend):
                self.backend = backend
                raise FakeBackendError("GPU unavailable")

        fake_module = types.SimpleNamespace(
            Model=FailingModel,
            ModelFileNotFound=FakeModelFileNotFound,
            ModelLoadError=FakeModelLoadError,
        )
        previous = sys.modules.get("transcribe_cpp")
        sys.modules["transcribe_cpp"] = fake_module
        try:
            with tempfile.NamedTemporaryFile() as model:
                model.write(b"gguf")
                model.flush()
                with self.assertRaises(sidecar.Refusal) as raised:
                    sidecar.Recognizer().load(model.name)
                self.assertEqual(raised.exception.cls, "internal")
                self.assertIn("runtime failed to load", str(raised.exception))
        finally:
            if previous is None:
                sys.modules.pop("transcribe_cpp", None)
            else:
                sys.modules["transcribe_cpp"] = previous

    def test_speaker_loads_the_voice_once_and_encodes_one_levelled_mp3(self):
        calls = []
        pcm = _int16(_speech_like(22_050, 2.0, peak=1.0))
        levelled = sidecar.level_speech(pcm, 22_050)
        self.assertNotEqual(levelled, pcm)

        class FakeVoice:
            config = types.SimpleNamespace(sample_rate=22_050)

            def synthesize(self, text):
                calls.append(("synthesize", text))
                return [types.SimpleNamespace(audio_int16_bytes=half) for half in (pcm[: len(pcm) // 2], pcm[len(pcm) // 2 :])]

        class FakePiperVoice:
            @staticmethod
            def load(path):
                calls.append(("load", path))
                return FakeVoice()

        class FakeEncoder:
            def __init__(self):
                self.settings = {}

            def set_bit_rate(self, value):
                self.settings["bit_rate"] = value

            def set_in_sample_rate(self, value):
                self.settings["in_sample_rate"] = value

            def set_channels(self, value):
                self.settings["channels"] = value

            def set_quality(self, value):
                self.settings["quality"] = value
                calls.append(("encoder", dict(self.settings)))

            def encode(self, pcm):
                calls.append(("encode", pcm))
                return b"mp3"

            def flush(self):
                return b"-end"

        fakes = {
            "piper_tts": types.SimpleNamespace(PiperVoice=FakePiperVoice),
            "lameenc": types.SimpleNamespace(Encoder=FakeEncoder),
        }
        previous = {name: sys.modules.get(name) for name in fakes}
        sys.modules.update(fakes)
        try:
            with tempfile.NamedTemporaryFile() as voice:
                voice.write(b"onnx")
                voice.flush()
                speaker = sidecar.Speaker()
                with self.assertRaises(sidecar.Refusal):
                    speaker.speak("before load")
                self.assertGreaterEqual(speaker.load(voice.name), 0)
                self.assertEqual(speaker.load(voice.name), 0)
                self.assertEqual(speaker.speak("Hello there."), b"mp3-end")
                self.assertEqual(
                    calls,
                    [
                        ("load", voice.name),
                        ("synthesize", "Hello there."),
                        ("encoder", {"bit_rate": 16, "in_sample_rate": 22_050, "channels": 1, "quality": 5}),
                        ("encode", levelled),
                    ],
                )
        finally:
            for name, module in previous.items():
                if module is None:
                    sys.modules.pop(name, None)
                else:
                    sys.modules[name] = module

    def test_provision_installs_every_model_and_reports_one_progress_total(self):
        gguf, onnx, config = b"unified-model", b"voice-weights", b"{}"
        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            served = root_path / "served"
            served.mkdir()
            for name, payload in (("model.gguf", gguf), ("voice.onnx", onnx), ("voice.onnx.json", config)):
                (served / name).write_bytes(payload)
            handler = functools.partial(_QuietHandler, directory=served)
            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            base = f"http://127.0.0.1:{server.server_port}"

            def pinned(name, payload):
                return {
                    "url": f"{base}/{name}",
                    "filename": name,
                    "size": len(payload),
                    "sha256": hashlib.sha256(payload).hexdigest(),
                }

            try:
                models = root_path / "models"
                provisioner = _ProgressProvisioner()
                provisioner.run(
                    {
                        "root": str(models),
                        "models": [
                            {"dir": str(models / "stt"), "marker": "stt\n", "files": [pinned("model.gguf", gguf)]},
                            {
                                "dir": str(models / "tts"),
                                "marker": "tts\n",
                                "files": [pinned("voice.onnx", onnx), pinned("voice.onnx.json", config)],
                            },
                        ],
                    },
                    7,
                )
                self.assertEqual((models / "stt" / "model.gguf").read_bytes(), gguf)
                self.assertEqual((models / "tts" / "voice.onnx").read_bytes(), onnx)
                self.assertEqual((models / "tts" / "voice.onnx.json").read_bytes(), config)
                self.assertEqual((models / "stt" / ".complete").read_text(), "stt\n")
                self.assertEqual((models / "tts" / ".complete").read_text(), "tts\n")
                total = len(gguf) + len(onnx) + len(config)
                self.assertTrue(all(event[2] == total for event in provisioner.events))
                self.assertEqual(provisioner.events[-1], ("verifying", total, total))
                self.assertEqual(list(models.glob(".partial-*")), [])
            finally:
                server.shutdown()
                thread.join()
                server.server_close()

    def test_provision_rejects_bad_digest_and_removes_partial(self):
        payload = b"wrong-model"
        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            served = root_path / "served"
            served.mkdir()
            (served / "model.gguf").write_bytes(payload)
            handler = functools.partial(_QuietHandler, directory=served)
            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                provisioner = _ProgressProvisioner()
                with self.assertRaisesRegex(sidecar.Refusal, "checksum mismatch"):
                    provisioner.run(
                        {
                        "root": str(root_path / "models"),
                        "models": [
                            {
                                "dir": str(root_path / "models" / "unified"),
                                "marker": "unused",
                                "files": [
                                    {
                                        "url": f"http://127.0.0.1:{server.server_port}/model.gguf",
                                        "filename": "model.gguf",
                                        "size": len(payload),
                                        "sha256": "0" * 64,
                                    }
                                ],
                            }
                        ],
                    },
                        8,
                    )
                self.assertEqual(list((root_path / "models").glob(".partial-*")), [])
            finally:
                server.shutdown()
                thread.join()
                server.server_close()

    def test_provision_rejects_changed_content_length_before_writing(self):
        payload = b"short-model"
        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            served = root_path / "served"
            served.mkdir()
            (served / "model.gguf").write_bytes(payload)
            handler = functools.partial(_QuietHandler, directory=served)
            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                provisioner = _ProgressProvisioner()
                with self.assertRaisesRegex(sidecar.Refusal, "download size changed"):
                    provisioner.run(
                        {
                        "root": str(root_path / "models"),
                        "models": [
                            {
                                "dir": str(root_path / "models" / "unified"),
                                "marker": "unused",
                                "files": [
                                    {
                                        "url": f"http://127.0.0.1:{server.server_port}/model.gguf",
                                        "filename": "model.gguf",
                                        "size": len(payload) + 1,
                                        "sha256": hashlib.sha256(payload).hexdigest(),
                                    }
                                ],
                            }
                        ],
                    },
                        9,
                    )
                self.assertEqual(list((root_path / "models").glob(".partial-*")), [])
            finally:
                server.shutdown()
                thread.join()
                server.server_close()

    def test_cancelled_provision_removes_partial_and_never_marks_complete(self):
        payload = b"x" * (2 * 1024 * 1024)
        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            served = root_path / "served"
            served.mkdir()
            (served / "model.gguf").write_bytes(payload)
            handler = functools.partial(_QuietHandler, directory=served)
            server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                model_dir = root_path / "models" / "unified"
                provisioner = _CancellingProvisioner()
                with self.assertRaisesRegex(sidecar.Refusal, "provision cancelled"):
                    provisioner.run(
                        {
                        "root": str(root_path / "models"),
                        "models": [
                            {
                                "dir": str(model_dir),
                                "marker": "unused",
                                "files": [
                                    {
                                        "url": f"http://127.0.0.1:{server.server_port}/model.gguf",
                                        "filename": "model.gguf",
                                        "size": len(payload),
                                        "sha256": hashlib.sha256(payload).hexdigest(),
                                    }
                                ],
                            }
                        ],
                    },
                        10,
                    )
                self.assertFalse((model_dir / ".complete").exists())
                self.assertEqual(list((root_path / "models").glob(".partial-*")), [])
            finally:
                server.shutdown()
                thread.join()
                server.server_close()

    def test_provision_lock_prevents_cross_process_partial_cleanup(self):
        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            models = root_path / "models"
            models.mkdir()
            active_partial = models / ".partial-other.gguf"
            active_partial.write_bytes(b"active")
            with (models / ".provision.lock").open("a+b") as lock:
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                provisioner = _ProgressProvisioner()
                with self.assertRaises(sidecar.Refusal) as raised:
                    provisioner.run(
                        {
                        "root": str(root_path / "models"),
                        "models": [
                            {
                                "dir": str(models / "unified"),
                                "marker": "unused",
                                "files": [
                                    {
                                        "url": "http://127.0.0.1:1/not-used",
                                        "filename": "model.gguf",
                                        "size": 1,
                                        "sha256": "0" * 64,
                                    }
                                ],
                            }
                        ],
                    },
                        11,
                    )
                self.assertEqual(raised.exception.cls, "busy")
                self.assertEqual(active_partial.read_bytes(), b"active")


if __name__ == "__main__":
    unittest.main()
