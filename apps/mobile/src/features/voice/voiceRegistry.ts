// Voice sessions belong to tmux panes. A controller lives here from the first
// use of voice on an agent's screen for as long as the host is, so
// navigation, reconnects, and root agent identity changes do not replace it.

import { EventKind, type HostEvent } from "../../protocol/gen/envelope_pb";
import { log } from "../../session/log";
import { VoiceController, type VoiceControllerOptions } from "./VoiceController";
import { VoiceRecorderCoordinator } from "./recorderCoordinator";
import { provisionFromProto, voiceStore, type VoiceStore } from "./voiceStore";

export type VoiceSessionOptions = Omit<VoiceControllerOptions, "recorderCoordinator" | "sessionKey" | "store">;

export class VoiceRegistry {
  private readonly controllers = new Map<string, VoiceController>();
  private readonly recorderCoordinator = new VoiceRecorderCoordinator();
  private serverIdentity: string | undefined;

  constructor(private readonly store: VoiceStore, private readonly log?: (line: string) => void) {}

  open(options: VoiceSessionOptions): VoiceController {
    this.selectServer(options.serverIdentity);
    const sessionKey = this.key(options.serverIdentity, options.paneId);
    const existing = this.controllers.get(sessionKey);
    if (existing) {
      existing.retarget(options.paneId, options.sessionId);
      return existing;
    }
    const controller = new VoiceController({
      ...options,
      sessionKey: options.paneId,
      recorderCoordinator: this.recorderCoordinator,
      store: this.store,
    });
    this.controllers.set(sessionKey, controller);
    return controller;
  }

  get(paneId: string): VoiceController | undefined {
    return this.serverIdentity === undefined
      ? undefined
      : this.controllers.get(this.key(this.serverIdentity, paneId));
  }

  async end(paneId: string): Promise<void> {
    if (this.serverIdentity === undefined) return;
    const sessionKey = this.key(this.serverIdentity, paneId);
    const controller = this.controllers.get(sessionKey);
    if (!controller) return;
    this.controllers.delete(sessionKey);
    await controller.endSession();
    // Clearing is connection-wide, so every surviving pane registers again.
    for (const survivor of this.controllers.values()) survivor.reregister();
  }

  /** Voice mode was left on one pane. Clearing is connection-wide, so every other pane registers again. */
  async release(controller: VoiceController): Promise<void> {
    if (!(await controller.release())) return;
    for (const other of this.controllers.values()) if (other !== controller) other.reregister();
  }

  /**
   * A topology snapshot names the panes alive on `serverIdentity`. Controllers
   * for any other pane are forgotten locally: the pane is gone, so nothing can
   * End it, and its refresh would hold a host session slot. No `voiceSession("")`
   * goes out — that clears every pane on the connection — and the host drops a
   * closed pane's registration itself. An empty set is treated as a transient
   * snapshot, not "every pane closed". The controller on screen is kept so its
   * transcript and playback survive the pane, as is one with a take on its way,
   * which then says it was not sent; a later snapshot forgets them.
   */
  reconcilePanes(serverIdentity: string, livePaneIds: ReadonlySet<string>): void {
    if (livePaneIds.size === 0 || this.serverIdentity !== serverIdentity) return;
    for (const [sessionKey, controller] of this.controllers) {
      const { paneId } = controller.target;
      if (livePaneIds.has(paneId) || controller.isFocused || controller.pendingSubmission !== undefined) continue;
      this.controllers.delete(sessionKey);
      controller.dispose();
      this.log?.(`[muxflow] voice pane=${paneId} forgotten (pane gone)`);
    }
  }

  /** A talk gave the microphone back: the session whose screen is in front readies its recorder again. */
  rearm(): void {
    for (const controller of this.controllers.values()) if (controller.isFocused) controller.onAppActive();
  }

  /** Settles when every utterance now on its way to a pane has landed or failed; undefined when none is. */
  pendingSubmissions(): Promise<void> | undefined {
    const pending = [...this.controllers.values()].flatMap((controller) => controller.pendingSubmission ?? []);
    return pending.length > 0 ? Promise.allSettled(pending).then(() => undefined) : undefined;
  }

  onVoiceEvent(event: HostEvent): void {
    if (event.kind === EventKind.VOICE_PROVISION) {
      const progress = event.voice?.provision;
      if (progress) this.store.getState().applyProvisionProgress(provisionFromProto(progress));
      return;
    }
    if (event.kind !== EventKind.VOICE_REPLY) return;
    const reply = event.voice?.reply;
    if (!reply) return;
    const controller = this.controllers.get(this.key(reply.serverIdentity, reply.paneId));
    if (!controller) {
      this.log?.(`[muxflow] voice reply server=${reply.serverIdentity.slice(0, 12)} pane=${reply.paneId} ignored (no session)`);
      return;
    }
    controller.onVoiceReply(reply, event.voice?.status?.detail ?? "");
  }

  onConnected(serverIdentity: string): void {
    this.selectServer(serverIdentity);
    for (const controller of this.controllers.values()) controller.onConnected();
  }

  onServerChanged(serverIdentity: string): void {
    this.selectServer(serverIdentity);
  }

  disposeAll(): void {
    for (const controller of this.controllers.values()) controller.dispose();
    this.controllers.clear();
    this.serverIdentity = undefined;
    this.store.getState().resetHostStatus();
  }

  private selectServer(serverIdentity: string): void {
    if (this.serverIdentity === undefined) {
      this.serverIdentity = serverIdentity;
      return;
    }
    if (this.serverIdentity === serverIdentity) return;
    for (const controller of this.controllers.values()) controller.dispose();
    this.controllers.clear();
    this.serverIdentity = serverIdentity;
  }

  private key(serverIdentity: string, paneId: string): string {
    return `${serverIdentity}\u0000${paneId}`;
  }
}

export const voiceRegistry = new VoiceRegistry(voiceStore, log);
