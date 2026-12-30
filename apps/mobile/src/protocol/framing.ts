// 4-byte big-endian length prefix + protobuf Envelope body (design doc §7.1).
// One-to-one port of `encode_frame` and `FrameAccumulator` in
// crates/protocol/src/lib.rs.

import { fromBinary, toBinary } from "@bufbuild/protobuf";
import { EnvelopeSchema, type Envelope } from "./gen/envelope_pb";
import contract from "./gen/host_contract.json";

export const MAX_FRAME_BYTES = contract.maxFrameBytes;

export class FrameTooLargeError extends Error {
  constructor(readonly length: number) {
    super(`frame length ${length} exceeds the ${MAX_FRAME_BYTES}-byte limit`);
    this.name = "FrameTooLargeError";
  }
}

export function encodeFrame(envelope: Envelope): Uint8Array {
  const body = toBinary(EnvelopeSchema, envelope);
  if (body.byteLength > MAX_FRAME_BYTES) throw new FrameTooLargeError(body.byteLength);
  const frame = new Uint8Array(4 + body.byteLength);
  new DataView(frame.buffer).setUint32(0, body.byteLength, false);
  frame.set(body, 4);
  return frame;
}

/**
 * Incremental decoder. The bound applies to each advertised frame body, never
 * to the aggregate buffered byte count: a read may contain a complete
 * maximum-sized frame followed by part or all of later frames.
 */
export class FrameAccumulator {
  /** Backing store; `head..tail` is the pending region. Grown geometrically like `Vec`. */
  private bytes = new Uint8Array(0);
  private head = 0;
  private tail = 0;

  push(chunk: Uint8Array): void {
    if (chunk.byteLength === 0) return;
    const pending = this.tail - this.head;
    if (pending === 0) {
      this.head = 0;
      this.tail = 0;
    }
    if (this.tail + chunk.byteLength > this.bytes.byteLength) {
      // A stream can stay mid-frame at every read. Limit speculative growth
      // while still growing geometrically for a single large pending frame.
      const needed = pending + chunk.byteLength;
      const reserve = Math.min(this.bytes.byteLength * 2, 1024 * 1024);
      const grown = new Uint8Array(Math.max(needed, pending * 2, reserve));
      grown.set(this.bytes.subarray(this.head, this.tail), 0);
      this.bytes = grown;
      this.head = 0;
      this.tail = pending;
    }
    this.bytes.set(chunk, this.tail);
    this.tail += chunk.byteLength;
  }

  /** Bytes buffered and not yet decoded. */
  get buffered(): number {
    return this.tail - this.head;
  }

  /** Switch decoders after the plain ServerHello, even mid-read. */
  takeRemaining(): Uint8Array {
    const rest = this.bytes.subarray(this.head, this.tail);
    this.bytes = new Uint8Array(0);
    this.head = this.tail = 0;
    return rest;
  }

  nextFrame(): Envelope | undefined {
    const pending = this.tail - this.head;
    if (pending < 4) return undefined;
    const length = new DataView(this.bytes.buffer, this.bytes.byteOffset + this.head, 4).getUint32(0, false);
    if (length > MAX_FRAME_BYTES) throw new FrameTooLargeError(length);
    if (pending < length + 4) return undefined;
    const start = this.head + 4;
    // Decoded `bytes` fields view this region, so it is never overwritten: a
    // later push that needs the space allocates a fresh backing store.
    const envelope = fromBinary(EnvelopeSchema, this.bytes.subarray(start, start + length));
    this.head = start + length;
    if (this.head === this.tail) {
      this.bytes = new Uint8Array(0);
      this.head = 0;
      this.tail = 0;
    }
    return envelope;
  }
}
