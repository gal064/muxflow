# Muxflow Mobile — design document

Status: Android implemented; iOS extension approved in [ios-plan.md](ios-plan.md).
Owner: Maintainer. Shared product behavior below applies to both platforms;
Android native details remain the reference for Android. The iOS plan owns
iOS lifecycle, permissions, transport, distribution and device acceptance gates.

This document is written to be executed literally. Every screen, request,
string, and state transition is spelled out. Where the document says
"verify against X", the engineer runs or reads X before relying on the
statement. Where a decision is not in this document, choose the option
that touches the least code and write the decision down in
`docs/mobile/decisions.md`.

---

## 1. Summary

Muxflow Mobile is an Android/iOS app that connects to an existing Muxflow host
over SSH, exactly the way the desktop does, and lets you:

1. see which agents (Codex / Claude Code) exist and whether any of them are
   blocked waiting for you;
2. open an agent's terminal, read what it is doing, and type a short reply;
3. browse the files under that agent's working directory and read Markdown
   files (plans, notes) rendered nicely;
4. get an Android notification when an agent becomes **blocked** or
   **completes**, even when the app is in the background;
5. start a new agent the way you would in a terminal: open a new shell
   window in an existing workspace and type `claude` or `codex`. The app
   has no agent launcher of its own; every tmux window is an interactive
   terminal (§9.4 → §9.5), and one row creates a fresh window.

That is the whole product for v1.

### Non-goals (do not build these)

- Split panes, pane layout, zoom, resizing tmux, creating/renaming/closing
  sessions, windows, or panes.
- Creating workspaces (tmux sessions); any agent launcher UI; resuming or
  renaming agents; installing agent hooks; installing or upgrading the
  `muxflow-host` helper.
- Editing files, creating files, uploads, downloads, Git of any kind.
  Text only, in both directions: the terminal accepts typed/pasted **text**
  and nothing else — no image paste, no file share-sheet target, no
  terminal upload (`OPERATION_PREPARE_TERMINAL_UPLOAD` and friends are never
  sent), no saving remote files to the phone.
  *Deviation (voice mode, §9.11, 2026-09):* the phone also records speech and
  plays back synthesized replies. What crosses into the terminal is still
  text: the host returns a one-line transcript and the phone types it with
  the ordinary `TERMINAL_INPUT`; the reply audio is a push the phone only
  plays. No file transfer, no share target, no saving.
- Multiple simultaneous hosts. One host is connected at a time.
- Push notifications in the first iOS client milestone. Android notifications
  use its long-lived SSH connection. iOS background alerts are a separate
  proposed milestone; see `ios-plan.md` for scope and release decisions.
- A full soft-keyboard terminal emulator experience (no ctrl/alt modifier
  keyboard or general pointer/button input). A text field plus the key chips is
  the entire typing surface. Terminal-specific touch is limited to scrolling,
  link/path taps, and explicit selection/Copy. A swipe over an alternate-screen
  TUI is translated to its wheel input so its own history remains reachable; it
  does not turn the terminal WebView into a general input field.

---

## 2. Decisions that are fixed

| # | Decision | Why |
| --- | --- | --- |
| D1 | Transport is **SSH** from the phone, running `$HOME/.local/bin/muxflow-host bridge --stdio` on the host, identical to the desktop. No new host code, no TCP listener. | Reuses the existing daemon, protocol, hooks and security model. The user already uses SSH from the phone (Termux) and it works. |
| D2 | Stack: **Expo (React Native) + TypeScript**, using a native development build (not Expo Go). The custom SSH Expo module uses Kotlin/SSHJ on Android and an Apple transport adapter on iOS. | Screens and protocol logic remain shared; platform byte transports stay native. |
| D3 | Terminal rendering: **xterm.js inside a `react-native-webview`**, fed the same byte stream the desktop feeds its xterm. | The host already produces xterm-ready bytes (seed + output). Re-implementing a VT parser natively is out of scope. |
| D4 | Markdown rendering: `marked` + `DOMPurify` inside a WebView, importing `renderSafeMarkdown` from `@muxflow/markdown`, shared with desktop. | One sanitiser owner and identical rendering rules; change the shared package instead of maintaining copies. |
| D5 | Protocol messages are decoded with `@bufbuild/protobuf` code generated from `crates/protocol/proto/envelope.proto`. The `.proto` file is the only source of truth; never hand-write message shapes. | The desktop and host both generate from this file. |
| D6 | Opening a phone or desktop terminal claims sizing for its exact tmux window; the latest client claim wins. When the app becomes inactive or the terminal screen closes, it sends `YIELD_TERMINAL_SIZING`; the host puts that control client in `ignore-size` while keeping the SSH connection and notifications alive. Returning to the terminal claims that window again, even at unchanged dimensions. The desktop retains its existing resize behavior on input and layout changes. | A phone in a pocket cannot keep a desktop window at phone width when the desktop switches tabs. The phone regains its size when the user returns to it. |
| D6b | The terminal is the control plane, for v1 and beyond. No transcript parsing, screen scraping, or keystroke choreography behind buttons. A future read-only "Conversation" view (for voice or skimming) would tail the agents' own transcript files through the file service — reading, never controlling. | Earlier agent tools ended up with the terminal as the default and tens of thousands of lines of fragile per-vendor keystroke logic around their structured views. |
| D7 | Attention state (`seen_generation`) is shared with the desktop through the host. Opening an agent on the phone clears its badge on the desktop and vice-versa. | It is free: the host already owns this state. |
| D8 | Offer SSH `none` first, then Ed25519 public-key authentication if a key exists. Store keys natively in Android-encrypted storage or iOS Keychain. Host-key trust uses fingerprint confirmation on both platforms. | Tailscale SSH works without a phone key; ordinary SSH uses keys. No password authentication. |
| D9 | Android uses a foreground service with a persistent connection notification. Initial iOS support tears down and reconnects on foreground; background APNs alerts are a separate milestone. | iOS suspension cannot be bypassed with Android's service/timer design. See `ios-plan.md` for lifecycle and foreground notification policy. |
| D10 | Package/app id: `dev.muxflow.mobile`. App display name: `Muxflow`. Source lives in this repository under `apps/mobile`. | One repo, one `.proto`, one release process. |

---

## 3. Architecture

```
┌──────────────────────────── phone ────────────────────────────┐
│  React Native (TypeScript)                                     │
│  ┌──────────┐ ┌─────────────┐ ┌──────────┐ ┌────────────────┐  │
│  │ screens  │ │ store       │ │ protocol │ │ notifications  │  │
│  │ (expo-   │ │ (zustand)   │ │ client   │ │ (expo-notif.)  │  │
│  │ router)  │ │             │ │ (§7)     │ │                │  │
│  └────┬─────┘ └──────┬──────┘ └────┬─────┘ └───────┬────────┘  │
│       │ WebView      │             │ bytes         │            │
│  ┌────┴─────┐        │      ┌──────┴───────┐       │            │
│  │ xterm.js │        └──────┤ MuxflowSsh   ├───────┘            │
│  │ marked   │               │ Expo Module  │ (Kotlin, sshj)     │
│  └──────────┘               └──────┬───────┘                    │
│                      Foreground service keeps process alive     │
└────────────────────────────────────┼────────────────────────────┘
                                     │ SSH (port 22), exec channel
┌────────────────────────────────────┼─────────────── host ───────┐
│  $HOME/.local/bin/muxflow-host bridge --stdio                    │
│         │ private Unix socket                                   │
│  muxflow-host daemon  ──  tmux control mode  ──  tmux server    │
│         ▲ hooks (Codex / Claude Code lifecycle)                 │
└─────────────────────────────────────────────────────────────────┘
```

Facts about the host side the engineer must not re-derive (read
`apps/host/src/main.rs`, `apps/host/src/bridge.rs`,
`crates/desktop-core/src/connection/transport.rs` to confirm):

- The desktop runs, over SSH, exactly the command string
  `$HOME/.local/bin/muxflow-host bridge --stdio`. The bridge connects to the
  daemon's Unix socket, **auto-starting the daemon if it is not running**,
  and pumps stdin/stdout to it. Stdin closing tears the connection down.
- The desktop's ssh options are `-T`, `-o BatchMode=yes`,
  `-o ServerAliveInterval=15`, `-o ServerAliveCountMax=3`,
  `-o ConnectTimeout=10`, `-o IPQoS=lowdelay`. Instead of SSH compression,
  the desktop asks the host to deflate its side of the connection
  (`ClientHello.accept_stream_compression`). The phone reproduces the
  keepalive (15 s, 3 misses) and the connect timeout through sshj settings,
  and still asks sshj for compression. Both phone platforms also request
  host DEFLATE on control connections. The plain ServerHello selects the
  decoder for subsequent bytes, including any in the same transport read.
- The helper must already be installed by the desktop. The phone does not
  install it.
- The executable stays at `$HOME/.local/bin/muxflow-host`. Its one production
  Unix socket is `/tmp/muxflow-<uid>/host.sock` on Linux and macOS, independent
  of XDG/TMPDIR shell variables. Durable agent state, pins, ordering and queued
  hook events live under `$HOME/.local/state/muxflow` on Linux and
  `$HOME/Library/Application Support/dev.muxflow.desktop` on macOS.
- File bodies are served only on a **bulk connection** — a second
  `bridge --stdio` exec channel handshaken with `bulkConnection: true`
  (§11.1). The control channel refuses `OPEN_FILE_STREAM` with
  `bulk_connection_required` (`apps/host/src/service/requests/operation_policy.rs`,
  `Lane::Bulk`). The native module therefore has to open two exec channels on
  one SSH session.

---

## 4. Repository layout

```
apps/mobile/
  app.json                      Expo config (name "Muxflow", android.package "dev.muxflow.mobile")
  package.json                  name "@muxflow/mobile"
  tsconfig.json
  babel.config.js
  eas.json                      profiles: development, preview (apk), production (aab)
  app/                          expo-router routes (§9 lists each file)
  src/
    protocol/
      gen/                      GENERATED by `pnpm --filter @muxflow/mobile protocol:gen`; committed
      framing.ts                4-byte length prefix encode/decode (§7.1)
      HostConnection.ts         the connection state machine (§7)
      requests.ts               typed builders for every Request this app sends (§7.5)
      credit.ts                 terminal output credit accounting (§7.7)
    ssh/
      MuxflowSsh.ts             TS facade over the native module
    store/
      hostsStore.ts             saved hosts, key pair, trusted host keys
      sessionStore.ts           topology + agents + connection state for the connected host
      selectors.ts              copied logic from apps/desktop/src/features/agents/selectors.ts where noted
    features/
      agents/
      workspaces/
      terminal/
      files/
      notifications/
    ui/
      tokens.ts                 shared palette imports; mobile metrics and typography (§10)
      components/
    webview/
      terminal/                 static bundle: index.html + xterm.js (built by scripts/build-webview.mjs)
      markdown/                 static bundle: index.html + marked + DOMPurify
  modules/
    muxflow-ssh/                Expo Module (Kotlin) — §6
      expo-module.config.json
      android/
        build.gradle
        src/main/java/dev/muxflow/ssh/
          MuxflowSshModule.kt
          SshSession.kt
          ConnectionService.kt   (foreground service)
          KeyStore.kt
  scripts/
    build-webview.mjs           bundles the two WebView pages into assets
  assets/
    fonts/JetBrainsMono-Regular.ttf, JetBrainsMono-Bold.ttf (copy from assets/fonts, convert woff2→ttf)
```

Add `apps/mobile` to `pnpm-workspace.yaml`. Do **not** add it to the root
`pnpm build`/`pnpm check` scripts yet; add separate root scripts
`mobile:dev`, `mobile:check`, `mobile:test`, `mobile:apk`.

---

## 5. Toolchain and versions

Pin exact versions in `package.json` and `build.gradle`; the versions below
are the ones to start from. If a newer stable exists on the day work
starts, use it and record it in `docs/mobile/decisions.md`.

