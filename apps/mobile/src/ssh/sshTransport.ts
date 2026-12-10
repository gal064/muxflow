// A `Transport` (src/protocol/Transport.ts) over the `muxflow-ssh` native
// module: one exec channel running `muxflow-host bridge --stdio`, one
// `connectionId` per lane (§11.1 opens a second one for file bodies).
//
// The remote command is the desktop's, byte for byte — see
// `crates/desktop-core/src/connection/transport.rs`, which passes
// `$HOME/.local/bin/muxflow-host bridge --stdio` to ssh as a single argument
// and lets the login shell expand `$HOME`. sshj's `exec` hands the string to
// sshd the same way, so no `sh -lc` wrapper is added here.

import { base64ToBytes, bytesToBase64 } from "./base64";
import { describeTransportClose, firstStderrLine, type HostAddress } from "../features/hosts/errorMatrix";
import { muxflowSsh, type MuxflowSsh, type SshCloseReason, type SshEvent, type SshTarget } from "./MuxflowSsh";
import { TransportDialError, type Transport, type TransportClose, type TransportCloseReason } from "../protocol/Transport";

/** Verbatim from the desktop's SSH bridge command. */
export const BRIDGE_COMMAND = "$HOME/.local/bin/muxflow-host bridge --stdio";

/** What the §9.10 dialog is asked to decide. */
export interface HostKeyPrompt {
  connectionId: string;
  target: SshTarget;
  algorithm: string;
  fingerprintSha256: string;
}

export interface SshTransportOptions {
  connectionId: string;
  target: SshTarget;
  /** The fingerprint this host is already pinned to, or null for trust-on-first-use. */
  trustedHostKeyFingerprint: string | null;
  /** Defaults to the app-wide facade. */
  ssh?: MuxflowSsh;
  command?: string;
  /**
   * Resolves true to trust the presented key (§9.10 "Trust"), false to refuse
   * it. Absent means "never trust", which is what a lane that should have
   * inherited a pin wants.
   */
  onHostKey?: (prompt: HostKeyPrompt) => Promise<boolean>;
  /**
   * The channel died while `onHostKey` was still deciding: whatever is asking
   * the user must stop asking, because the answer has nowhere to go.
   */
  onHostKeyCancelled?: () => void;
  /** Every close, including the one that fails the dial, with §12 copy attached. */
  onClose?: (close: TransportClose) => void;
  /** Used only for the §12 copy; carries no port when absent. */
  hostAddress?: HostAddress;
  /**
   * Aborting closes the channel while it is still dialling. The native side
   * then cuts a login that is being held open (Tailscale SSH check mode) and
   * the dial rejects as `localClose`.
   */
  signal?: AbortSignal;
  log?: (line: string) => void;
}

const CLOSE_REASONS: Record<SshCloseReason, TransportCloseReason> = {
  hostKeyNotTrusted: "hostKeyNotTrusted",
  hostKeyMismatch: "hostKeyMismatch",
  authFailed: "authFailed",
  noKey: "noKey",
  connectFailed: "connectFailed",
  exited: "exited",
  closedByClient: "localClose",
  networkLost: "networkLost",
};

/**
 * Opens one bridge channel. Resolves once the remote command is running
 * (`connected`), rejects with a `TransportDialError` carrying the §12 row when
 * the channel closes first.
 */
