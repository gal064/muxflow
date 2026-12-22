# Continuous integration and versions

`.github/workflows/ci.yml` is the merge gate, and its `ci-ok` job is the one
required check. It runs on every pull request and every push to `main`, on
Linux only, in about three minutes. It uses no secrets and holds only checks that
are deterministic on a hosted runner: the privacy scan, version agreement,
formatting, warning-free Clippy, the Rust workspace tests (a host leg, a
desktop leg and the desktop app's offscreen frame test side by side, our
crates built unoptimized), the test-only crates outside the workspace, a
bounded parser fuzz smoke, the TypeScript checks and tests, committed
generated code, and the voice sidecar contracts.

`.github/workflows/ci-full.yml` holds the Rust tests on macOS, too slow and too
exposed to hosted macOS capacity for the gate. A release runs it after the
macOS package and the draft waits for it. It also runs nightly on main, which
keeps the macOS Rust cache a release restores (a tag can read only main's
caches) and reports a macOS-only break the day it lands. Its nightly run also
builds the macOS package unsigned, which keeps the cache of the release's
package build warm and catches a packaging break before a release. Run it by
hand from the Actions tab before tagging if a change touches macOS-only code.
The release builds every package beside the CI gate, opens the installed Linux
x86-64 package in an X window and launches the signed Mac app from its bundle,
and drafts the release once the gate, the macOS tests and the packages pass.
Every check a release runs holds back what it tests; a check that cannot pass
reliably is fixed or deleted, not reported and ignored. The gate retries a
failed Rust test once, and a test that passes only on the retry gets a "Flaky
test" warning on the run and the pull request: fix it, do not raise the retry
count. When GitHub cancels a release job because no macOS runner was free,
`rerun-on-capacity.yml` reruns the failed jobs, at most twice.

The Docker SSH suites, the transfer and scale matrices, performance, and
packaged desktop journeys are in neither; they are the manual release-candidate
gates listed below.

The desktop app, the host helper and the mobile app share one `X.Y.Z` version.
Change it only with `release/set-version.sh X.Y.Z [IOS_BUILD_NUMBER]`, which rewrites every copy
and derives the Android `versionCode` as `major*10000 + minor*100 + patch`;
`release/check-version.sh` verifies them. The wire protocol version in
`crates/protocol` is independent.

For each new iOS binary intended for upload, pass a new explicit build number:
`release/set-version.sh X.Y.Z IOS_BUILD_NUMBER`. The integer must increase
(1–9999); omitting it preserves the recorded number for local version changes. Every
tag ending in `-ios` or `-ios-internal` uploads iOS, so it requires a fresh build number.
Ordinary tags skip iOS and can leave its build number unchanged. Reuse the exact existing artifact when retrying an upload. iOS
marketing versions follow the shared version, but installed phones update
independently through TestFlight. The unsigned simulator workflow proves
neither signing nor availability to testers. It runs only by hand (the `ios`
workflow with `testflight` off) and no release waits for it: on a hosted Mac its
UI flows passed under half the time and took one to two hours. The TestFlight
upload waits for the native SSH contract, which runs first in a job of its own,
without the signing secrets.

When a host or wire change affects the phone, ship the matching Android and
iOS apps with the host. Choose a tag that ships iOS and verify its build is
available in the selected Apple distribution channel before publishing the
GitHub release. The desktop draft can appear while the iOS job is still running.
Recover accepted uploads using the retained IPA or distribution action.

Bump the protocol major only when a phone that is not updated yet cannot work
with the new host. Include the refusal and update instructions in the release
notes when the major changes. See [the iOS plan](mobile/ios-plan.md) for readiness gates.

# Publishing a release

`.github/workflows/release.yml` builds every downloadable artifact from a
pushed version tag and leaves them in a draft GitHub Release:

| Tag example | iOS upload and distribution | GitHub release |
|---|---|---|
| `v0.1.14` | Skip iOS | Muxflow 0.1.14 (stable draft) |
| `v0.1.14-ios` | Upload, assign internal testers, submit external Beta review | Muxflow 0.1.14 (stable draft) |
| `v0.1.14-ios-internal` | Upload and assign internal testers only | Muxflow 0.1.14 (stable draft) |
| `v0.1.14-rc.1` | Skip iOS | Muxflow 0.1.14-rc.1 (prerelease draft) |
| `v0.1.14-rc.1-ios` | Upload, assign internal testers, submit external Beta review | Muxflow 0.1.14-rc.1 (prerelease draft) |
| `v0.1.14-rc.1-ios-internal` | Upload and assign internal testers only | Muxflow 0.1.14-rc.1 (prerelease draft) |