| Component | Version / choice |
| --- | --- |
| Node | 24 (same as repo) |
| pnpm | 11 (same as repo) |
| Expo SDK | latest stable at start of work; **development build**, `expo-dev-client` |
| React Native | the version bundled with that Expo SDK |
| expo-router | version bundled with that Expo SDK |
| react-native-webview | latest compatible with the SDK |
| zustand | 5.x |
| @bufbuild/protobuf, @bufbuild/protoc-gen-es, @bufbuild/buf | latest 2.x |
| expo-notifications | version bundled with the SDK |
| expo-secure-store | version bundled with the SDK (stores the private key and host tokens) |
| expo-clipboard | version bundled with the SDK |
| @xterm/xterm | 6.0.0 (same as desktop) |
| @xterm/addon-fit | 0.11.0 (same as desktop) |
| marked | 18.0.9 (same as desktop) |
| dompurify | 3.4.13 (same as desktop) |
| Android minSdk / targetSdk | 26 / latest the SDK supports |
| Kotlin | version bundled with the Expo SDK's Android template |
| sshj (`com.hierynomus:sshj`) | 0.40.0 or latest |
| Bouncy Castle (`org.bouncycastle:bcprov-jdk18on`) | version sshj declares; needed for ed25519 |
| EdDSA (`net.i2p.crypto:eddsa`) | 0.3.0 (sshj's ed25519 dependency) |

Build commands (all from `apps/mobile`):

```
pnpm install
pnpm protocol:gen          # buf generate ../../crates/protocol/proto → src/protocol/gen
pnpm webview:build         # bundles the two WebView pages
pnpm android               # expo run:android (dev build on a connected device/emulator)
pnpm check                 # tsc --noEmit
pnpm test                  # vitest
pnpm apk                   # eas build --platform android --profile preview --local
```

`pnpm protocol:gen` must be run after any change to `envelope.proto`; CI
fails if `src/protocol/gen` is out of date (`git diff --exit-code`).

---

## 6. Native module: `muxflow-ssh` (Kotlin, sshj)

The module is deliberately dumb: it opens an SSH exec channel and moves
bytes. It knows nothing about the protocol.

### 6.1 TypeScript API (`src/ssh/MuxflowSsh.ts`)

```ts
export interface SshTarget {
  host: string;          // hostname or IP, as typed by the user
  port: number;          // default 22
  user: string;
}

export type SshEvent =
  | { type: "hostKey"; connectionId: string; algorithm: string; fingerprintSha256: string } // emitted only when the key is not yet trusted
  | { type: "connected"; connectionId: string }
  | { type: "data"; connectionId: string; base64: string }          // stdout bytes from the remote command
  | { type: "stderr"; connectionId: string; text: string }          // stderr text, utf-8, for diagnostics only
  | { type: "closed"; connectionId: string; exitCode: number | null; reason: string };

export interface MuxflowSsh {
  generateKeyPair(): Promise<{ publicKeyOpenSsh: string }>;     // ed25519; private key never leaves native storage
  getPublicKey(): Promise<string | null>;                        // "ssh-ed25519 AAAA... muxflow-mobile"
  deleteKeyPair(): Promise<void>;
  connect(connectionId: string, target: SshTarget, command: string, trustedHostKeyFingerprint: string | null): Promise<void>;
  trustHostKey(connectionId: string, fingerprintSha256: string): Promise<void>; // answers a "hostKey" event
  write(connectionId: string, base64: string): Promise<void>;   // stdin bytes to the remote command
  close(connectionId: string): Promise<void>;
  startForegroundService(title: string, body: string): Promise<void>;
  stopForegroundService(): Promise<void>;
  setServiceNotification(title: string, body: string): Promise<void>; // text for the next auto-start; re-posted in place while running
  addListener(listener: (event: SshEvent) => void): () => void;
  addDisconnectListener(listener: () => void): () => void;      // the notification's Disconnect action
  scheduleWake(token: string, delayMs: number): Promise<void>;  // a native clock; answers through addWakeListener
  cancelWake(token: string): Promise<void>;
  addWakeListener(listener: (token: string) => void): () => void;
}
```

### 6.2 Behaviour, exactly

- `generateKeyPair` creates an ed25519 key with Bouncy Castle, stores the
  private key PEM in `EncryptedSharedPreferences` (key alias
  `muxflow.ssh.private`), and returns the OpenSSH public line with comment
  `muxflow-mobile`. Calling it when a key exists **replaces** the key; the
  UI confirms first (§9.1).
- `connect`:
  1. Creates an `SSHClient`, sets `setConnectTimeout(10_000)`,
     `setTimeout(0)`, keepalive `KeepAliveProvider.KEEP_ALIVE` with interval
     15 s, and `getConnection().setMaxPacketSize` default. Enables zlib
     compression (`useCompression()`).
  2. Installs a `HostKeyVerifier`. If `trustedHostKeyFingerprint` is null or
     differs from the presented key: when null, emit `hostKey` and **block
     the verifier** until `trustHostKey` is called for that connectionId
     (or 60 s pass → reject, close with reason `"hostKeyNotTrusted"`).
     When non-null and different, reject immediately and close with
     reason `"hostKeyMismatch"`.
  3. Authenticates with `auth(user, [none, publickey])` — the OpenSSH
     client's order. `none` first: a Tailscale SSH host has already
     authenticated the phone by its tailnet identity and accepts it, so no
     key on the phone is required (Termux-style `ssh host` just works). A
     regular sshd answers `none` with its accepted methods and sshj moves on
     to `publickey` with the stored key, if any. If authentication fails,
     close with `"noKey"` when the phone has no key or `"authFailed"` when
     it has one. Tailscale check mode delivers its sign-in URL as
     an auth banner and holds the login open until approved; v1 does not
     surface the banner.
  4. Opens a session, **does not** request a PTY, runs `exec(command)`.
     Emits `connected` once the command is running.
  5. Pumps the command's stdout to `data` events in chunks of at most
     64 KiB, base64-encoded. Pumps stderr to `stderr` events line by line.
  6. On command exit or transport failure, emits `closed` with the exit code
     (127 means the helper is missing — §12 maps this to a user message)
     and a reason string from the set
     `hostKeyNotTrusted | hostKeyMismatch | authFailed | noKey | connectFailed | exited | closedByClient | networkLost`.
- `write` writes the bytes to the channel's stdin and flushes. The
  TypeScript side serialises writes (one in flight at a time, queued).
- `close` closes stdin, then the channel, then the client. Idempotent.
- The module runs all network work on a dedicated thread per connection.
  Events are delivered on the JS thread via Expo's `sendEvent`.
- `scheduleWake(token, delayMs)` posts a runnable to a `Handler` on the main
  looper and, when it runs, emits the module's second event, `onWake`, with
  `{ token }`. `cancelWake(token)` removes the runnable; a token that is not
  pending is a no-op, and scheduling a pending token again replaces its
  deadline. This is the clock behind `src/session/backgroundTimer.ts`:
  React Native freezes every JS timer while the activity is paused
  (`JavaTimerManager.onHostPause`), a `Handler` does not, and native → JS
  events are delivered in the background. The `BackgroundTimer` keys each
  callback by a monotonic token, so a wake for a cleared timer runs nothing.

### 6.3 Foreground service (`ConnectionService.kt`)

- A `Service` started with `startForegroundService`, declared with
  `android:foregroundServiceType="specialUse"` and
  `PROPERTY_SPECIAL_USE_FGS_SUBTYPE = "Persistent SSH session that delivers agent status notifications"`.
  Permissions in the manifest: `INTERNET`, `FOREGROUND_SERVICE`,
  `FOREGROUND_SERVICE_SPECIAL_USE`, `POST_NOTIFICATIONS`,
  `RECEIVE_BOOT_COMPLETED` is **not** requested (no auto-start on boot).
- The service posts one ongoing notification on channel
  `connection` (importance LOW, no sound): title = the `title` argument,
  body = the `body` argument, one action "Disconnect". The app keeps the
  text with `setServiceNotification`: title `"Muxflow"`, body
  `"Connected to <host label>"` while the control connection is up and
  `"Reconnecting to <host label>"` while §7.2 is re-dialling it. The
  module stores the last text for the next automatic start and, while the
  service is running, re-posts the notification under the same id
  (`ConnectionService.update`, a plain `notify`) — never a service start,
  which Android 12+ may refuse from the background.
- Tapping "Disconnect" emits the module's third event,
  `onDisconnectRequested` (`addDisconnectListener`), **before** anything is
  closed and whether or not a channel is open; then every open channel is
  closed (`closed` with reason `closedByClient`) and the service stops. The
  event is what the app acts on — `disconnectHost()`, the same path as the
  in-app Disconnect, which also cancels a pending §7.2 backoff. Between
  attempts there is no channel, so `closedByClient` alone could not reach
  JavaScript, and the native timer would keep dialling with the service gone.
- The service holds a partial wake lock while it runs. The TypeScript
  `HostConnection` (§7) lives in the app's normal JS runtime; the service
  exists only so Android does not kill that runtime. Do not put protocol
  logic in Kotlin.
- The service is started when a connection reaches `connected` and
  stopped when the user disconnects or the connection ends with a
  non-retryable reason.

---

## 7. Protocol client (`src/protocol/HostConnection.ts`)

### 7.1 Framing

Every message in both directions is one **frame**: a 4-byte big-endian
unsigned length followed by that many bytes of a protobuf-encoded
`tmux_agent.protocol.v1.Envelope`. Maximum body length is
`16 * 1024 * 1024` bytes; a larger length is a protocol error and the
connection is closed. Reference implementation:
`crates/protocol/src/lib.rs` (`encode_frame`, `FrameAccumulator`). Port
`FrameAccumulator` to TypeScript one-to-one and unit test it with split
chunks, empty chunks, and two frames in one chunk.

Every `Envelope` the app sends carries the generated `protocolMajor` (currently 3).
The `requestId` is a per-connection counter starting
at 1. `sequence`, `streamId`, `priority` are left at 0 for everything this
app sends.

### 7.2 Connection state machine

```
idle ──connect()──▶ sshConnecting ──(ssh connected)──▶ handshaking
   ▲                    │ hostKey event → awaitingHostKeyTrust ─trust─▶ (continues)
   │                    │ closed
   │                    ▼
   ├── failed(reason) ◀─┘
   │
   │  handshaking ──(ServerHello ok + Subscribe response ok)──▶ connected
   │       │ protocol-major mismatch
   │       ▼
   ├── incompatible(message)
   │
   │  connected ──closed(networkLost|exited)──▶ reconnecting(attempt n) ──▶ sshConnecting
   │  connected ──disconnect()──▶ idle
   └──────────────────────────────────────────────────────────────────────
```

Reconnect policy: on `closed` with reason `networkLost`, `exited`, or
`connectFailed` (the host unreachable on a retry, §12) while the user has
not tapped Disconnect, reconnect at once the first time (n = 0), then wait
`min(2^n, 30)` seconds (n = 1,2,…) before each next try. Reset n to 0 after
a connection has been `connected` for 60 s.
A handshake that gets no ServerHello or Subscribe response within 20 s is
treated like `exited`. After any `closed` with reason `authFailed`, `noKey`,
`hostKeyMismatch`, `hostKeyNotTrusted`, or exit code 127, go to `failed`
and do not retry.

Every reconnect is a brand-new connection: new `connectionEpoch` (§7.3),
full snapshot, and every open terminal re-attaches (§7.6).

The backoff, the handshake deadline and the 60 s stable timer run on the
native timer (`HostConnectionOptions.reconnectTimer`, `backgroundTimer()` in
the app; §6.2 `scheduleWake`), not `setTimeout`: React Native freezes JS
timers while the app is in the background, which is exactly where a link
dropped under the foreground service has to come back — where the handshake
that reconnect starts has to be given up on if the bridge never answers, and
where a connection that stays up for 60 s has to count as stable, or a phone
flapping in the background climbs to the 30 s cap and never comes down. The
request timers stay on `setTimeout`: not worth a bridge call per request.

### 7.3 Handshake (copied from `crates/desktop-core/src/connection/bridge.rs::handshake_and_snapshot`)

Immediately after the SSH `connected` event, send two frames without
waiting between them:

1. `Envelope{ requestId: 1, clientHello: { bulkConnection: false, connectionEpoch: <epoch> } }`
   - `protocolMajor` comes from the generated Rust contract at
     `apps/mobile/src/protocol/gen/host_contract.json`.
   - Mobile releases independently; both peers reject a different protocol
     major. Desktop and host are shipped together. There is no capability
     negotiation or read-only connection mode.
   - `connectionEpoch` is a counter persisted per saved host, incremented
     on every connection attempt.
2. `Envelope{ requestId: 2, request: { operation: OPERATION_SUBSCRIBE, scope: "full" } }`

Then read frames:

- Check the envelope's protocol major against the generated contract (currently
  3). A mismatch closes the connection as `incompatible`, with the message
  `"This host's Muxflow helper speaks protocol v{n}; this app needs v3. Update the app or the helper from Muxflow desktop."`
