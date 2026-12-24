// What an utterance heard hands-free means, once it has a transcript. Pure:
// the driver acts on the verdict.

export type TranscriptVerdict =
  /** Nothing was said: noise, a cough, a lone "um". */
  | "empty"
  /** The reply's own words, heard through the microphone. The reply goes on and nothing is sent. */
  | "echo"
  /** A listening noise over a reply ("uh-huh"). The reply goes on. */
  | "backchannel"
  /** "Stop", "wait": the reply is silenced and nothing is sent. */
  | "stop"
  /** Something to send to the agent. */
  | "message";

/** Sounds that say nothing, wherever they are made. */
const FILLER = new Set(["uh", "um", "uhm", "er", "ah", "oh", "mm", "hm", "hmm", "mhm", "mmhmm", "mm hmm", "uh huh", "uhhuh"]);

/**
 * Listening noises over a reply. "Yes", "no", "ok" and "sure" are left out on
 * purpose: an agent's reply often ends in a question, and those are its answer.
 */
const BACKCHANNEL = new Set([...FILLER, "i see", "right", "got it"]);

const STOP = new Set(["stop", "stop it", "stop talking", "please stop", "ok stop", "okay stop", "wait", "wait wait", "hold on", "pause", "quiet", "be quiet", "shut up", "enough", "that's enough", "never mind"]);

/** Lower case, no punctuation, single spaces: "Uh-huh." and "uh huh" are the same thing said. */
export function normalizeSpoken(text: string): string {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}' ]+/gu, " ")
    .replace(/\s+/g, " ")
    .trim();
}

export function classifyTranscript(text: string, options: {
  /** The utterance interrupted a reply that is still paused for it. */
  overReply: boolean;
  /** What that reply says, when known. */
  replyText?: string;
}): TranscriptVerdict {
  const spoken = normalizeSpoken(text);
  if (spoken === "" || (!options.overReply && FILLER.has(spoken))) return "empty";
  // Away from a reply, "wait" and "right" are words for the agent like any other.
  if (!options.overReply) return "message";
  // Before the echo check: silencing a reply that said "stop" itself costs nothing, and ignoring the user's "stop" does.
  if (STOP.has(spoken)) return "stop";
  // An agent must never be sent its own words as an instruction.
  if (options.replyText && isEchoOf(spoken, options.replyText)) return "echo";
  if (BACKCHANNEL.has(spoken)) return "backchannel";
  return "message";
}

/**
 * Whether `text` is the reply itself, picked up by the microphone: its words
 * are found, in order, somewhere in the reply. The host mishears an echo
 * ("healing test" for "failing test", "the parser drop" for "the parser
 * drops"), so words that are nearly the same count as the same, and one word
 * in three may be wrong. A single word must be one of the reply's exactly,
 * and longer than "no" or "ok". Only asked about speech heard while the reply
 * played: after it, repeating its words back is an answer.
 */
export function isEchoOf(text: string, reply: string): boolean {
  const said = words(text);
  const source = words(reply);
  if (said.length === 0 || source.length === 0) return false;
  if (said.length === 1) return said[0]!.length >= 3 && source.includes(said[0]!);
  return fewestWrong(said, source) * 3 <= said.length;
}

/**
 * The fewest wrong words when `said` is laid over any stretch of `source`
 * (approximate matching: the stretch may begin and end anywhere).
 */
function fewestWrong(said: readonly string[], source: readonly string[]): number {
  let row = new Array<number>(source.length + 1).fill(0);
  for (let i = 1; i <= said.length; i += 1) {
    const next = new Array<number>(source.length + 1);
    next[0] = i;
    for (let j = 1; j <= source.length; j += 1) {
      const swap = row[j - 1]! + (sameWord(said[i - 1]!, source[j - 1]!) ? 0 : 1);
      next[j] = Math.min(swap, row[j]! + 1, next[j - 1]! + 1);
    }
    row = next;
  }
  return Math.min(...row);
}

/**
 * DIAGNOSTIC BUILD. How much of `text` is `reply`'s own words, as numbers for
 * the log: how many words were heard, and how many of them are not in the
 * reply (0 of 6 is the reply heard back; 6 of 6 is somebody else talking).
 */
export function echoNumbers(text: string, reply: string): { words: number; wrong: number; replyWords: number } {
  const said = words(text);
  const source = words(reply);
  return { words: said.length, wrong: said.length === 0 || source.length === 0 ? said.length : fewestWrong(said, source), replyWords: source.length };
}

/** How far back from where a reply was paused its words can still be in the clip, and how far ahead the place may be off. */
const ECHO_BACK_MS = 6000;
const ECHO_AHEAD_MS = 1500;

/**
 * The part of a reply that was being said around `positionMs`: only that can
 * come back through the microphone, so only that is the echo. Words from
 * elsewhere in the reply are the user's ("open a pull request", to a reply
 * that offered one). The whole reply when the place is not known.
 */
export function replyAround(reply: string, positionMs: number, durationMs: number): string {
  if (!(durationMs > 0)) return reply;
  const all = words(reply);
  const at = (ms: number): number => Math.round((all.length * ms) / durationMs);
  return all.slice(Math.max(0, at(positionMs - ECHO_BACK_MS) - 2), Math.max(0, at(positionMs + ECHO_AHEAD_MS) + 2)).join(" ");
}

function words(text: string): string[] {
  return normalizeSpoken(text).split(" ").filter((word) => word !== "");
}

/** The same word, or one misheard: at most three letters in seven differ ("healing" for "failing"). */
function sameWord(a: string, b: string): boolean {
  if (a === b) return true;
  const longest = Math.max(a.length, b.length);
  if (longest < 4 || Math.abs(a.length - b.length) > 2) return false;
  let row = Array.from({ length: b.length + 1 }, (_unused, index) => index);
  for (let i = 1; i <= a.length; i += 1) {
    const next = [i];
    for (let j = 1; j <= b.length; j += 1) next[j] = Math.min(row[j - 1]! + (a[i - 1] === b[j - 1] ? 0 : 1), row[j]! + 1, next[j - 1]! + 1);
    row = next;
  }
  return row[b.length]! / longest <= 0.45;
}

/** Utterances said close together are one message: a pause to think must not send half an instruction. */
export function joinUtterances(parts: readonly string[]): string {
  return parts.map((part) => part.trim()).filter((part) => part !== "").join(" ");
}