The `-ios` and `-ios-internal` suffixes are only a switch that says "do iOS as
well". They are never part of the release's name: a release is Muxflow X.Y.Z
(or X.Y.Z-rc.N), whichever switch built it, and is never called an iOS release.
All six tags still build Linux, macOS, and Android packages, and the switch
does not make a stable version a prerelease.
Unsupported tag formats fail before any build or upload.
Choose one stable tag variant for each product version; do not publish both
`vX.Y.Z` and `vX.Y.Z-ios` for the same version. To promote a build already
uploaded internally, use the distribution action instead of another release tag.

1. Run `release/set-version.sh X.Y.Z` for a release without iOS, or pass a fresh
   `IOS_BUILD_NUMBER` for either iOS tag. Open a pull request, and merge it once CI
   passes.
2. Tag the merged commit and push the tag:
   `git tag vX.Y.Z && git push origin vX.Y.Z`. Append `-ios` or `-ios-internal`
   when the release should also upload iOS. For example, release 0.1.14 with
   an external iOS upload after build 3 can use `release/set-version.sh 0.1.14 4`, followed by
   `git tag v0.1.14-ios && git push origin v0.1.14-ios` after merging.
3. Stable releases stop unless the tagged commit is on `main` and the tree's
   version matches the tag. It then reruns the CI gate beside the package
   builds; the draft waits for both. The signing secrets
   live in the `release` environment, which only `v*` tags can use; a ruleset
   lets only the repository admin create, move or delete those tags.
4. The Linux x86-64 and ARM64 packages are built natively on their own runners.
   Beside them, the macOS job builds, signs, notarizes and verifies the DMG
   (ad-hoc signed while the Apple secrets are absent) and exports the app's
   signed helper. Each package carries only its own helper; publishing
   attaches all three to the release (see Remote helpers below). The
   Android job builds the APK for the ARM ABIs only (armeabi-v7a and
   arm64-v8a; no phone needs x86) with the release key and
   checks its certificate against `apps/mobile/release-cert.sha256`.
   For either iOS suffix, the iOS job signs and uploads an IPA using the `ios-testflight` environment,
   waits for valid Apple processing and assigns it to the internal TestFlight
   group. For `-ios`, it then submits the processed build to the external Beta
   group using the saved app-level review information and What to Test notes.
   Update `release/ios/what-to-test.txt` with the release's testing focus before
   tagging. Its initial notes cover SSH, terminal scrolling, files and reconnecting;
   a manually dispatched iOS workflow can supply different notes. The IPA and
   digest remain in Actions artifacts; iOS installs through TestFlight.
   `-ios-internal` stops after internal assignment. Promote that same uploaded
   build later with **Distribute TestFlight build**, choosing `external` and
   providing What to Test. Do not push another iOS tag to re-upload the same
   build number; see [TestFlight releases](mobile/testflight.md).
5. A draft release named Muxflow X.Y.Z (or X.Y.Z-rc.N) appears with the DMG, both Linux tarballs, the APK,
   the remote helpers and `helpers.json`,
   `install.sh` (the one-line Linux and macOS installer, from `release/get.sh`),
   `muxflow-SKILL.md` (the agent skill the installer offers, from
   `skills/muxflow/SKILL.md`), `SHA256SUMS`, and `latest.json`. Its notes start with the install
   instructions in `release/release-notes.md`, followed by the generated
   changelog.
6. Review the draft: install each artifact and run the manual checks below.
   Then press Publish.

`latest.json` is the manifest the desktop and Android apps poll for updates:
`{"version": "X.Y.Z", "tag": "<exact tag>", "url": "<release page>"}`. The apps read it through
`releases/latest/download/latest.json`, which never resolves to a draft or a
pre-release. So the red "Update" pill appears only once a release is
published. The installer uses the exact `tag`, including an iOS suffix;
package filenames and the app's version keep the base `X.Y.Z`.
The Android app downloads `releases/latest/download/muxflow-X.Y.Z-android.apk` when the
pill is tapped and hands it to the system installer, so keep that asset name stable.
On the desktop, the pill runs `install.sh` and relaunches; a copy outside the
default install location opens the release page instead.

### Remote helpers

