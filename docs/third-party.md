# Third-party notices

Every package ships one `THIRD-PARTY-LICENSES` file: the licence texts and
copyright notices of each Rust crate compiled into the app (`muxflow`) and the
helper (`muxflow-host`), and the licences of the fonts the GPUI app embeds. It sits at the
top of the Linux archive and is installed beside the binaries in
`lib/muxflow/`; on macOS it is `Muxflow.app/Contents/Resources/THIRD-PARTY-LICENSES`,
inside the signed bundle. The file covers every platform, so the release also
attaches it as `THIRD-PARTY-LICENSES` for the helpers it publishes separately.

`release/third-party-licenses.mjs` writes it at package time from `Cargo.lock`,
so it is never stale. It runs `cargo-about` 0.9.3 (configured by
`release/about.toml`) once for the app and once for the helper, since it scans
one root crate at a time. It fails if a crate's licence cannot be determined.
Where a crate offers Apache-2.0, that text is shipped. Missing packaged notices
are recovered from pinned upstream revisions in `release/licenses`, with their
sources and checksums in `release/license-notices.json`. The generator refuses
an unrecorded version or a changed notice. Seahash publishes an MIT
declaration without a copyright notice; its exact declaration accompanies the
standard MIT text, with no invented attribution. The Rust standard
library, which every binary includes, is named in the file's header. The packages' `verify-package.sh` scripts refuse a
package without the file. Install `cargo-about` with
`cargo install --locked --features cli cargo-about@0.9.3`.

The patched `gpui-pre-linux` backend omits its KDE blur fallback and the
`wayland-protocols-plasma` dependency. Muxflow uses opaque windows; normal
Wayland/X11 support and standard background effects are retained. The package
notice generator rejects a shipped graph that brings those bindings back.

The bundled JetBrains Mono fonts are licensed under the SIL Open Font License
1.1. Their license texts are in `apps/desktop-gpui/assets/fonts/LICENSE-JetBrainsMono.txt`,
`assets/fonts/LICENSE.txt` and `apps/mobile/assets/fonts/LICENSE.txt`.

The desktop app also bundles the Inter fonts, licensed under the SIL
Open Font License 1.1. Their license text is in
`apps/desktop-gpui/assets/fonts/LICENSE-Inter.txt` and
`assets/fonts/LICENSE-Inter.txt`.

The xterm patch under `patches/` modifies `@xterm/xterm`, which uses the MIT
license; its copyright notice and license text are
retained under `patches/licenses/`.

The Android app's Talk bundles the [Silero VAD](https://github.com/snakers4/silero-vad)
speech detection model (`silero_vad.onnx`, 2.2 MB, MIT), which it runs on the
phone with [ONNX Runtime](https://github.com/microsoft/onnxruntime) (MIT). The
model's license and copyright notice are in
`apps/mobile/modules/muxflow-talk/LICENSE-silero-vad.txt`.

Voice setup downloads the `cohere-transcribe-2.0-nano-Q8_0.gguf` model from the
[Handy conversion](https://huggingface.co/handy-computer/cohere-transcribe-2.0-nano-gguf).
Model weights are not included in this repository. The conversion card and the
[upstream Cohere model card](https://huggingface.co/CohereLabs/cohere-transcribe-2.0-nano)
both license the weights
[Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0).

Voice setup also downloads the Piper voice `en_US-hfc_male-medium` from
[rhasspy/piper-voices](https://huggingface.co/rhasspy/piper-voices). It was
trained on the [Hi-Fi-CAPTAIN](https://ast-astrec.nict.go.jp/en/release/hi-fi-captain/)
dataset (NICT) and is licensed
[CC BY-NC-SA 4.0](https://creativecommons.org/licenses/by-nc-sa/4.0/): free
for non-commercial use, with attribution, under the same license. The voice
is not included in this repository.

The host's voice runtime is installed by uv at run time and is not part of
Muxflow's code or binaries: `transcribe-cpp`, `piper-tts` (GPL-3.0, which
bundles eSpeak NG) and `lameenc` (LGPL-3.0, LAME).
