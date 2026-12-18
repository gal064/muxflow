// Whether a newer Muxflow release has been published. This reads the small
// manifest the release workflow attaches to every GitHub release so the home app
// bar can offer the update. `releases/latest` never resolves to a draft or a
// pre-release, so a version appears here only once it has been published. The
// desktop runs the same check (crates/desktop-core/src/update_check.rs).

import { createStore, type StoreApi } from "zustand/vanilla";

export const MANIFEST_URL = "https://github.com/gal064/muxflow/releases/latest/download/latest.json";
export const LATEST_RELEASE_URL = "https://github.com/gal064/muxflow/releases/latest";
/** At launch, then on return to the foreground once a day has passed. */
export const UPDATE_CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;

export interface AvailableUpdate {
  version: string;
}

type Version = readonly [number, number, number];

/** A strict `X.Y.Z`: the only shape release/set-version.sh writes. */
export function parseVersion(value: unknown): Version | undefined {
  if (typeof value !== "string") return undefined;
  const match = /^(\d+)\.(\d+)\.(\d+)$/u.exec(value);
  return match ? [Number(match[1]), Number(match[2]), Number(match[3])] : undefined;
}

function newer([major, minor, patch]: Version, [runningMajor, runningMinor, runningPatch]: Version, runningIsRc: boolean): boolean {
  if (major !== runningMajor) return major > runningMajor;
  if (minor !== runningMinor) return minor > runningMinor;
  return patch > runningPatch || (patch === runningPatch && runningIsRc);
}

/**
 * The update to offer, or null when the running app is the newest. Throws for
 * a manifest it cannot trust, which the caller treats like a failed fetch.
 */
export function evaluateManifest(runningVersion: string, manifest: unknown, runningIsRc = false): AvailableUpdate | null {
  const running = parseVersion(runningVersion);
  if (!running) throw new Error(`unreadable running version: ${runningVersion}`);
  const fields = typeof manifest === "object" && manifest !== null ? (manifest as Record<string, unknown>) : {};
  const published = parseVersion(fields.version);
  if (!published) throw new Error("unreadable update version");
  if (typeof fields.tag === "string" && fields.tag.includes("-rc.")) return null;
  return newer(published, running, runningIsRc) ? { version: fields.version as string } : null;
}

/** The APK attached to the latest release; release.yml names it. */
export function apkUrl(version: string): string {
  return `${LATEST_RELEASE_URL}/download/muxflow-${version}-android.apk`;
}

export interface UpdateState {
  update: AvailableUpdate | null;
  checkStatus: "idle" | "checking" | "checked" | "failed";
  downloading: boolean;
}

export const updateStore: StoreApi<UpdateState> = createStore<UpdateState>(() => ({
  update: null,
  checkStatus: "idle",
  downloading: false,
}));

export interface UpdateCheckDeps {
  runningVersion: string;
  runningIsRc: boolean;
  fetchManifest(): Promise<unknown>;
  now(): number;
  /** Calls back whenever the app returns to the foreground. */
  onForeground(callback: () => void): void;
  log(message: string): void;
}

/**
 * Checks at launch and on foreground once a day has passed. The returned
 * action skips that delay. Both keep the previous offer if a request fails.
 */
export function startUpdateCheck(
  deps: UpdateCheckDeps,
  store: StoreApi<UpdateState> = updateStore,
): () => Promise<void> {
  let lastAttempt = Number.NEGATIVE_INFINITY;
  const run = async () => {
    if (store.getState().checkStatus === "checking") return;
    lastAttempt = deps.now();
    store.setState({ checkStatus: "checking" });
    try {
      const manifest = await deps.fetchManifest();
      const update = evaluateManifest(deps.runningVersion, manifest, deps.runningIsRc);
      store.setState({ update, checkStatus: "checked" });
    } catch (error) {
      store.setState({ checkStatus: "failed" });
      deps.log(`update.check.failed ${error instanceof Error ? error.message : String(error)}`);
    }
  };
  void run();
  deps.onForeground(() => {
    if (deps.now() - lastAttempt >= UPDATE_CHECK_INTERVAL_MS) void run();
  });
  return run;
}