The release attaches each SSH host helper as `muxflow-host-X.Y.Z-<target>.gz`
for `linux-x86_64`, `linux-aarch64` and `macos-aarch64`, and `helpers.json`:
`{"schema": 1, "tag", "version", "protocolMajor", "helpers": {"<target>":
{"asset", "sha256", "size"}}}`. The digest and size are the helper's, before
gzip, and each helper is byte for byte the one in its package: the Linux
packages' `muxflow-host` and the DMG's signed sidecar. `release/helpers-manifest.mjs`
writes them. A desktop installing onto a host of another OS or architecture
downloads that host's helper from the tag it was built from, which the release
jobs bake in as `MUXFLOW_RELEASE_TAG` ([`remote-host.md`](remote-host.md#helpers-for-hosts-of-another-kind)).

A draft's files cannot be downloaded, so before pressing Publish a draft build
can install only onto hosts of its own kind, unless
`ADE_HOST_HELPER_<TARGET>_PATH` names a helper (such as one extracted from the
draft's other package). To check a draft's helpers before
publishing, serve its `helpers.json` and `.gz` files from a local directory and
start a desktop built from the same tag with `MUXFLOW_HELPER_RELEASE_URL`
pointing at it. After publishing, install onto one host of another kind (for
example Mac → Linux) to confirm the published files download. Every published release, prereleases included, keeps
its helpers and `helpers.json` at a fixed URL that desktops built from that tag
download from, so do not delete or replace them. The release also attaches
`THIRD-PARTY-LICENSES`, the notices that cover the separately published helpers.
Tags containing `-rc.N` build from a tree versioned `X.Y.Z` and are drafted as
prereleases. RC tags, with or without an iOS suffix, may point to a branch commit without merging it to `main`.
Other tags still require a commit on `main`; CI, version checks, signing,
artifact verification, and the admin-only tag rule apply to RCs too.

To cut a branch RC, set the branch's version with `release/set-version.sh X.Y.Z`,
adding a fresh `IOS_BUILD_NUMBER` only when uploading iOS,
commit it, push the branch, then tag that commit with `vX.Y.Z-rc.N` and push the
tag. Add `-ios` or `-ios-internal` to the RC tag when needed. Review the generated draft and publish it as a pre-release for direct
downloads. This repository is public, so a published RC is public too. It does
not replace the stable release or trigger the apps' stable update prompt.
Once the stable release ships, desktop and Android RC builds offer it even
when the numeric version is unchanged. iOS testers update through TestFlight.

Install a published RC with the same Linux/macOS installer as production,
pinning its release tag:

```sh
curl -fsSL https://github.com/gal064/muxflow/releases/download/vX.Y.Z-rc.N/install.sh | MUXFLOW_VERSION=vX.Y.Z-rc.N bash
```

`MUXFLOW_VERSION` accepts stable versions and `X.Y.Z-rc.N`, optionally followed
by `-ios` or `-ios-internal`, with or without a leading `v`.
The installer downloads from that exact tag; package filenames
use the base `X.Y.Z` version. Without a pin it installs the latest stable
release. Quit and reopen the desktop after installing. For SSH hosts, use
Settings → Check helper → Upgrade helper to deploy the release's helper to the
host.

Linux dependency downloads retry transient failures three times, use 30-second
connection/data timeouts, and have a 15-minute step limit. Failed package-index
updates stop the job rather than continue with incomplete indexes.

The release's Android job reads Gradle's downloaded plugins and libraries from
a cache that only `main` saves: the nightly `ci-full` run builds the release APK
with a throwaway key to fill it. A dependency the cache lacks is downloaded, and
a failed download gets one more try.

Android builds always print Gradle stack traces. CI uses two Gradle workers,
a 4 GiB heap and 1 GiB metadata budget, and running out of memory ends the
build instead of hanging it; generated local project settings remain
unchanged. Release logs include build resource usage and, on failure, disk,
RAM, Gradle daemon output and kernel diagnostics. Build and certificate-check
failures stop publication; the keystore is removed even when the build fails.

The `release` environment holds these secrets:

| Secret | Contents |
|---|---|
| `MUXFLOW_MACOS_CERTIFICATE_P12_BASE64`, `MUXFLOW_MACOS_CERTIFICATE_PASSWORD` | Optional. The Developer ID Application certificate, exported as `.p12`; with it and the rows below, the DMG is signed and notarized |
| `MUXFLOW_MACOS_SIGNING_IDENTITY` | `Developer ID Application: Name (TEAMID)` |
| `MUXFLOW_APPLE_TEAM_ID` | The team ID |
| `MUXFLOW_NOTARY_KEY_P8_BASE64`, `MUXFLOW_NOTARY_KEY_ID`, `MUXFLOW_NOTARY_ISSUER` | An App Store Connect API key with Developer or App Manager access (currently the shared App Manager key) |
| `MUXFLOW_ANDROID_KEYSTORE_BASE64`, `MUXFLOW_ANDROID_KEYSTORE_PASSWORD`, `MUXFLOW_ANDROID_KEY_ALIAS`, `MUXFLOW_ANDROID_KEY_PASSWORD` | The Android release keystore |

# Linux internal release

## Architectures and artifacts

`release/linux/build-package.sh` creates a deterministic rootless archive for
the requested architecture. The archive contains the GPUI desktop (installed
as `bin/muxflow`), a Debian 12
baseline remote helper, desktop integration, installer/uninstaller, and a
SHA-256 manifest. Docker is required for the conservative helper build unless a
separately verified `ADE_HOST_BINARY_OVERRIDE` is supplied. Both package
scripts also need `cargo-about` 0.9.3 for the licence notices
(`cargo install --locked --features cli cargo-about@0.9.3`; see
`docs/third-party.md`). The desktop builds
on ubuntu-24.04 (glibc 2.39, which `verify-package.sh` enforces) with
`pkg-config libxkbcommon-x11-dev libasound2-dev libfontconfig-dev` installed. At run time it needs
`libxkbcommon-x11-0`, `libasound2t64` and `libvulkan1` plus a Vulkan driver.

```sh
SOURCE_DATE_EPOCH=1704067200 release/linux/build-package.sh x86_64
release/linux/verify-package.sh tmp/release/muxflow-*-linux-x86_64.tar.gz
```

On a machine with a newer glibc than the release runner, `verify-package.sh`
refuses the desktop on purpose. For a local build, run
`release/linux/build-and-install.sh`: it builds the package and installs it
into `~/.local` (or `ADE_INSTALL_PREFIX`) without that check.

ARM64 is built natively on an ARM64 runner with the same packages. Building it
on another host uses `aarch64-unknown-linux-gnu` and requires the Rust target,
an ARM64 linker, and ARM64 copies of the libraries above. If those are absent,
the script exits 69 with an `ARM64_BLOCKER` message. Until a verified artifact
exists, ARM64 remains an unverified release lane; an x86-only environment must
never relabel x86 output.

## Reproducibility

Set `SOURCE_DATE_EPOCH` to a fixed release epoch. The package uses sorted paths,
fixed mtimes, numeric ownership, deterministic gzip headers, Rust path remapping,
and an internal file manifest. `tests/release/run-package.sh` builds
from two different checkout and target paths, requires identical archive
digests, runs the packaged helper on Debian 12, and then exercises confined
clean install, upgrade, rollback, and uninstall from an isolated home/prefix.

## Manual Linux package checklist

1. Capture the exact source-tree digest and package version.
2. Run `pnpm test:release` and the bounded `pnpm test:release:matrix`.
3. Run `pnpm test:release:heavy` for a release candidate.
4. Run packaged `cua-virtual-driver` release journeys.
5. Build twice and compare x86-64 package digests.
6. Build/test ARM64 natively, or record the exact unavailable-runner blocker.
7. Manually exercise the packaged Linux app and verify clean install, core use,
   upgrade, uninstall, hook lifecycle, and diagnostics.
8. Confirm no test containers, tmux servers, daemons, SSH masters, or CUA
   sessions remain; retain only evidence under ignored `tmp`.

The Linux package is not code-signed; its integrity comes from the published
SHA-256 sums.

# macOS release

Run `release/macos/build-package.sh` on an Apple-Silicon Mac with Xcode,
Node 24, Rust 1.97.1, cargo-about 0.9.3 and uv. The script creates an arm64 `.app`
and DMG with the native Mach-O helper and runs format/architecture/package
verification. A local build has no release to download Linux helpers from; see
[`remote-host.md`](remote-host.md#helpers-for-hosts-of-another-kind) to install
onto a Linux host from it. Use `release/macos/install.sh` for a
transactional install or upgrade into `/Applications` and
`release/macos/uninstall.sh` for confined removal. With no argument the
installer publishes the bundle it just built and then deletes that build copy,
so macOS cannot launch it in place of the installed app;
`ADE_MACOS_APPLICATIONS_DIR="$HOME/Applications"` selects a rootless per-user
install instead.

Signing is chosen by `MUXFLOW_MACOS_SIGNING_IDENTITY` (see `.env.example`):

- Unset: an ad-hoc seal. Native services such as notifications can identify
  the bundle, but it carries no publisher trust and Gatekeeper rejects a
  quarantined copy. This is the local development build.
- A `Developer ID Application` identity from the keychain, with the App Store
  Connect API key in `MUXFLOW_NOTARY_KEY_PATH`, `MUXFLOW_NOTARY_KEY_ID` and
  `MUXFLOW_NOTARY_ISSUER`, and the team in `MUXFLOW_APPLE_TEAM_ID`: the helper
  and then the app are signed with the hardened runtime and a secure
  timestamp, the app is notarized and stapled, and the DMG is then signed,
  notarized and stapled too. `verify-package.sh` then requires the pinned
  team, the hardened runtime and timestamp on both Mach-O binaries, Gatekeeper
  acceptance and a stapled ticket.

Published releases currently use the ad-hoc seal. The Developer ID path is
ready but unexercised until the Apple credentials exist; adding them to the
`release` environment is all it takes.

No entitlements are requested: the app loads no unsigned code and does not JIT,
and the desktop does not use the microphone. The
package remains `APPLE_SILICON_ONLY`.