export function openSshTransport(options: SshTransportOptions): Promise<Transport> {
  const ssh = options.ssh ?? muxflowSsh();
  const { connectionId, target } = options;
  const command = options.command ?? BRIDGE_COMMAND;
  const log = (line: string): void => options.log?.(`[muxflow] ssh.${connectionId} ${line}`);

  let dataListener: ((chunk: Uint8Array) => void) | undefined;
  let closedListener: ((close: TransportClose) => void) | undefined;
  /** stdout that arrived before the protocol client attached its listener. */
  let pendingData: Uint8Array[] = [];
  let pendingClose: TransportClose | undefined;
  let firstStderr: string | undefined;
  let connected = false;
  let settled = false;
  let closedByUs = false;
  let refusedHostKey = false;
  let hostKeyPending = false;
  let unsubscribe = (): void => {};

  return new Promise<Transport>((resolve, reject) => {
    const finish = (raw: { reason: SshCloseReason; exitCode: number | null }): void => {
      unsubscribe();
      if (hostKeyPending) {
        hostKeyPending = false;
        options.onHostKeyCancelled?.();
      }
      // The native module reports a host key the user refused as
      // `closedByClient`, because refusing it means closing the channel; the
      // JS side is the one that knows why, so it names the reason (§12).
      const reason: TransportCloseReason = refusedHostKey
        ? "hostKeyNotTrusted"
        : closedByUs
          ? "localClose"
          : CLOSE_REASONS[raw.reason];
      const base: TransportClose = {
        reason,
        ...(raw.exitCode === null ? {} : { exitCode: raw.exitCode }),
        ...(firstStderr === undefined ? {} : { message: firstStderr }),
      };
      // Every close carries the §12 copy for the row it lands in.
      const close: TransportClose = {
        ...base,
        message: describeTransportClose(base, options.hostAddress).message,
      };
      log(`closed reason=${close.reason} exit=${String(raw.exitCode)}`);
      options.onClose?.(close);
      if (!settled) {
        settled = true;
        reject(new TransportDialError(close));
        return;
      }
      if (closedListener) closedListener(close);
      else pendingClose = close;
    };

    // The user disconnected while this channel was still dialling: the close
    // reaches the native side as `closedByClient`, which `finish` reports as
    // `localClose`; `HostConnection` has already stopped wanting the result.
    const onAbort = (): void => {
      if (settled || closedByUs) return;
      closedByUs = true;
      log("dial.aborted");
      ssh.close(connectionId).catch((error: unknown) => log(`close.failed ${describe(error)}`));
    };
    options.signal?.addEventListener("abort", onAbort);
    const removeNativeListener = ssh.addListener((event: SshEvent) => {
      if (event.connectionId !== connectionId) return;
      switch (event.type) {
        case "hostKey": {
          log(`hostKey ${event.algorithm} ${event.fingerprintSha256}`);
          hostKeyPending = true;
          const decide = options.onHostKey?.({
            connectionId,
            target,
            algorithm: event.algorithm,
            fingerprintSha256: event.fingerprintSha256,
          }) ?? Promise.resolve(false);
          void decide.then(
            (trusted) => {
              hostKeyPending = false;
              if (settled && !connected) return; // the channel is already gone
              if (!trusted) {
                refusedHostKey = true;
                // Releases the verifier: the native side stops waiting for a
                // decision once nothing is left that would use the answer.
                void ssh.close(connectionId).catch(() => undefined);
                return;
              }
              ssh.trustHostKey(connectionId, event.fingerprintSha256).catch((error: unknown) => {
                log(`trustHostKey.failed ${describe(error)}`);
              });
            },
            (error: unknown) => {
              hostKeyPending = false;
              log(`hostKey.decision.failed ${describe(error)}`);
              refusedHostKey = true;
              void ssh.close(connectionId).catch(() => undefined);
            },
          );
          return;
        }
        case "connected":
          if (settled) return;
          connected = true;
          settled = true;
          log("connected");
          resolve(transport);
          return;
        case "data": {
          const bytes = base64ToBytes(event.base64);
          if (bytes.length === 0) return;
          if (dataListener) dataListener(bytes);
          else pendingData.push(bytes);
          return;
        }
        case "stderr":
          firstStderr ??= firstStderrLine(event.text);
          // Remote stderr is untrusted free-form content. Keep it for the
          // user-visible close message, but never put it in copied diagnostics.
          log(`stderr chars=${event.text.length}`);
          return;
        case "closed":
          finish(event);
      }
    });

    const transport: Transport = {
      write(bytes) {
        if (bytes.length === 0) return;
        ssh.write(connectionId, bytesToBase64(bytes)).catch((error: unknown) => {
          // A failed write means the channel is going away; its `closed` event
          // is what drives the state machine, so this only needs a log line.
          log(`write.failed ${describe(error)}`);
        });
      },
      onData(listener) {
        dataListener = listener;
        const buffered = pendingData;
        pendingData = [];
        for (const chunk of buffered) listener(chunk);
      },
      onClosed(listener) {
        closedListener = listener;
        if (pendingClose) {
          const close = pendingClose;
          pendingClose = undefined;
          listener(close);
        }
      },
      close() {
        if (closedByUs) return;
        closedByUs = true;
        ssh.close(connectionId).catch((error: unknown) => log(`close.failed ${describe(error)}`));
      },
    };

    unsubscribe = () => {
      removeNativeListener();
      options.signal?.removeEventListener("abort", onAbort);
    };

    const dial = ssh.connect(connectionId, target, command, options.trustedHostKeyFingerprint);
    // Already aborted before the native call was even issued: close right
    // behind it rather than leaving a channel nobody will use.
    if (options.signal?.aborted) onAbort();
    dial.catch((error: unknown) => {
      if (settled) return;
      settled = true;
      unsubscribe();
      // Same reason as in `finish`: the dial is over, so a dialog still asking
      // about this channel has nowhere to send its answer. Leaving it parked
      // would keep `hostKeyStore` busy and silently refuse every later prompt.
      if (hostKeyPending) {
        hostKeyPending = false;
        options.onHostKeyCancelled?.();
      }
      // The native side may already own a thread and a client for this id;
      // `close` is idempotent, so releasing it here costs nothing.
      void ssh.close(connectionId).catch(() => undefined);
      const close: TransportClose = {
        reason: "connectFailed",
        message: describeTransportClose({ reason: "connectFailed" }, options.hostAddress).message,
      };
      log(`connect.failed ${describe(error)}`);
      options.onClose?.(close);
      reject(new TransportDialError(close));
    });
  });
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