- The first payload must be `serverHello` (its `requestId` echoes the
  ClientHello's, 1, and `serverHello.connectionEpoch` echoes ours).
  An `error` payload closes the connection as `failed` with its display
  message; any other payload fails with `"host did not return ServerHello"`.
  The host rejects contract or bulk-identity mismatches before serving requests.
- A control hello must advertise positive terminal output byte and record
  windows; absent flow control fails admission.
- Store `serverHello.serverIdentity`, `terminalOutputWindowBytes`,
  `terminalOutputWindowRecords`, `helperVersion`, `helperBuildDigest`,
  `tmuxVersion`. The bridge already requires the daemon's exact SHA-256 build
  digest to match its own before it forwards this hello.
- Next, read until the frame with `requestId === 2` and a `response` payload.
  Frames with other payloads that arrive before it are buffered in order and
  processed after it — **except** event frames whose `sequence` is at or
  below `response.acceptedSequence`, which are dropped: the snapshot already
  incorporates them, and replaying one would read as a gap (verified against
  the host — the first topology reconcile routinely reaches stdout before the
  Subscribe response; the desktop does the same in
  `bridge.rs::event_follows_snapshot_barrier`). If `response.ok === false` →
  `failed("{errorCode}: {displayMessage}")`.
  `response.snapshot` is the full topology + agents snapshot; apply it (§8).
  `response.acceptedSequence` becomes the event watermark (§7.4).
  If `response.snapshot.serverIdentity !== serverHello.serverIdentity` → failed.
- State becomes `connected`. The foreground service is not started from
  here: the native module starts it on its own when the channel reaches SSH
  `connected` (§6.3), and the app only keeps its text current with
  `setServiceNotification` — `"Connected to {host label}"` now, and
  `"Reconnecting to {host label}"` while §7.2 re-dials.

### 7.4 Ordered events

Every `HostEvent` arrives in an `Envelope` whose `sequence` field is either
0 or the next ordered number. Keep `lastSequence`, initialised from the
Subscribe response's `acceptedSequence`. For every event frame:

- if `sequence === 0`: process it (it consumed no sequence number);
- else if `sequence === lastSequence + 1`: process, set `lastSequence`;
- else (gap or duplicate): log `protocol.gap {expected, got}` and
  **reconnect** (§7.2). The desktop uses a resync operation instead; the
  phone deliberately does the simpler thing.

Event handling by `HostEvent.kind`:

| kind | action |
| --- | --- |
| `TOPOLOGY_SNAPSHOT` | replace sessions/windows/panes in the store from `event.snapshot`; if `snapshot.agents` is present and `authoritative`, replace agents too. |
| `TOPOLOGY_DIRTY` | ignore (a snapshot follows). |
| `RESYNC_REQUIRED` | reconnect. |
| `TERMINAL_SEED` | deliver to the terminal attached to `event.terminal.paneId` as a **seed** (§7.6). Charge credit (§7.7). |
| `TERMINAL_OUTPUT` | deliver to that terminal as **output**. Charge credit. |
| `TERMINAL_EXIT` | `event.scope` is a **session id** (`"$N"`): the host's only emitter is `service.rs::reconcile_terminal_clients_locked`, when that session's control client failed. Mark every open terminal of that session as exited; show the banner in §9.5. |
| `TERMINAL_FLOW_PAUSED`, `TERMINAL_FLOW_STALLED` | ignore in v1 (the host recovers by itself; a stalled pane shows nothing until re-attached). |
| `TERMINAL_RESNAPSHOT_REQUIRED` | send `OPERATION_REQUEST_TERMINAL_SEED` only if the pane in `event.scope` is focused (§7.5). |
| `PANE_RESOURCE` | if `paneResource.requiresSeed` and that pane is `focusedPaneId` → send `OPERATION_REQUEST_TERMINAL_SEED`. Otherwise ignore. Charge credit (§7.7): the host charges the recovery bytes a visibility change admits on this event. Note that `REQUEST_TERMINAL_SEED` is itself a reveal (`terminal.rs::request_seed_for_render` forces the pane visible), which is why §7.6 step 4 clears `focusedPaneId` before hiding. |
| `TERMINAL_SEED_DIAGNOSTIC` | log `event.detail`. |
| `AGENT_STATE` | apply `event.agent` (§8.2), run the notification decision (§13). |
| `ACTIVE_ROOT`, `DIRECTORY_SNAPSHOT`, `FILE_CHANGED` | forward to the files feature if a browser is open for that root (§11.1); otherwise ignore. |
| `TERMINAL_CLIPBOARD_WRITE` | ignore in v1. |
| anything else | ignore, log the kind. |

Frames with an `error` payload and `requestId === 0` are connection-level
errors: show `displayMessage` as a toast; if `retryable === false`,
reconnect.

### 7.5 Requests this app sends (`src/protocol/requests.ts`)

All requests are `Envelope{ requestId, request: {...} }`. The client keeps a
map `requestId → { resolve, reject, timeoutHandle }`; a `response` frame
with a matching id settles it. Timeout is 20 s for everything except file
streams (60 s of inactivity, renewed on the matching header and advancing chunks). A missed deadline fails only its request; the lane is torn
down (and §7.2 reconnects) only after three unanswered requests in a row
*and* 15 s without any answer — a slow link answers late, a stalled lane
never (desktop `connection.rs`, `docs/bugs/slow-link.md`). A `stale_topology`
refusal is retried once after waiting up to 1 s for the newer snapshot
(returns as soon as it lands). A `response` with `ok === false` rejects with
`HostError{ code: errorCode, message: displayMessage }`.

| name | Request fields | response used |
| --- | --- | --- |
| `subscribeFull()` | `operation: SUBSCRIBE, scope: "full"` | `snapshot`, `acceptedSequence` |
| `attachTerminal(sessionId, paneId)` | `operation: ATTACH_TERMINAL, sessionId, paneIds: [paneId]` | `ok`; the attach makes the pane visible, selects the session, and queues the seed, which arrives as a `TERMINAL_SEED` event |
| `setTerminalVisibility(paneId, visible, { terminalEpoch, generationCutoff })` | `operation: SET_TERMINAL_VISIBILITY, scope: paneId, visible, data: <empty bytes>, terminalEpoch: <connectionEpoch>, terminalGenerationCutoff: <last TerminalBytes.generation rendered for the pane, or 0>` — the pane id travels in `scope`, not `paneIds` (`dispatcher.rs`), and a hide with `terminalEpoch === 0` is refused (`crates/tmux-control/src/replay.rs::hide_with_checkpoint`) | `ok` |
| `resizeTerminalWindow(sessionId, windowId, columns, rows)` | `operation: RESIZE_TERMINAL_WINDOW, sessionId, scope: windowId, columns, rows` (claims that window for this connection without changing the shared selected window; requires the RC2 helper) | `ok` |
| `resizeTerminal(columns, rows)` (legacy) | `operation: RESIZE_TERMINAL, columns, rows` (connection-wide: sizes every window the **selected** session shows; refused with `terminal_resize_rejected: no visible session control client` until a session has been selected by `selectTerminalSession`, `attachTerminal`, or a tmux action) | `ok` |
| `selectTerminalSession(sessionId)` | `operation: SELECT_TERMINAL_SESSION, sessionId` (names the session tmux must size from this connection's size; idempotent) | `ok` |
| `requestTerminalSeed(paneId)` | `operation: REQUEST_TERMINAL_SEED, scope: paneId` (also forces the pane visible on the host) | `ok` |
| `terminalInput(paneId, bytes, { paste?, agentId? })` | `operation: TERMINAL_INPUT, scope: paneId, data: bytes, terminalInputPaste: paste === true, terminalInputAgentId: agentId`. With `paste`, the host delivers the bytes through tmux's paste path (`load-buffer` + `paste-buffer -p`), which brackets them iff the pane's application asked for bracketed paste, and never coalesces them with the input queued around them; without it they are keystrokes. Voice sets `agentId`, making the host reject input unless that exact agent still owns the pane; ordinary terminal input leaves it empty. | `ok` |
| `agentSnapshot()` | `operation: AGENT_SNAPSHOT, agent: { expectedServerIdentity }` | `agent.snapshot` |
| `createWindow(sessionId)` | `operation: TMUX_ACTION, tmuxAction: { kind: TMUX_ACTION_KIND_CREATE_WINDOW, sessionId, expectedServerIdentity, expectedGeneration: <store.topologyGeneration read at call time> }`. The host always starts the user's interactive shell. The host reconciles topology in the background, so a `stale_topology` refusal is ordinary; it arrives after a fresh `TOPOLOGY_SNAPSHOT`, so retry once with the new generation. The action also selects the session for sizing. The phone waits up to 3 s for the returned pane to enter its topology before routing to it. | `tmuxActionResult.windowId`, `tmuxActionResult.paneId` |
| `agentMarkSeen(agentId, attentionGeneration)` | `operation: AGENT_MARK_SEEN, agent: { agentId, attentionGeneration, expectedServerIdentity }` | `ok` |
| `resolveActiveRoot(paneId, knownRootToken?)` | `operation: RESOLVE_ACTIVE_ROOT, file: { operationId: uuid, paneId, expectedServerIdentity, knownRootToken }` | `file.activeRoot`, `file.rootUnchanged` |
| `resolveTerminalFile(paneId, path, route)` | `operation: RESOLVE_TERMINAL_FILE, file: { operationId: uuid, paneId, path, expectedServerIdentity, expectedTopologyGeneration, expectedSessionId, expectedWindowId, expectedCwd }`; `route` is captured from the terminal's current pane before the request and revalidated before navigation | `file.activeRoot`, `file.metadata`; the returned token is an exact-file capability and does not replace the Files browser root |
| `listDirectory(root, rootToken, path, pageToken?)` | `operation: LIST_DIRECTORY, file: { operationId: uuid, root, rootToken, path, pageSize: 500, pageToken, expectedServerIdentity }` | `file.directory` |
| `openFileStream(root, rootToken, path)` | `operation: OPEN_FILE_STREAM, file: { operationId: uuid, root, rootToken, path, expectedServerIdentity }` — **on the bulk connection only** (§11.1); the control connection answers `bulk_connection_required` | one `fileStream` header frame, N body frames, then the `response` (§11.1) |
| `voiceStatus(operationId, warm)` | `operation: VOICE_STATUS, voice: { operationId, warm }` — readiness probe; `warm` when voice comes into use asks a READY host to load the speech model in the background (voice-mode-plan.md §4.4) | `voice.status` |
| `voiceProvision(operationId)` | `operation: VOICE_PROVISION, voice: { operationId, confirmed: true }` — the consent dialog's confirm; progress arrives as `EVENT_KIND_VOICE_PROVISION`; `timeoutMs` 60 min | `voice.status` (READY) |
| `voiceTranscribe(operationId, audio, "audio/mp4")` | `operation: VOICE_TRANSCRIBE, voice: { operationId, audio, audioMime }` — the whole `.m4a` recording; `timeoutMs` 70 s | `voice.transcript.text` (single line; empty = nothing heard) |
| `voiceSpeak(operationId, text)` | `operation: VOICE_SPEAK, voice: { operationId, text }` — Retry on a reply whose pushed audio failed; `timeoutMs` 60 s | `voice.speech.audio` |
| `voiceSession(agentId \| "")` | `operation: VOICE_SESSION, voice: { agentId }` — per connection: sent when a terminal turns voice mode on, every 5 min while it stays on, after every reconnect; `""` when voice mode is left (a chat never sends it) | `ok` |

`expectedServerIdentity` is always the `serverIdentity` from the current
`ServerHello`. `path` values are the exact strings returned in
`FileMetadata.path` (do not construct paths by joining strings, except the
root itself, which is `activeRoot.root`).

Verify each request shape against the desktop's Rust bridge before
implementing (`crates/desktop-core/src/connection/{bridge,agent,files}.rs`)
— they are the working reference for field usage.

### 7.6 Terminal attach lifecycle

For one pane displayed on the Terminal screen (§9.5):

1. On screen mount, in this order: set `focusedPaneId`,
   `resizeTerminalWindow(sessionId, windowId, cols, rows)` with the routed
   pane’s window ID and the size measured by the WebView (§9.5), then
   `attachTerminal(sessionId, paneId)`. The helper sets the connection’s size,
   claims that exact window as its latest client, and restores the shared
   selection before acknowledging. The subsequent membership attach preserves
   that claim. Older helpers reject the new operation; the app asks for a
   helper update instead of retrying an incompatible sizing path. The
   attach mounts the pane and makes it visible; it is followed at once by
   `requestTerminalSeed(paneId)`, which is what produces the `TERMINAL_SEED`
   event. The seed request goes out right behind the attach, without waiting
   for its answer: both run in order on the host's ordered lane, and a seed
   request ahead of a failed attach is only owed until the next attach.
   The attach itself still waits for the sizing answer, because a refused or
   superseded sizing must not be followed by an attach. A session whose control client already exists (selected earlier,
   or the window was just created) commits the pane without a capture, and
   flipping it visible captures nothing either — the desktop always follows
   its mount with an explicit reveal, and this is the phone's. The request is
   idempotent: a capture already in flight for a fresh attachment coalesces
   it. A `setTerminalVisibility(paneId, true)` after that is accepted but
   produces no second seed, so it is not sent on mount. The seed bytes are a
   complete xterm-ready stream for the *screen only* (screen contents, cursor
   position, modes — deliberately no scrollback, ~10 KB instead of ~190 KB)
   produced by `apps/host/src/service/terminal/seed.rs`. The client:
   `term.reset()`, then `term.write(seedBytes)`. Scrollback loads on demand —
   §7.6.1.
2. Every `TERMINAL_OUTPUT` for that pane: `term.write(bytes)` in arrival
   order. Track `generation` from `TerminalBytes.generation`; if a seed
   arrives with a generation lower than the last output written, discard
   the seed (stale).
3. If no seed arrives within 5 s of attach: send `requestTerminalSeed(paneId)`
   once; if still nothing after another 5 s show the "No output yet" hint
   (§9.5 states).
4. On screen unmount (back, or switching to Files): first clear
   `focusedPaneId`, then `setTerminalVisibility(paneId, false, { terminalEpoch: connectionEpoch, generationCutoff })`
   with empty `data`. The order matters: the hide answers with a
   `PANE_RESOURCE{ state: RELEASED, requiresSeed: true }` event, and §7.4 would
   turn that into a `REQUEST_TERMINAL_SEED` — a reveal — if the pane were still
   focused. Because the phone sends no serialized snapshot, the host cannot
   buffer the pane (`HiddenBuffered`); it *releases* it
   (`recovery_reason: "renderer handoff omitted a recoverable snapshot"`),
   delivers no output while hidden, and reseeds on the next reveal or attach
   (step 1). The reseed contains output produced while hidden (verified live).
5. On reconnect while the screen is mounted: run step 1 again — but only
   while the app is active (`AppState` neither `inactive` nor `background`). The
   whole sizing/attach step waits, so a fresh connection never claims a
   window while the phone is in the background. A phone in a pocket
   with the screen left open must not touch the laptop's windows on a Wi-Fi
   flap. The deferred step 1 runs when the app returns to the foreground
   (`AppState` change listeners).
6. On rotation or keyboard show/hide: re-measure and send
   `resizeTerminalWindow(sessionId, windowId, cols, rows)` again (debounced 150 ms), again only in the
   foreground. The host emits a `TERMINAL_RESNAPSHOT_REQUIRED` or a new seed;
   handle as §7.4.
7. On unmount or app inactivity, send `YIELD_TERMINAL_SIZING` so tmux ignores
   the phone's selected sizing client. Android clears focus and hides the
   terminal while backgrounded, leaving notifications connected. Returning
   to the foreground restores focus and runs step 1.
   The laptop takes the size on its next
   interaction (D6). While mounted, an input sent when the topology shows the
   pane's window at another size than the one last sent re-sends that size
   before the input on the connection (the host writes them to different
   tmux clients, so tmux may apply either first; the redraw follows), at
   most once per `TAKE_INTERVAL_MS` (2 s).

Input: `terminalInput(paneId, bytes)` per §9.5. Never coalesce input with
a delay; send each tap immediately. The one deliberate gap is Send's: the
text goes as a paste, and the CR that submits it follows as keys
`SUBMIT_DELAY_MS` (100 ms) after the paste is acknowledged, so a composer
that reads an Enter inside a fast burst as a newline sees the CR alone.

### 7.6.1 Scrollback paging

A screen-only seed carries nothing above the screen. When the reader scrolls
to the top of the buffer (the page's `onScroll` reports `viewportY === 0` on
the normal screen, throttled to one report per 2 s), the app sends
`OPERATION_REQUEST_TERMINAL_HISTORY` with `terminalHistoryLines` (first page
300 rows, doubling per page to 4,800 — the desktop's numbers) and
`terminalHistorySkipLines` = the scrollback rows the page already holds
(tmux measures from the current display, so rows that scrolled off since the
seed are above it and would come back twice unskipped). The answer is one
`EVENT_KIND_TERMINAL_HISTORY` event: rows joined with CRLF, no trailing
separator, plus `historySize`/`historySizeKnown` (`#{history_size}` from a
targeted probe; false means ask again, not "no scrollback").

xterm has no prepend, so the controller retains every byte handed to xterm
since the seed (the seed included, capped at 4 MB — past the cap paging
stops) and the page rebuilds: `reset()`, write the history rows, one CRLF per
screen row to scroll them fully above the display (the retained seed begins
with `ESC[2J ESC[H`, which erases the display in place), replay the retained
bytes, and `scrollToLine(rowsAdded)` to put the reader back on the row they
were reading. Every page fetched so far is replayed in each splice, topmost
first — the rebuild is whole, so a page left out would be a hole. The reset
is ordered through xterm's write queue (a bare `reset()` would land in the
middle of output still being parsed). Paging latches done when
`skip + rows >= historySize`, when `skip` reaches 10,000 — the host's clamp
and the page's xterm `scrollback`, the same number on purpose — or when
retention overflowed; a request never asks past that limit. Every seed
resets the ledger; once done, retention is dropped. Known imprecision, accepted for v1: rows are spliced
hard-broken (no reflow on resize), and a pane printing during the round trip
can duplicate a few rows — the desktop's anchor/trim machinery is not ported.
Touch: xterm's own touch handling never receives a drag inside this WebView,
so the page converts finger distance to whole rows. Touchmove events are
accumulated at most once per animation frame, retaining fractional rows between
frames. On the normal buffer those rows go to `scrollLines` (one xterm repaint
per visible frame). An alternate buffer has no scrollback, so the page instead
passes synthetic line-mode wheel events through xterm: a TUI that requested
mouse tracking receives its negotiated mouse encoding, and one that did not
receives xterm's cursor-key fallback. The resulting text or binary bytes are
batched into one `TERMINAL_INPUT` per frame, with at most eight wheel events
encoded in any one frame. Stdin is enabled only for that synchronous wheel
dispatch; tapping or typing directly into the WebView still sends nothing.
Finger distance and release velocity use a 2× sensitivity multiplier
so ordinary thumb motion covers terminal history without requiring a fast
flick. Releasing a moving finger continues with a short decaying fling; a new
touch or `touchcancel` stops it. A release more than 80 ms after the last move
does not fling, and a direction reversal resets the velocity estimate so the
fling cannot continue in the old direction.

### 7.7 Terminal output credit

The host will stop sending terminal output once
`terminalOutputWindowBytes` / `terminalOutputWindowRecords` (from
`ServerHello`) of unacknowledged terminal payload are outstanding. Every
`HostEvent` that was charged carries its charge in
`HostEvent.terminalDeliveryBytes` and `HostEvent.terminalDeliveryRecords`:
`TERMINAL_SEED`, `TERMINAL_OUTPUT`, **and** the `PANE_RESOURCE` event a
visibility change admits (`terminal.rs::set_visibility` charges the recovery
bytes; the desktop acknowledges every event's charge in
`bridge.rs::event_delivery_charge`). Acknowledging only seeds and output
would leak one record per hide/show and eventually exhaust the 1024-record
window.

Keep two cumulative counters per connection. After the bytes of an event
have been handed to xterm (or discarded because no terminal is mounted for
that pane — discarded bytes are still charged and still acknowledged), add
the charge and send
`Envelope{ requestId: 0, terminalOutputAck: { connectionEpoch, cumulativeBytes, cumulativeRecords } }`
where `connectionEpoch` is the value sent in this connection's ClientHello
(the host ignores acks carrying any other epoch).
Send an ack at most every 50 ms, or immediately when the un-acked total
exceeds 25 % of `terminalOutputWindowBytes`. Never send an ack larger than
what was actually received (the host rejects it —
`apps/host/src/service/terminal/output_credit.rs`).

---

## 8. Data model and store (`src/store/sessionStore.ts`)

Zustand store, one instance, keyed by nothing (single host).

```ts
interface SessionState {
  connection: { state: ConnectionState; host?: SavedHost; message?: string; attempt: number };
  serverIdentity: string;
  topologyGeneration: number;
  sessions: Record<string, Session>;  // id → {id, name, windowCount, order}
  windows: Record<string, Window>;    // id → {id, sessionId, index, name, active}
  panes: Record<string, Pane>;        // id → {id, sessionId, windowId, index, active, width, height, left, top, currentPath, currentCommand}
  agents: Record<string, Agent>;      // agentId → Agent (§8.2)
  adapters: AgentAdapterDescriptor[];
  notificationWatermark: bigint;
  focusedPaneId?: string;             // pane currently displayed on the Terminal screen
}
```

Ids are tmux ids verbatim: sessions `"$3"`, windows `"@7"`, panes `"%12"`.

### 8.1 Topology

`Snapshot` → replace all three maps wholesale (it is authoritative). Sort
sessions by `order`, windows by `index`, panes by `index`.

### 8.2 Agents

`Agent` is `AgentRecord` from the proto, mapped:

```ts
interface Agent {
  id: string;                    // agent_id
  adapterId: string;             // adapter_id ("codex" | "claude-code" | future)
  displayName: string;
  lifecycle: "working" | "blocked" | "idle" | "unknown";
  attentionKind: "" | "blocked" | "completed";
  stateGeneration: bigint; attentionGeneration: bigint; seenGeneration: bigint;
  updatedAtMs: number;
  present: boolean;
  route: { sessionId; sessionNameFallback; windowId; windowNameFallback; paneId; paneIndexFallback };
}
```

- A full `AgentSnapshot` (in the Subscribe/topology snapshot or from
  `agentSnapshot()`) with `authoritative === true` replaces the whole map and
  sets `notificationWatermark`.
- `AGENT_STATE` event: upsert `event.agent`; remove every id in
  `event.retiredAgentIds`. Ignore an upsert whose `stateGeneration` is lower
  than the stored one.
- **Display state** (copied from the desktop's rule in
  `apps/desktop/src/features/agents/selectors.ts` — read it and port
  exactly): `needsAttention = attentionGeneration > seenGeneration`;
  `displayState = lifecycle === "idle" && attentionKind === "completed" && needsAttention ? "done" : lifecycle`.
- **Sort order for the Agents list**: blocked+needsAttention, then blocked,
  then done, then working, then idle, then unknown; ties by `updatedAtMs`
  descending. Agents with `present === false` are shown last with the
  "gone" style (§9.3).
- Workspace name for an agent: `sessions[route.sessionId]?.name ?? route.sessionNameFallback`.
  Window name: `windows[route.windowId]?.name ?? route.windowNameFallback`.
  Strip status glyphs from names exactly as
  `apps/desktop/src/features/agents/agentLabels.ts::stripAgentStatusGlyphs`
  does (port the function and its tests).

### 8.3 Hosts store (`src/store/hostsStore.ts`, persisted with expo-secure-store)

```ts
interface SavedHost {
  id: string;             // uuid
  label: string;          // user-facing, defaults to host
  host: string; port: number; user: string;
  trustedHostKeyFingerprint: string | null;
  connectionEpoch: number;
  lastConnectedAtMs: number | null;
}
```

Persist `hosts: SavedHost[]`, `lastHostId`, and nothing else. The private
key lives inside the native module (§6.2).

---

## 9. Screens

Navigation is expo-router. Every screen has: a route file, a fixed
layout, an enumerated set of states, exact copy, and acceptance criteria.
Copy strings are final; do not paraphrase them. Sentence case, no trailing
periods on titles, periods on full sentences.

Route params are opaque to expo-router. Every `paneId`, `sessionId`, `path`
and `name` handed to `router.push`, `<Redirect>` or `<Link>` goes through
`toRouteParam` (`src/navigation/routeParams.ts`), and every read from
`useLocalSearchParams` through `fromRouteParam`. expo-router percent-decodes
a param twice between push and read (once while parsing the path or query,
once in the hook) against a single encode, so a raw tmux id such as `%12`
arrives as U+0012 and a file name containing `%20` loses it. The encoding
keeps `[A-Za-z0-9_-]` and writes every other UTF-16 unit as `~XXXX`; its
output contains nothing a percent-decode, `URLSearchParams` or path
splitting can change, so it is exact whatever the number of passes.
`src/navigation/routeParamsGuard.test.ts` fails when a site skips it.

Global chrome:

- Status bar and navigation bar use `--chrome-bg`.
- Every screen except Terminal has a top app bar 56 dp tall, title 17 sp
  semibold `--chrome-ink-strong`, back arrow on the left when there is a
  parent.
- A **connection strip** appears under the app bar on every screen while the
  connection is not `connected`. Height 28 dp, text 12 sp:
  - `sshConnecting` / `handshaking`: background `--chrome-raised`, text `--chrome-dim`: `"Connecting to {label}…"`
  - `reconnecting`: background `--warn` at 20 % over `--chrome-bg`, text `--warn`: `"Connection lost. Reconnecting in {seconds}s…"` (counts down; at 0 shows `"Reconnecting…"`)
  - `failed` / `incompatible`: background `--danger-wash`, text `--danger-ink`: the message, plus a trailing text button `"Details"` that opens the Connection sheet (§9.8).
- Pull-to-refresh on any list calls `agentSnapshot()` and re-applies it.

### 9.1 Hosts — `app/index.tsx` (first screen when no host is connected)

Layout, top to bottom:

1. App bar, title `Muxflow`.
2. If `hosts` is empty: an empty state centred: icon (terminal glyph),
   heading `"No hosts yet"`, body `"Add the machine where Muxflow desktop runs. The app connects over SSH, the same way you would from a terminal."`, primary button `"Add host"`.
3. Otherwise a list of host rows (72 dp): label 16 sp `--chrome-ink-strong`,
   below it `"{user}@{host}:{port}"` 13 sp `--chrome-dim`; a chevron on the
   right. Tapping a row connects (§7.2) and navigates to `/home` as soon as
   the state is `sshConnecting`.
4. Long-press a row → bottom sheet with `"Edit"`, `"Forget host"`. Forget
   asks `"Forget {label}? The host key trust and connection history for this host are removed. The SSH key on this phone is kept."` with buttons `"Cancel"` / `"Forget"` (danger).
5. Floating action button `+` (bottom right, `--accent`) → §9.2.
6. A footer link `"Your SSH key"` → §9.9.

Acceptance: fresh install shows the empty state; adding a host shows the
row; tapping the row shows the connection strip on `/home` within 100 ms.

### 9.2 Add / edit host — `app/hosts/[id].tsx` (`new` for add)

Form fields, in order, all full width:

| label | placeholder | validation |
| --- | --- | --- |
| `Host` | `devbox or 10.0.0.5` | required; trimmed; no spaces |
| `Port` | `22` | integer 1–65535 |
| `User` | `operator` | required; no spaces |
| `Label` | `Defaults to host` | optional |

Below the fields, a card `"SSH key"`: shows `"Not needed over Tailscale SSH. Otherwise this phone's key is added to the host's ~/.ssh/authorized_keys."` and the public key in monospace 11 sp, with a `"Copy"` button. If no key exists yet, the card shows a `"Generate key"` button instead; tapping it calls `generateKeyPair()` and then shows the key.

Primary button `"Save"` (disabled until valid). Save writes the host and
returns to §9.1. Edit mode also shows a section `"Trusted host key"` with
the stored fingerprint and a text button `"Forget host key"` (sets it to
null).

Acceptance: invalid port disables Save; Copy puts the exact key line on the
clipboard; a saved host appears in the list.

### 9.3 Home — `app/home/_layout.tsx` with two tabs: `agents.tsx`, `workspaces.tsx`

Bottom tab bar (56 dp, `--chrome-raised`, hairline top border) with two
tabs: `Agents` (icon: sparkle) and `Workspaces` (icon: layers). Agents is
the initial tab. The Agents tab icon shows a badge (red `--danger` circle,
white 10 sp digits) with the number of **waiting** agents when it is > 0.

**Waiting** (`waitingState` in `selectors.ts`; the desktop's
`needsAttention(state)` in `agentsList.ts`, the number on its titlebar bell):
a present agent whose display state is `blocked` or `done` — blocked whether
or not it has been looked at, since looking at a question does not answer
it; `done` only until its pane is looked at, since that is all a completion
asks for (`displayState` folds a seen completion back to `idle`). A gone
agent never waits. The same predicate draws the edge bars on both tabs and
the Workspaces tab's count, so the three surfaces always agree: answering a
blocked agent (its lifecycle leaves `blocked`) or opening a done one is what
decrements the badge.

App bar title: the host label. Right side: Settings, then a connection dot (10 dp:
`--ok` when connected, `--warn` when reconnecting, `--danger` when
failed) which opens the Connection sheet (§9.8). Settings opens the phone's
`Agent command` field; it defaults to `codex` and persists in `prefsStore`.

#### 9.3.1 Agents tab

- Empty (connected, zero agents): centred heading `"No agents running"`,
  body `"Agents started from the desktop show up here. Codex and Claude Code are supported."`
- Empty because no adapter is wired (every adapter's `hookWiring` is
  `notWired`, `partial`, or `absent`): same as above, plus a second line
  `"Agent status hooks are not set up on this host. Set them up from the desktop: Settings → Connection → Set up agent status…"`.
- Mode toggle (top of the list, hidden while the list is empty): a
  three-segment control `Priority` | `Workspace` | `Pinned` — the desktop
  sidebar's sort toggle plus a pinned cut, in the app's segment treatment
  (`--accent-wash` behind an `--accent` label for the selected segment, as
  the file viewer's toggle); each segment's pressable is 48 dp tall around
  its 32 dp pill, with the track painted behind the row. The track spans the
  list's width inside the 16 dp margins and the segments share it equally
  (`flex: 1`, so three fit a 360 dp phone) at the same weight; selection
  changes colour only, so the control cannot move when tapped. The pill's
  radius is the track's minus the 2 dp inset (8 in 10), so the corners are
  concentric. Labels never wrap and cap font scaling at 1.3×, so a large
  system font cannot grow a pill past the track. The choice persists across restarts
  (`src/store/prefsStore.ts`, one JSON value under the expo-secure-store key
  `muxflow.prefs.v1`, the same layer the hosts store uses). Default
  `Priority`.
- **Priority mode** (the desktop's `status` sort, `agentsList.ts`): the rows
  in `sortedAgents` order under four headings, in this order, each omitted
  when empty: `Blocked`, `Working`, `Recent`, `Idle`. `done` and an idle
  agent inside its 4 h Recent window sit under `Recent` (clocked from
  `attentionSeenAtMs` for a seen completion, else `lifecycleChangedAtMs`);
  `unknown` shares `Idle` (a reporting gap is not a fifth state); a gone
  agent sits at the bottom of `Idle` whatever its retained lifecycle. A
  timer re-renders the list exactly when the next Recent row ages out
  (`useRecentIdleClock`, ported). Heading: a 12 dp state mark (red dot for
  Blocked, nothing for Working/Recent/Idle — every Working row already
  spins)
  centred in a slot the width of the avatar column, so the label — 13 sp
  `--chrome-dim` 600 — aligns with the row titles, and the row count in mono
  `--chrome-dim` at the right edge, on the label's baseline. A heading
  directly under a divider drops its top padding to 6 dp. Headings and
  dividers are accessibility headers (the desktop's `<h3>`), spoken as
  `"{label}, {n} agents"` / `"{label}"`; a divider that opens the list
  (directly under the toggle) draws no top rule. Inside a heading,
  rows keep `sortedAgents`' order: unread blocked before seen blocked, idle
  before unknown, pinned rows leading within each of those ranks (the
  desktop leads pinned rows per heading; see decisions.md). A pinned
  *window* draws the 14 dp pin after the row's name (the desktop's row pin);
  a pinned *workspace* draws nothing on its rows in any mode — a second pin
  by the workspace's name read as a second pinned thing — though the model
  still reports it (`windowPinned`, `workspacePinned` on `AgentRowItem`:
  Pinned mode sorts by it, and the spoken label names it).
- **Workspace mode** (the desktop's `workspace` sort): rows grouped per
  workspace, one group heading per workspace (name, a pin glyph when the
  workspace is pinned, the count), groups in the Workspaces tab's order
  (pinned first, then host order). When any workspace with agents is pinned,
  a `PINNED` divider precedes the pinned groups and an `OTHERS` divider the
  rest (`ListDivider`); with nothing pinned there are no dividers. Inside a
  group: present before gone, pinned window first, then window index, name,
  id. Row pin glyph = the window is pinned (the workspace's pin is on the
  group heading). No line 2: the title is the tab and the heading names the
  workspace, so there is nothing left to say.
- **Pinned mode**: the priority order cut in two under `PINNED` and
  `UNPINNED` dividers (`ListDivider`), with no headings inside either block.
  A row is pinned when its window *or* its workspace is pinned
  (`agentPinned`, the predicate that leads pinned rows inside a priority
  heading). Inside each block the rows keep `sortedAgents`' order — blocked,
  working, recent, idle, gone last — so what is working is at the top of
  its block, then what has a dot, then the rest. An empty block is omitted.
  Row copy as in Priority (tab, then workspace).
- Rows 76 dp (64 dp in Workspace mode, where a row is one line), separated
  by `--chrome-hairline`. Each row:
  - Left: the **agent mark** (`src/features/agents/ui/AgentMark.tsx`, the
    desktop's `AgentMark`): a 36 dp `--chrome-raised` rounded square holding
    the adapter's real icon at 20 dp in `--chrome-ink` — the desktop's exact
    SVG geometry (`agentIconPaths.ts`, pinned to
    `apps/desktop-gpui/src/agents/view.rs` by a test: Claude
    Code's four-stroke mark, the official OpenAI blossom for Codex with its
    optical-inset transform, a stroked face for any other adapter) — with
    the agent's state **docked** over the avatar's bottom-right corner,
    overhanging it by 5 dp so the tile's corner cuts behind the badge (a
    1.5 dp ring of `--chrome-bg` surrounds it; on `--chrome-raised` that
    ring is near-invisible, the overhang is what separates badge from mark):
    - `blocked` → 10 dp `--danger` dot
    - `working` → 11 dp spinner (`ui/Spinner.tsx`, the one implementation): an SVG track of `--chrome-ink` at the desktop's
      35 %, 1.25/12 of the box wide, under a heavier arc of full ink — 1/6
      of the box wide, the desktop `.spinner`'s 1.5 px on 9 px — covering
      0.3 of a turn with round caps and resting at 12 o'clock, so a still
      frame reads as an arc on a ring, not a ring.
      The turn is continuous, the desktop `.spinner`'s `.9s linear
      infinite` (`SPINNER_TURN_MS` in `spinnerSchedule.ts`), driven on the
      UI thread by reanimated (`withRepeat(withTiming(360, Easing.linear))`
      on a hardware-textured layer, one shared clock for every spinner on
      the tab). The spinner turns only while `useAnimationsAllowed()` says
      so — the tab is focused, the app is in the foreground and the OS
      reduce-motion setting is off — and freezes in place otherwise: no
      repaints from an unfocused tab or a backgrounded app, and a static arc
      under reduced motion (the desktop's `prefers-reduced-motion` gate).
      Freezing keeps the current angle (the list is still visible as a
      screen pushes over it); the next start begins at 12 o'clock.
    - `done` → 10 dp `--ok` dot (a notification, so the bright green)
    - `unknown` → 10 dp dashed `--chrome-dim` outline (SVG, seven dashes
      that tile the circle)
    - `idle`, or `present === false` → no badge; quiet is the resting state
    The mark is decorative; the row's accessibility label speaks the state
    (`"{title}, blocked, waiting, pinned window, {subtitle}"` — `waiting`
    when the row is waiting, the pins when present; a gone row says `gone`
    in place of a state), as the desktop's `aria-label` does.
  - Middle, line 1: the **tab name** 16 sp `--chrome-ink-strong` —
    `agentTitle`, the desktop's `agentSessionLabel`: the window's name with
    the status ticker stripped, passed over when it is a UUID or a generic
    `agent` / `codex` / `claude` / `claude-code`, then `displayName` (the
    adapter's name unless the user renamed the agent), then the adapter's
    display name; an agent with neither a window nor a name says
    `"{adapter display name} in pane {paneIndex}"`. Which agent it is, is
    the icon's job, so the row never spells `Claude Code` or `Codex` when
    the tab has a name. Then the 14 dp pin glyph when the window is pinned.
  - Middle, line 2: `"{workspace}"` (Priority, Pinned) 13 sp `--chrome-dim`,
    the desktop row's `.agent-detail`; nothing in Workspace mode. The
    spoken label names the workspace in every mode
    (`AgentRowItem.workspaceName`), as the desktop's `aria-label` does.
  - Right: a mic button for a present agent with a pane → Voice (§9.11).
    The docked badge replaced the status pill, which named what the badge
    already shows. Exception: `present === false` → row text
    at 50 % opacity and a `Gone` pill (`--chrome-selected` / `--chrome-dim`),
    the one state with no live mark to dock.
  - A **waiting** row (§9.3: blocked, or done and unseen) shows a 3 dp bar
    on its left edge in `waitingColor`: `--danger` for blocked, `--ok` for
    done — the mobile shape of the desktop's unread "1" badge, in the colour
    the desktop's workspace indicator gives that state. A blocked row keeps
    its bar after being opened (it is still blocked); a done row loses it
    when opened. A gone row never shows the bar. The bar overlays the gutter
    (`ListRow`), so a row with a bar does not shift its avatar column.
- Tap → Terminal screen (§9.5) for `route.sessionId` / `route.paneId`, and
  immediately call `agentMarkSeen(id, attentionGeneration)` if
  `needsAttention`.
- Press and hold → a sheet with `New terminal` and `New agent`, both in the
  agent's workspace. New agent first creates the same interactive terminal as
  New terminal, then sends the configured Agent command plus Enter once.
  A present agent's sheet then offers `Pin agent` / `Unpin agent`, which
  pins its tab (`SET_PINNED` with the window), as the desktop's agent row does.
  It ends with `Close agent` in `--danger-ink`, which
  closes the agent's pane (`CLOSE_PANE`) with no dialog: the other panes of
  a split window stay, and a window whose only pane it was closes with it
  (and its workspace, if that was the last window).
  The host then retires the agent, so its row leaves the list. A gone agent
  has no pane and gets no close row.

Acceptance: a blocked agent appears under `Blocked` with a red dot and the
red edge bar, and counts one on the tab badge; opening it changes nothing
visible (it is still blocked), and its bar and badge count clear when it is
answered and leaves `blocked`. A done agent under `Recent` shows a green dot
and green bar and counts one; opening it removes the bar and decrements the
badge, and the desktop's badge for that agent clears as well. Switching to
`Workspace` shows the pinned workspace's agents under `PINNED`; `Pinned`
shows every row with a pinned window or workspace under `PINNED` and the
rest under `UNPINNED`, working rows first in each; the choice survives a
restart. The working spinner turns smoothly, once per 0.9 s, and stops
once the tab loses focus or the app is backgrounded.

#### 9.3.2 Workspaces tab

- Empty: heading `"No workspaces"`, body `"tmux has no sessions on this host."`
- List of sessions in `order`, pinned ones lifted into a leading block
  (the desktop sidebar's order; no reordering by attention): rows 64 dp,
  name 16 sp, second line `"{windowCount} windows"` (`"1 window"` singular)
  13 sp `--chrome-dim`.
- **Attention** (`waitingInSession` in `agentViews.ts`; the desktop's
  `workspaceRows.ts` `unread` and `attention`): if any agent in this session
  is *waiting* (§9.3), the row shows the 3 dp edge bar and, on the right, a
  12 sp 600 chip `"{n} waiting"` counting every waiting agent — blocked and
  unseen-done together, one number, as the desktop's row badge counts them
  (its label reads "n agents waiting"). Bar and chip follow the **loudest**
  waiting state, blocked over done (the desktop's rollup order): the bar is
  `--danger` if any waiting agent is blocked, else `--ok`; the chip's text
  is `--danger-ink` for blocked (`--danger` is 3.75:1 on `--chrome-bg`, a
  bar's contrast, not a word's) and `--ok` for done. So a workspace
  whose only waiting agent is a fresh completion is green here and its row
  is green on the Agents tab; one with a blocked agent is red on both.
- Tap → Workspace screen (§9.4).
- Press and hold → the same `New terminal` / `New agent` sheet scoped to this
  workspace, then `Pin workspace` / `Unpin workspace` (`SET_PINNED`), ending
  with `Close workspace` (`CLOSE_SESSION`), no dialog.

### 9.4 Workspace — `app/workspace/[sessionId].tsx`

App bar title: session name. List of windows in `index` order, rows 64 dp:
line 1 `"{index}: {name}"` 16 sp; line 2: if the window contains agents,
`"{agent display names joined by ', '}"` 13 sp, else the active pane's
`currentCommand` 13 sp `--chrome-dim`. Right side: the loudest agent
status pill for the window (blocked > done > working > idle > unknown),
or nothing.

Tap → Terminal screen for the window's **active pane** (`panes` where
`windowId` matches and `active === true`; if none, lowest `index`).
Press and hold → the same sheet, then `Pin terminal` / `Unpin terminal`
(`SET_PINNED` with the window), ending with `Close terminal`
(`CLOSE_WINDOW`), no dialog. Closing the last window closes the workspace.
Whenever the workspace disappears while this screen is focused — closed here
or elsewhere — the screen goes back to the list.

Every close from a hold sheet carries `confirmed` (the tap is the consent)
and no generation pin, only the server identity captured when the row was
held (tmux reuses ids on a new server) — the desktop's
`closePrecondition` rule. A `stale_topology` refusal is sent once more at
once (nothing ran, and the host has already published the newer baseline);
any other refusal, or a second one, toasts `"Couldn't close: {displayMessage}"`.
A pin or unpin is sent the same way, without `confirmed` (it writes the flag
it names, so a repeat is harmless), and a failure toasts
`"Couldn't pin: …"` / `"Couldn't unpin: …"`.

Two action rows above the list (48 dp each, `--chrome-raised`): a folder
icon with `"Browse files"` → Files screen (§9.6) rooted from the
session's active window's active pane; and a terminal icon with
`"New terminal"` → calls `createWindow(sessionId)` (the host opens a new
tmux window running the user's shell in the session's current directory,
exactly as the desktop's new-tab action does) and navigates to the
Terminal screen (§9.5) for the returned `paneId`. While the request is
in flight the row shows a spinner and ignores taps; on error, toast
`"Couldn't open a terminal: {displayMessage}"`. A `expectedGeneration`
mismatch is retried once with the latest `topologyGeneration`.

The hold shortcut's `New agent` creates the same normal interactive terminal,
waits for its acknowledged pane ID, then sends the Settings → Agent command
verbatim plus one newline exactly once. This matches desktop **Run command in
first tab**, so interactive-shell aliases, functions, PATH setup, and version
managers are available. Delivery is scoped to the initiating live connection,
epoch, and server identity and is never retried after a reconnect or timeout.
The app navigates to the created terminal without waiting for the full input
request timeout; if delivery fails, it reports the partial success and leaves
the terminal visible. The default is `codex`; commands such as `claude` and
their shell options are stored exactly as typed. The hooks on the host pick the
new process up and it appears on the Agents tab.

### 9.5 Terminal — `app/terminal/[paneId].tsx`

> **Since the agent screens were unified:** the Terminal is built from the
> chat's parts. Its header is the agent screens' `AgentHeader` (Back, the
> agent mark, the title over the state, Files). Its input is the chat's
> `Composer`: the key chips ride over it, `/` and `$` list the agent's
> commands and skills (CHAT_ACTION_TERMINAL_COMMANDS), + attaches files whose
> paths are typed after the text, the mic taps into voice mode and holds to
> dictate, and Stop sends Esc. Voice mode replaces the composer with the talk
> pane, as in a chat (§9.11 is gone), and its full-screen toggle fills the
> screen with it (decisions.md, "Voice mode can fill the screen"). `?voice=1`
> opens in voice mode. The
> layout below is the earlier one and is kept for the chips and the terminal
> area, which are unchanged.

The one screen without the standard app bar. Layout:

1. **Header** (48 dp, `--chrome-raised`): centred SVG back arrow; the agent
   mark and the Agents tab's `agentTitle` if an agent routes to this pane,
   else `"{session} · {window}"`; right side: Talk (when an agent is present)
   and `Files` icon buttons → §9.6 rooted at this pane. The mark carries the
   same spinner/dot state as the Agents tab instead of repeating it as text.
2. **Terminal area**: a `WebView` filling the remaining height above the
   input bar, background `--term-bg`. Contents: `webview/terminal/index.html`
   (§10.2).
3. **Key chips row** (40 dp, horizontally scrollable, `--chrome-raised`):
   chips in this order with these labels and bytes:

   | label | bytes sent | with Shift armed |
   | --- | --- | --- |
   | `Esc` | `1b` | `1b` |
   | `⇧` | nothing: arms Shift for the next chip (tap again to disarm) | disarms |
   | `Tab` | `09` | `1b 5b 5a` |
   | `⇧Tab` | `1b 5b 5a` (back-tab; cycles Codex's mode) | same |
   | `Enter` | `0d` | `1b 5b 31 33 3b 32 75` |
   | `⇧Enter` | `1b 5b 31 33 3b 32 75` (CSI-u Shift+Enter, the desktop's constant; a newline in the agent composers) | same |
   | `↑` | `1b 5b 41` | `1b 5b 31 3b 32 41` |
   | `↓` | `1b 5b 42` | `1b 5b 31 3b 32 42` |
   | `Ctrl-C` | `03` | `03` |
   | `Ctrl-D` | `04` | `04` |
   | `y` | `79` | `79` |
   | `n` | `6e` | `6e` |

   Each tap calls `terminalInput(paneId, bytes)` once (`pressChip` in
   `chips.ts` picks the bytes). `⇧` is a one-shot modifier: while armed it is
   drawn as a font-metric-independent SVG in `--accent` with `--accent-ink` and
   `accessibilityState.selected`; the next chip (or Send) disarms it, and a
   chip without a shifted form sends its plain bytes.
4. **Input bar** (56 dp): a single-line text field, placeholder
   `"Type, then Send"`, and a `Send` button (`--accent`). The field is
   plain text: pasting text works, pasting an image or file is ignored
   (Android `contentMimeTypes` left unset; `onReceiveContent` not
   implemented), and the app is not registered as a share target. Send clears
   the field, sends its UTF-8 bytes as one `terminalInput(paneId, bytes,
   { paste: true })`, waits 100 ms after the acknowledgement, then sends `0d`
   as keys (`TerminalController.submitText`). A refused paste sends no `0d`.
   The keyboard's return key is labelled Send and does the same. Empty text +
   Send sends just `0d`, with no delay.

States (shown as a centred overlay on the terminal area, 14 sp `--chrome-dim`):

- attached, no seed yet, < 5 s: nothing (blank terminal).
- no seed after 10 s: `"No output yet. The pane may be idle."`
- `TERMINAL_EXIT` received: banner at the top of the terminal area,
  `--chrome-selected` background: `"This pane has closed."`; input bar
  disabled.
- connection not connected: input bar disabled, chips disabled; the
  connection strip (global) shows above the header.
- pane no longer in topology (window closed elsewhere): replace the
  terminal with `"This terminal no longer exists."` and a `"Back"` button.

Sizing rule (D6): the terminal uses JetBrains Mono at the size chosen in
Settings (11, 13, 15 or 17 px, default 13) with line-height 1.2 (glyph cell
≈ 7.8 × 15.6 px at 13 px). The WebView measures its
own width and height, computes `cols = floor(width / cellWidth)`,
`rows = floor(height / cellHeight)` (≈ 46 × 40 on a 390 dp phone in
portrait with the keyboard hidden), posts `{ t: "size", cols, rows }` to
RN, and RN sends `resizeTerminalWindow`. xterm is created with exactly those
cols/rows; there is never horizontal scrolling. A pinch gesture is not
supported in v1; landscape is (re-measure → resize). Scrollback is
xterm's default 1000 lines plus whatever the seed carried.

Touch interaction uses one shared terminal-link detector with desktop. A
normal drag scrolls. A tap on an HTTP(S) link opens it in the system browser;
a tap on a supported file-path token resolves it against the exact captured
pane route and opens §9.7. The latter adds no browser, download, upload, or
viewer capability: it can only use the file modes §9.7 already supports. A
450 ms long-press that stays within 8 px selects the word under the finger, or
the whole detected link/path. Two 44 dp handles extend either end and edge-drag
scrolling is available only in the normal buffer. A floating `Copy` action
writes the selection to the system clipboard after the same wrapped-command
cleanup desktop uses. Selection never copies automatically. When a selection
is active, the next terminal tap clears it; a later tap may open a link.

While this screen is open, the desktop's view of the same window is
letterboxed to the phone's size; it snaps back when the desktop is used
(D6). This is expected and is not a bug to report.

Acceptance: opening a blocked Claude Code agent redraws it at phone
width and shows its question within 2 s on Wi-Fi; tapping `y` then `Enter` makes the agent continue and the
pill changes from `Needs you` to `Working` without leaving the screen.

### 9.6 Files — `app/files/[paneId]/index.tsx` and `app/files/[paneId]/dir.tsx?path=`

Rooted at the active root of `paneId`:

1. On mount: `resolveActiveRoot(paneId)`. Show a centred spinner until it
   returns. Store `{ root, rootToken }`. App bar title: last path segment of
   `root`; subtitle (12 sp `--chrome-dim`): the full root path, single line,
   middle-ellipsised.
2. `listDirectory(root, rootToken, root)` for the top level; for a
   subdirectory, `listDirectory(root, rootToken, entry.path)`. Follow
   `nextPageToken` until `complete` is true, appending.
3. Rows 52 dp: icon (folder / markdown `M↓` glyph / generic file), name
   16 sp; for files a right-aligned size (`12 KB`, `1.4 MB`) 12 sp
   `--chrome-dim`. Directories first, then files, each group sorted
   case-insensitively by name. **Markdown files (`.md`, `.markdown`) are
   listed before other files** within the files group and use
   `--chrome-ink-strong`; other files use `--chrome-ink`.
4. Hidden entries: names `.git`, `node_modules`, `target`, `.venv`,
   `__pycache__`, `.DS_Store` are not listed. Dotfiles are listed.
   Symlinks are shown with a small link glyph and are **not** navigable
   (tap does nothing) unless `symlinkTargetKind === FILE`, in which case
   they open like a file.
5. Tap directory → push `dir.tsx?path=`. Tap file → §9.7.
6. Empty directory: `"Empty folder"`.
7. Error from the host (`ok === false`): `"Couldn't read this folder: {displayMessage}"` with a `"Retry"` button.

The listing is fetched once per visit; a `DIRECTORY_SNAPSHOT` or
`FILE_CHANGED` event for a directory currently displayed triggers a silent
re-list. No watch requests are sent in v1.

### 9.7 File viewer — `app/file/[paneId].tsx?path=`

App bar title: file name; subtitle: path relative to root.

The viewer normally receives the pane's browsable active-root capability from
§9.6. A terminal file tap may instead supply an exact-file capability returned
by `RESOLVE_TERMINAL_FILE`; the viewer uses that capability only for the exact
canonical path it accompanied, without replacing or widening the Files
browser's active root.

1. Call `openFileStream(root, rootToken, path)`. The first `fileStream`
   frame for the `operationId` carries `header`. Switch on
   `header.contentKind`:
   - `TEXT` with `contentStreaming === true`: accumulate body frames
     (`data` at `offset`) until the final `response`. Verify total length
     equals `header.totalBytes`. Decode UTF-8 (with replacement).
     - name ends in `.md` / `.markdown` → **Markdown mode**: render in the
       markdown WebView (§10.3). A segmented toggle in the app bar
       `Rendered | Source` switches to plain mode; default Rendered.
     - otherwise → **Plain mode**: monospace 12 sp, `--chrome-ink` on
       `--term-bg`, horizontal scroll, no wrapping, line numbers off.
   - `TOO_LARGE` → placeholder: `"This file is too large to show here ({size})."`
   - `BINARY` → `"This is a binary file."`
   - `IMAGE` / `PDF` with `contentStreaming === true`: accumulate the body
     as for `TEXT` and draw it natively, fitted to the screen (an image with
     `Image`, a PDF with react-native-pdf: scroll, pinch zoom). If the phone
     cannot draw it → `"This image can't be shown on the phone."` /
     `"This PDF can't be shown on the phone."`
   - `IMAGE` / `PDF` without a body (over the 25 MiB preview limit) →
     `"This file is too large to show here (over 25 MB)."`
   - `UNSPECIFIED` or missing header → `"Couldn't open this file."`
2. While streaming, show a thin indeterminate progress bar under the app
   bar. Frames for a different `operationId` are ignored.
3. Error response → `"Couldn't open this file: {displayMessage}"` with `"Retry"`.

Acceptance: a 200 KB Markdown plan renders with headings, lists, code
blocks, tables and task-list checkboxes; links to `http(s)` open in the
system browser; a relative link to a file opens it in a new viewer, and Back
returns to the document.

### 9.8 Connection sheet (bottom sheet, opened from the connection dot or "Details")

Rows: `Host` (`user@host:port`), `Helper` (`helperVersion`), `Helper build`
(first 12 characters of `helperBuildDigest`), `tmux`
(`tmuxVersion`), `State` (human state name), `Last error` (message, or
`—`). Buttons: `"Reconnect now"` (only when not connected) and
`"Disconnect"` (danger). Disconnect closes the connection, stops the
foreground service, and returns to §9.1.

### 9.9 Your SSH key — `app/key.tsx`

Shows the public key in a monospace box, `"Copy"`, and
`"Regenerate key"` (danger; confirm: `"Regenerate the key? Hosts that trust the current key will stop accepting this phone until you add the new key."`). Below: instructions in three numbered lines:
`Over Tailscale SSH the phone signs in with its tailnet identity — skip these steps.` `1. Copy the key.` `2. On the host, append it to ~/.ssh/authorized_keys.` `3. Make sure Muxflow desktop has installed the helper on that host.` With no key the box reads `"This phone has no SSH key. Hosts on your tailnet with Tailscale SSH don't need one; generate a key for any other host."` and offers `"Generate key"`.

### 9.10 Host key trust dialog (modal, appears during connect)

Title `"Trust this host?"`. Body: `"{host} presented an {algorithm} key with fingerprint\n{fingerprintSha256}\n\nCompare it with the key in ~/.ssh/known_hosts on a machine that already trusts this host."` Buttons `"Cancel"` (rejects; connection fails with `hostKeyNotTrusted`) and `"Trust"` (stores fingerprint, continues).

A later mismatch shows a full-screen error on `/home`: `"The host key for {host} has changed. This can mean the machine was reinstalled — or that something is intercepting the connection. Connection refused."` with `"Forget host key"` (then the user can reconnect and re-trust).

### 9.11 Voice — `app/voice/[paneId].tsx?sessionId=&agentId=`

> **Removed.** Voice is the agent screens' voice mode
> (`src/features/voice/useVoiceMode.tsx`): the chat's and the terminal's mic
> turns it on, and the Agents row's Talk opens the terminal with `?voice=1`.
> What follows describes the old screen; the controller, store and talk pane
> parts it names are still the ones voice mode uses.

Walkie-talkie mode with one agent (docs/mobile/voice-mode-plan.md). Entered
from the mic glyph on the Agents row or Terminal header (shown only when an
agent routes to the pane); the route carries `paneId`, `sessionId` and
`agentId`, all through `toRouteParam`. Like the Terminal screen it draws its
own header.

Files: `src/features/voice/` — `voiceStore.ts` (zustand vanilla; `hostStatus`,
`sessions` keyed by an immutable local session key, each holding its current
remote `agentId`, one `playback`), `VoiceController.ts`
(one per session, plain class), `voiceRegistry.ts` (the live controllers;
`connectionManager` hands it `onVoiceEvent` and every reconnect),
`audioPorts.ts` (the recorder / player / file interfaces the controller
drives), `recorder.ts`, `player.ts`, `files.ts` (the expo-audio and
expo-file-system implementations, imported only by the screen),
`VoiceScreen.tsx`, `VoiceMarkdown.tsx` (small native renderer; no per-reply
WebView), `ReplyPlayer.tsx`, `MicButton.tsx`, `VoiceStatusCard.tsx`.

Layout:

1. **Header** (48 dp, `--chrome-raised`): centred SVG back arrow; the same
   agent mark and `agentTitle` as the Agents tab; `End` (`--danger-ink` text
   button, 48 dp tall) → confirmation dialog → End session. The mark's shared
   spinner/dot carries state; idle stays visually quiet.
2. **Message list** (`ScrollView`, scrolls to the newest turn): "you"
   bubbles (`--accent-wash`, right-aligned) show the transcript; "agent"
   bubbles (`--chrome-raised`, left) show the reply text collapsed to three
   lines, tap to expand (an expanded truncated reply notes that the spoken
   text was shortened). The newest agent reply carries the voice message:
   48 dp play/pause (`--accent` disc), a 3 dp position bar that is also the
   seek target (tap anywhere on it; 14 dp hit slop), `m:ss / m:ss`, an 8 dp
   `--accent` unplayed dot, and a Stop button while loaded. A reply whose
   audio the host could not synthesize shows `Audio unavailable · Retry`
   (VOICE_SPEAK).
   After a "you" turn, while the agent's lifecycle is `working`, an
   agent-side typing-indicator bubble (`WorkingIndicator`: the agents tab's
   stepped spinner in `--chrome-dim` and `Working…`) sits at the end of the
   list; it goes when the reply lands or the agent leaves `working`.
3. **Readiness card** (`--chrome-raised`, radius 8), by `hostStatus.readiness`:
   `unknown` → `Checking voice on the host…`; `uvMissing` → `uv not found on
   this host` with the host's `detail` in mono and `Check again`;
   `modelMissing` → `Voice isn't set up on this host`, body `Downloads the
   speech models (564 MB) to the host, once.` (size from `modelDownloadBytes`),
   button `Set up voice` → consent dialog → VOICE_PROVISION; `provisioning`
   → phase label, a 4 dp progress bar (indeterminate while `totalBytes` is
   0) and `x MB of y MB · n%`; `ready` → no card.
4. **Mic** (96 dp `--accent` disc, label `Hold to talk` 16 sp semibold):
   press-in records and press-out sends. Swipe left to lock; releasing then
   keeps recording, the conversation stays scrollable, and the first tap
   anywhere on the talk pane (its controls row included) stops and sends
   without starting another take. End is disabled while locked. Swipe right stops and discards the take without transcription
   or terminal input. While listening, a labelled lock destination appears to
   the left of the mic and a labelled trash/discard destination to the right;
   the active destination highlights as the mic follows the horizontal drag.
   A locked recording carries the lock mark on the mic. `--danger` with a
   pulsing ring while recording (`Listening…`, or
   `Locked · tap here to send`), a spinner while `Transcribing…` /
   `Sending…`.
   Disabled (40 % opacity, with the reason under the label) when not
   connected, the agent is gone, or the host is not `ready`. A departed
   agent's pane may remain as a shell, so its presence alone never keeps voice
   input enabled. Presence is rechecked after transcription and again before
   Enter, and both input requests carry an agent guard that the host validates,
   so a confirmed departure cannot submit an in-flight utterance into the
   shell left behind even while its event is still travelling to the phone.

Controller states (`VoiceSession.phase`): `idle` → `recording` (press-in;
any playback stops), optionally → `recordingLocked`, then → `transcribing` (recorder stopped, file read and
deleted, VOICE_TRANSCRIBE in flight) → `sending` (a "you" turn appended,
`TERMINAL_INPUT` of `utf8(transcript)` as a paste, then a `0d` keystroke
after `SUBMIT_DELAY_MS`, the terminal Send's shape, §9.5) → `idle`. Releases
under 300 ms are discarded; an empty transcript toasts `Didn't catch that.`
and sends nothing. Refusals toast per `voiceErrors.ts` (voice-mode-plan.md
§4.6) and re-probe STATUS when the code changes readiness. A
`voice_uv_missing` / `voice_model_missing` / `voice_provisioning` refusal of
STATUS or SESSION is shown as the card's readiness, not toasted. A denied
microphone permission disables the mic with a hint (`recorderError`).
Cancellation passes through `canceling` until the native recorder has stopped,
so another hold cannot race a recorder teardown.

Session lifecycle: the controller is created on the first open and lives in
`voiceRegistry` until End session, across navigation and backgrounding. Screen
focus → `voiceStatus(warm: true)`, `voiceSession(agentId)`, recorder
prepared, and the newest unplayed reply plays. The registration is sent once the host
accepts it, then re-sent every 5 min and on every reconnect (a reconnect to
the same host keeps the sessions; a disconnect or another host disposes
them). A pushed `EVENT_KIND_VOICE_REPLY`
replaces the previous reply's MP3 (`<cache>/voice/<agent>.mp3`; stopping
it if it was playing), appends the reply unplayed, and auto-plays it only
when the screen is focused, the app is active, persisted `voiceAutoPlay` is on,
and the microphone is not listening. A reply received on the focused screen
while recording is never auto-played later; its Play control remains
available. Otherwise it plays on the next focus / foreground, including a
reply for this session that arrived while another session was recording.
Replies for agents without a session are ignored. Reply audio is heard only on
its own screen: leaving the screen or backgrounding the app stops the reply and
destroys the native player, so the OS cannot resume it elsewhere. A reply cut
off this way stays stopped and does not replay on return. On Android with
`voicePlayScreenOff` on (the default), turning the phone off on the Voice
screen is the exception: the reply keeps playing and new ones auto-play until
the phone is unlocked into another app. The session refresh and the Enter
after a transcript run on the background clock, because Android freezes JS
timers while the app is backgrounded. End session sends `voiceSession("")`, deletes the file
and forgets the session; a user disconnect disposes every session locally.
Leaving the Voice screen while a locked take is active sends it. Leaving while
a take is held, or backgrounding during either kind, cancels it, deletes its
file and releases the microphone.

Agent identity lifecycle is separate from the local Voice-session lifecycle.
The initial agent ID normally becomes the immutable session/controller key; if
that deterministic ID is reused while its retired session is still live, the
new session receives a bounded local suffix instead of overwriting the old
controller. When one ordered Agent State event explicitly retires an
empty-native-ID record and inserts a same-adapter agent with a non-empty native
session ID on the same non-empty pane, the registry deletes the old remote-ID index,
indexes the same controller under the native ID, and updates only the session's
remote `agentId` and route. The screen then reads presence, lifecycle, title,
working state and notification focus from that effective ID while messages and
phase remain under the stable key. Recording, playback, autoplay suppression
and pending work are neither restarted nor replayed. The host performs the
matching bounded registration transfer after durable agent persistence, prunes
dead/expired contenders, queues Agent State, and only then dispatches a Stop
reply. One ingest-order lock prevents concurrent hooks from reversing that
ordinary-path sequence. An independent retirement remains unavailable;
different adapter/pane/server events never promote, and multiple live session
candidates are rejected rather than merged.

Accepted overload limit: if the existing bounded control-event queue is already
full at the exact promotion publication, its normal `RESYNC_REQUIRED` recovery
can replace the Agent State handoff and the local Voice session may become
unavailable. Voice adds no blocking/async priority lane, retry timer, alias
history, or snapshot-based identity inference for this exceptional case.

Reconnect re-registers a session under the promoted ID once the phone has
observed the handoff. A disconnect that overlaps the first native event is a
separate accepted limit: the reconnect snapshot has no retired-ID relationship,
so it cannot retarget a still-local manual-ID session without the rejected alias,
snapshot-inference or protocol state.

Performance: only the `ReplyPlayer` subscribes to `playback` (4 Hz ticks)
and only the card to `hostStatus`; the list re-renders per turn. Nothing in
`features/voice/` other than `voiceRegistry.ts` (pure TypeScript) is imported
until the screen mounts; the recorder, player and file adapter are created
once, on the first render.

---

**The talk pane.** Everything under the readiness card is one press target:
the `MicButton` `Pressable` fills the pane, and the disc inside it is a visual
anchor, not the hit area, so a thumb anywhere on the lower part of the screen
starts recording (`pressRetentionOffset` 160 keeps a drifting hold alive).
The row above the surface holds one speed button (`SpeedButton`: cycles
1× → 1.5× → 2× → 1×, `prefsStore.voicePlaybackRate`, applied to the loaded
reply through `VoicePlayer.setRate`, pitch corrected), an autoplay toggle
(`prefsStore.voiceAutoPlay`, default on), and the `Bigger` / `Smaller` toggle
(`prefsStore.voiceBigPane`): in the large mode the pane takes
`BIG_PANE_FRACTION` (70 %) of the window and the list keeps the rest, re-pinned
to its end on every layout so the newest turn stays visible. All three preferences
persist with the Agents list mode.

Settings also contains `Keep screen awake in Voice`
(`prefsStore.voiceKeepAwake`, default off). Its wake lock exists only while a
Voice route is focused and the app is active; navigation and backgrounding
release it, and returning reacquires it when the setting remains enabled.

**Tones and haptics.** The screen is used without looking at it, so each step
the eye would otherwise confirm gets a short quiet tone (`VoiceTones`, three
bundled WAV clips under `assets/tones/`, 70–165 ms: an up-tick for sent, one
note for working, a low down-tick for failed) and a haptic pattern
(`VoiceHaptics`, expo-haptics). The press itself is haptic only: a medium
impact when the recorder actually starts capturing, a light impact when the
host acknowledges the transcript in the pane, the `Success` notification
pattern on the agent's lifecycle edge into `working` while the last turn is
the user's (once per utterance; not when the agent was already working, which
means it has not reached this message, and not for a screen that opens onto
an agent mid-turn), and the `Error` pattern when the microphone, transcription
or input step fails. An empty transcript is a toast, not an error pattern.

The header's back arrow is `BackIcon`, an SVG on the transport marks' grid,
so it centres on the title's line where the text glyph sat low.

## 10. Visual design tokens and WebView bundles

### 10.1 Tokens (`src/ui/tokens.ts`)

Import palette values from `@muxflow/client-core`; desktop's generated palette
CSS and mobile use this shared source. Mobile metrics and typography stay in
`src/ui/tokens.ts`. The phone is dark-only in v1:

```
chromeBg #282c34   chromeRaised #2c313a   chromeHairline #313640   chromeBorder #3e4451
chromeHover #2f343e   chromeSelected #353b45
ink #c4c8c6   inkStrong #ffffff   dim #8f96a1   faint #636b78
accent #7aa6da   accentInk #282c34   accentWash rgba(122,166,218,0.12)
danger #cc6566   dangerInk #e79596   dangerWash rgba(204,101,102,0.13)
ok #28c840   warn #febc2e
termBg #282c34   termFg #ffffff   term2 #b6bd68 (green)   term3 #f0c674 (yellow)   term5 #b294bb (purple)
```

Type: platform system sans (Roboto on Android) for chrome; JetBrains Mono for terminal,
paths, keys, and plain file view. Sizes given per screen above. Corner
radius 8 dp on cards and pills, 12 dp on sheets.

Reading surfaces and dialog copy follow the system font scale. Labels inside
fixed-height chrome (app bars, list rows, status strips, terminal chips and
voice controls) cap at 1.3× and stay on one line; their flexible text columns
have `minWidth: 0` so long host, session and agent names truncate instead of
painting beneath trailing controls.

### 10.2 Terminal WebView bundle (`webview/terminal/index.html`)

One HTML file with xterm.js and the fit addon inlined (built by
`scripts/build-webview.mjs` with esbuild, output to
`assets/webview/terminal.html`). Loaded via `source={{ html }}` with
a fixed `https://terminal.muxflow.invalid/` base URL, an exact origin allowlist,
all other navigations refused, `javaScriptEnabled`, and `allowFileAccess` off.
Messages from any source other than that fixed document origin or URL are
ignored; this binds the terminal-input bridge below to the bundled page rather
than to any document an OSC link might try to open.

The theme object passed to xterm is the desktop's terminal palette
(`--term-*` from `tokens.css`, all 16 ANSI colours) — copy it. Font
family `"JetBrains Mono"` loaded via `@font-face` from a base64 data URI
embedded at build time.

Bridge protocol (JSON via `postMessage` / `window.ReactNativeWebView.postMessage`):

| direction | message |
| --- | --- |
| RN → page | `{ t: "init", fontSize }` → create the terminal at the measured size and that font size, or apply the size to the existing terminal and re-measure |
| RN → page | `{ t: "seed", b64 }` → `term.reset(); term.write(bytes)` |
| RN → page | `{ t: "out", b64 }` → `term.write(bytes)` |
| RN → page | `{ t: "measure" }` → page re-measures and answers `size` |
| page → RN | `{ t: "size", cols, rows }` after init and after every resize of the WebView |
| page → RN | `{ t: "ready" }` after init |
| page → RN | `{ t: "written", bytes }` after each write callback (used by §7.7 credit) |
| page → RN | `{ t: "input", b64 }` for alternate-screen wheel input encoded by xterm; RN sends the bytes as `TERMINAL_INPUT` |
| page → RN | `{ t: "copy", text }` only when the user taps the floating Copy action; RN writes the already-cleaned selection to the system clipboard |
| page → RN | `{ t: "openLink", href }` after a terminal link tap; RN accepts only HTTP(S) and hands it to the system browser |
| page → RN | `{ t: "openFile", path }` after a detected file-path tap; RN resolves it with the captured pane route before opening §9.7 |

The page sends no general keyboard input: xterm stdin stays disabled except
during the synchronous synthetic-wheel dispatch above. Typing into the
WebView therefore does nothing; text input still goes only through the chips
and input bar.

### 10.3 Markdown WebView bundle (`webview/markdown/index.html`)

Inlines `marked` and `DOMPurify`. Exposes `{ t: "render", source }` → runs
`renderSafeMarkdown(source)` from `@muxflow/markdown`, including its
`SAFE_LINK_URL` and `SAFE_EMBEDDED_IMAGE` rules, and sets `innerHTML`.
Link clicks are intercepted and posted as `{ t: "link", href }`; RN opens
`http(s)` and `mailto` with `Linking.openURL`, opens a relative file path
resolved against the document (as its images are) in a new file viewer, and
ignores everything else.
Styles: body 16 px Roboto on `chromeBg` with `ink`; headings `inkStrong`;
code `JetBrains Mono` 13 px on `chromeRaised`; tables with `chromeBorder`
hairlines and horizontal scroll; max width 100 %.

---

## 11. Files protocol details

### 11.1 Streams

`OPEN_FILE_STREAM` answers on the **same request id**: first an `Envelope`
with `fileStream.header`, then zero or more with `fileStream.data`
(`offset` increasing; `eof` on the last), then the `response`. The client
must associate by `requestId` (and double-check `fileStream.operationId`).
The `response` resolves the promise; body frames are delivered to a
per-request sink. `fileStream` frames may interleave with unrelated
events — do not assume they are contiguous.

**File bodies require a bulk connection.** The host classifies
`OPEN_FILE_STREAM` as `Lane::Bulk`
(`apps/host/src/service/requests/operation_policy.rs`) and answers it on the
control connection with `bulk_connection_required: file bodies are allowed
only on an independent bulk connection`. There is no control-lane way to read a
file, so the Files feature opens a second `bridge --stdio` exec channel on
the same SSH session and handshakes it as a bulk lane
(`HostConnection` with the `bulk` option):

- `Envelope{ requestId: 1, clientHello: { bulkConnection: true, expectedServerIdentity: <control serverHello.serverIdentity>, connectionEpoch: <the control connection's epoch> } }`
  and **no** Subscribe (a control operation; refused on a bulk lane).
- The `ServerHello` must pass the §7.3 contract checks and must echo
  `serverIdentity` and `connectionEpoch`; otherwise `failed`. It advertises
  `terminalOutputWindowBytes: 0` — no credit, no events, no terminal.
- Only `OPEN_FILE_STREAM` goes there. `RESOLVE_ACTIVE_ROOT` and
  `LIST_DIRECTORY` stay on the control connection (`Lane::Control`).
- Open it lazily the first time a file is opened; close it on disconnect
  (a reconnect of the control lane changes the epoch, so the bulk lane is
  re-dialled with the new binding).

The phone requests 64 KiB chunks and a 2 MiB text limit. The host sends
classification and metadata alone above the viewer's limits. Images and
PDFs allow 25 MiB, reduced to 8 MiB for Markdown images. The page requests
nearby images one at a time. Leaving a file or directory cancels pending
reads. The client checks limits again before displaying any body.

### 11.2 Active root

`RESOLVE_ACTIVE_ROOT` returns the directory the Explorer should show for a
pane: the pane's current working directory, or the Git worktree root
containing it when `gitWorktree === true`. Pass `knownRootToken` on
re-resolution so the host can answer `rootUnchanged` cheaply. Re-resolve
when the Files screen regains focus (React Navigation `focus` event) and
when an `ACTIVE_ROOT` event arrives for that pane.

---

## 12. Error handling matrix

| condition | detection | user-visible result |
| --- | --- | --- |
| Host unreachable | ssh `closed` reason `connectFailed` | strip: `"Couldn't reach {host}:{port}."`; auto-retry per §7.2 |
| Auth rejected | `authFailed` | full-screen on `/home`: `"{host} rejected this phone's SSH login. Over Tailscale SSH, check the tailnet's SSH policy; otherwise add the key under Your SSH key to ~/.ssh/authorized_keys on the host."` button `"Your SSH key"` |
| No SSH key on this phone | `noKey` | Full screen on `/home` with `"This phone has no SSH key. Tailscale SSH doesn't need one — check your tailnet's SSH policy. For direct SSH, generate a key and append the public key to ~/.ssh/authorized_keys on the host."` and a `"Your SSH key"` button |
| Helper missing | `closed` with `exitCode === 127` | full-screen: `"muxflow-host isn't installed on this host. Install it from the Muxflow desktop app (Settings → Connection)."` |
| Helper prints a usage error / other exit | `exitCode` non-zero, not 127 | strip with the first stderr line; retry per §7.2 |
| Helper incompatible | §7.3 checks | full-screen with the §7.3 message; button `"Reconnect now"` |
| Network drops mid-session | `networkLost` | strip countdown; reconnect; terminals reseed |
| Sequence gap | §7.4 | silent reconnect; log |
| Request timeout | 20 s | toast `"The host didn't answer in time."`; the initiating screen shows its own Retry. Three in a row with 15 s of silence → silent reconnect (§7.5) |
| Host `error` frame, `retryable=false` | §7.4 | toast with `displayMessage`; reconnect |
| Android kills the process despite the service | on next launch, `lastHostId` is set | auto-connect to `lastHostId` on cold start and go to `/home` as a tap on its row does (not when another screen is already over Hosts); no notification is lost that was already posted |
| Window at the laptop's size while the phone types | topology snapshot vs the grid last sent (§7.6 step 7) | none; the next input here takes the size back, rate-limited (D6) |

Logging: `console.log` prefixed `[muxflow]`; one always-on, memory-only flight
recorder keeps the newest 1,000 events or 256 KiB, whichever bound is reached
first. It is viewable from the Connection sheet (`"Show log"` text button)
and copyable with a current app/device/session snapshot. No log is persisted or
leaves the phone, and process death clears it.

---

## 13. Notifications

Channel `agents` (importance HIGH, sound default, vibration default),
created at first launch. Ask for `POST_NOTIFICATIONS` the first time a host
reaches `connected`; if denied, show once on the Agents tab a dismissible
banner `"Notifications are off. You won't hear when an agent needs you."`
with `"Open settings"`.

Decision rule, run for every `AGENT_STATE` event and for every agent in a
reconciling snapshot (port from
`apps/desktop/src/features/agents/notifications.ts::decideAgentNotification`,
simplified to the fields the phone has):

1. Let `prev` be the stored record (may be undefined), `next` the incoming.
2. `attentionAdvanced = prev !== undefined && next.attentionGeneration > prev.attentionGeneration`.
3. `event = attentionAdvanced ? next.attentionKind : (next.lifecycle === "blocked" && prev?.lifecycle !== "blocked" ? "blocked" : undefined)`. If `event` is `""` or undefined → no notification.
4. If `next.attentionGeneration <= notificationWatermark` → no notification (already notified before this connection).
5. If the same `(agentId, attentionGeneration)` was already notified in this process → no notification.
6. If `focusedPaneId === next.route.paneId` and the app is in the foreground → no notification.
   Nor for a `completed` event of the agent a talk is on with (Android), in
   the foreground or not: the talk reads its reply aloud. `blocked` still
   notifies.
7. Otherwise post: title `"{workspace} · {agentTitle}"`, where `agentTitle`
   is the same status-glyph-stripped terminal/task name shown beside the
   agent's status mark (falling back to its assigned or adapter name); body
   `"Needs your input"` for blocked, `"Finished"` for completed; `data`
   `{ agentId, paneId, sessionId, attentionGeneration }`; tag = `agentId`
   (so a newer notification replaces the older one for the same agent).
   Remember `(agentId, attentionGeneration)`.

Tap on a notification: open the app to `/terminal/{paneId}` and call
`agentMarkSeen(agentId, attentionGeneration)`. A tap that launches the app
opens the pane once the launch connection is up, and only if that host is
the one that posted the notification. Dismissing does nothing.
When an agent's `needsAttention` becomes false for any reason (seen on
desktop, retired), cancel its notification by tag.

---

## 14. Security

- Private key: generated on-device, stored in `EncryptedSharedPreferences`
  (AES-256, Keystore-backed master key), never exported, never logged.
- Host keys: TOFU with an explicit fingerprint dialog (§9.10). Mismatch is
  a hard failure.
- No secret ever appears in the diagnostic recorder. Producers omit user and
  terminal content, and the central sink redacts key bodies and common
  credential/token forms before console or memory receives them.
- The WebViews load only inlined, build-time HTML; `originWhitelist` is
  `['about:blank']` after load; remote content is impossible. Markdown is
  sanitised with the desktop's exact DOMPurify configuration.
- The app never sends clipboard contents anywhere (the desktop protocol
  has a write-only clipboard event; the phone ignores it).
- The connection speaks the host's protocol as a normal client; every
  server-side authorisation boundary (root tokens, expected server
  identity) is respected by passing exactly the tokens the host issued.
- `RECORD_AUDIO` (added by the `expo-audio` config plugin; background
  playback and recording are switched off, so no extra foreground-service
  type) is used only while the Hold-to-talk button is held on the Voice
  screen (§9.11). When prepared, and again immediately before each recording,
  the recorder prefers a connected Bluetooth HFP/SCO microphone, then a wired
  headset (and USB inputs on platforms that enumerate them); unsupported
  devices retain the system-selected route. Android's temporary Bluetooth SCO
  route is cleared after recording so replies return to normal headset
  playback. Recordings are read
  once, sent to the connected host over
  the SSH channel, and deleted; the only audio kept is the newest reply MP3
  under the app cache, removed on End session. No audio goes anywhere else.

---

## 15. Testing

Unit (vitest, `apps/mobile`):

- `framing.test.ts` — the split/merge cases from §7.1.
- `HostConnection.test.ts` — handshake against a fake byte pipe: happy path;
  missing credit window; refused bulk identity; sequence gap → reconnect; ack
  accounting (§7.7).
- `selectors.test.ts` — display state and sort order (port the relevant
  desktop tests).
- `notifications.test.ts` — the seven-step decision rule, one test per step.
- `agentLabels.test.ts` — ported verbatim.
- `voice/VoiceController.test.ts` — a scripted session through fakes for the
  connection, recorder, player and files (§9.11): open → status → session →
  hold/release → transcript → `TERMINAL_INPUT` paste then a `0d` keystroke → pushed
  reply → auto-play → background → second reply unplayed → focus → plays →
  End session deletes the file; plus empty transcript, short release,
  two sessions, registration refresh/reconnect, pause/seek/finish, Retry,
  refusal toasts, provisioning. `voiceStore.test.ts`, `voiceRegistry.test.ts`
  (event routing), `format.test.ts` (copy and §4.6 codes).
- `liveHost.test.ts` — drives the real `muxflow-host bridge --stdio`
  (`scripts/host-harness.ts` builds it with `cargo build -p muxflow-host` and
  runs it against a scratch `ADE_HOST_RUNTIME_DIR` and a private tmux socket)
  through the full §7.6 sequence, a bulk-lane file stream, and a
  hide/reveal cycle. Skipped when cargo or tmux is absent. Its `live:` output
  lines are the evidence behind §7.5–§7.7 and §17 Q1.

Integration (manual, recorded in `docs/mobile/qa.md` per release):

1. Fresh install → add host → key copied → connect → host key dialog → Agents list shows the desktop's agents.
2. Block an agent (ask Claude Code a question that needs approval) with the app in the background, screen off → notification within 5 s on Wi-Fi → tap → terminal shows the prompt → `y` + `Enter` → agent continues; desktop badge cleared.
3. Toggle Wi-Fi off/on → strip countdown → reconnect → terminal reseeds without duplication.
4. Files → open a Markdown plan → rendered; toggle Source; back.
5. 5 MB file → too-large placeholder; a PNG → image placeholder; `.git` hidden.
6. Kill the helper on the host (`muxflow-host daemon-stop`) → strip error → the bridge auto-starts the daemon on the next attempt → recovered.
7. Wrong key in `authorized_keys` → auth error screen with the key link.
8. Workspace `muxflow` → `New terminal` → type `claude` + `Enter` → Claude Code starts; it appears on the Agents tab and the desktop shows the new window in the same workspace.

Protocol regression: `pnpm test:protocol` in the repo root already exercises
the host; the mobile client is validated against a **real** host over SSH
in the integration list, not against mocks, before any release.

---

## 16. Work breakdown

Each milestone ends with a demo on a physical Android phone. Estimates are
for one engineer.

| M | Deliverable | Done when | Est. |
| --- | --- | --- | --- |
| M0 | Project skeleton: `apps/mobile`, Expo dev build runs, tokens, empty screens for every route, `protocol:gen` producing TS from the proto, CI check. | `pnpm android` shows the Hosts empty state; `pnpm check` and `pnpm test` pass. | 2 d |
| M1 | `muxflow-ssh` module: key generation, connect/exec/write/close, host-key event, foreground service. | A test screen runs `echo hi` over SSH on a real host and displays `hi`; the service notification appears. | 4 d |
| M2 | Protocol client: framing, handshake, subscribe, ordered events, credit acks, reconnect. Store populated. | Agents tab lists the desktop's agents with correct pills; pull-to-refresh works; Wi-Fi toggle reconnects. | 4 d |
| M3 | Terminal screen: WebView bundle, attach/seed/output/visibility, chips and input, sizing rule, `New terminal` row. | Integration tests 2 and 8 pass end to end. | 4 d |
| M4 | Notifications: channel, permission, decision rule, tap routing, cancel-on-seen. | Integration test 2 with screen off. | 2 d |
| M5 | Files + viewer: active root, listing, paging, hidden names, stream reader, Markdown and plain modes, placeholders. | Integration tests 4 and 5. | 4 d |
| M6 | Hosts UX polish: edit/forget, key screen, host-key dialogs, connection sheet, log viewer, error matrix. | Integration tests 1, 6, 7. | 2 d |
| M7 | Release: `eas.json` preview profile, signed APK, `docs/mobile/qa.md` filled in, README section. | APK installs from a link and passes the full integration list. | 1 d |

Total ≈ 23 working days.

---

## 17. Open questions (answer before M3)

1. **Seed and visibility ordering — answered (M2, live host test).**
   `ATTACH_TERMINAL` alone yields the `TERMINAL_SEED`: `terminal.rs::attach`
   runs with `make_visible = true`, which selects the session, registers the
   pane visible and queues the capture. `SET_TERMINAL_VISIBILITY(true)` after
   it is accepted and emits nothing further (0 additional seeds observed), so
   §7.6 no longer sends it on mount. `visible=false` with empty `data` **is**
   accepted, provided `terminalEpoch` is non-zero (`hide_with_checkpoint`
   refuses epoch 0 with `terminal visibility checkpoint epoch must be
   non-zero`; the phone uses its connection epoch, as the desktop does). The
   empty snapshot means the host cannot buffer the pane, so it releases it
   (`PANE_RESOURCE{ state: RELEASED, requiresSeed: true }`), delivers no
   output while hidden, and reseeds on reveal with the hidden output
   included. Two things the doc had wrong and §7.5/§7.6 now state:
   legacy `RESIZE_TERMINAL` must follow `SELECT_TERMINAL_SESSION`. Current
   clients use `RESIZE_TERMINAL_WINDOW` without that separate select. The
   pane/window ID of scoped terminal operations travels in `Request.scope`.
2. **Foreground service type.** `specialUse` is acceptable for a sideloaded
   APK. If the app is ever submitted to Google Play, expect to justify it
   or switch to `dataSync` with its runtime limits.
3. **Two phones / a phone plus a second desktop.** Each is a foreign client
   to the others; `window-size latest` arbitrates. No handling needed, but
   note it in `docs/mobile/qa.md` when testing with two devices.
4. **Attention on open vs. on view.** §9.3.1 marks an agent seen the moment
   its row is tapped. If that feels too eager in use, move the
   `agentMarkSeen` call to "seed rendered" in §7.6 step 1.
