import { describe, expect, it } from "vitest";

import { classifyTranscript, isEchoOf, joinUtterances, normalizeSpoken, replyAround } from "./talkTurns";

const REPLY = "I looked at the failing test. The parser drops the last token when the input ends without a newline, so the count is off by one. Do you want me to open a pull request, or should I clean up the old helper first?";

describe("classifyTranscript", () => {
  it("sends what is said while nothing plays, whatever the words", () => {
    for (const text of ["Run the tests.", "Wait.", "Right.", "Stop."]) expect(classifyTranscript(text, { overReply: false })).toBe("message");
  });

  it("drops silence and a lone filler anywhere", () => {
    for (const text of ["", "  ", "…", "Um.", "Uh-huh.", "Hmm"]) {
      expect(classifyTranscript(text, { overReply: false })).toBe("empty");
    }
    expect(classifyTranscript("", { overReply: true, replyText: REPLY })).toBe("empty");
  });

  it("lets a listening noise over a reply pass without interrupting it", () => {
    for (const text of ["Uh-huh.", "Mm-hmm", "I see.", "Got it."]) expect(classifyTranscript(text, { overReply: true, replyText: REPLY })).toBe("backchannel");
  });

  it("takes yes and no over a reply as answers, not as listening noises", () => {
    for (const text of ["Yes.", "No", "Okay.", "Sure"]) expect(classifyTranscript(text, { overReply: true, replyText: REPLY })).toBe("message");
  });

  it("silences a reply on a stop word, even one the reply says itself", () => {
    expect(classifyTranscript("Stop.", { overReply: true, replyText: REPLY })).toBe("stop");
    expect(classifyTranscript("Wait", { overReply: true, replyText: "Then wait for the build and stop the server." })).toBe("stop");
  });

  it("never sends the reply's own words back to the agent", () => {
    expect(classifyTranscript("The parser drops the last token.", { overReply: true, replyText: REPLY })).toBe("echo");
    expect(classifyTranscript("No, use the other branch.", { overReply: true, replyText: REPLY })).toBe("message");
  });
});

describe("isEchoOf", () => {
  it("knows a stretch of the reply", () => {
    expect(isEchoOf("do you want me to open a pull request", REPLY)).toBe(true);
    expect(isEchoOf("the count is off by one", REPLY)).toBe(true);
  });

  it("knows a short piece the host misheard", () => {
    // What the test phone's host made of the reply's echo.
    expect(isEchoOf("Healing test.", REPLY)).toBe(true);
    expect(isEchoOf("The parser drop.", REPLY)).toBe(true);
    expect(isEchoOf("failing tests", REPLY)).toBe(true);
  });

  it("allows one wrong word in three, and no more", () => {
    expect(isEchoOf("the parser eats the last token", REPLY)).toBe(true);
    expect(isEchoOf("the parser eats every single token", REPLY)).toBe(false);
  });

  it("takes a single word only when the reply says exactly it", () => {
    expect(isEchoOf("parser", REPLY)).toBe(true);
    expect(isEchoOf("parsers", REPLY)).toBe(false);
    // Too short to tell from an answer.
    expect(isEchoOf("so", REPLY)).toBe(false);
    expect(isEchoOf("yes", REPLY)).toBe(false);
  });

  it("does not take the user's own words for the reply", () => {
    expect(isEchoOf("no use the other branch", REPLY)).toBe(false);
    expect(isEchoOf("go ahead", REPLY)).toBe(false);
    expect(isEchoOf("run them again on main", REPLY)).toBe(false);
  });

  it("answers no for nothing", () => {
    expect(isEchoOf("", REPLY)).toBe(false);
    expect(isEchoOf("the parser", "")).toBe(false);
  });
});

describe("normalizeSpoken and joinUtterances", () => {
  it("makes the same thing said the same text", () => {
    expect(normalizeSpoken("Uh-huh.")).toBe("uh huh");
    expect(normalizeSpoken("  That's   ENOUGH! ")).toBe("that's enough");
  });

  it("joins utterances said close together with single spaces", () => {
    expect(joinUtterances([" Fix the test. ", "", "Then push."])).toBe("Fix the test. Then push.");
  });
});

describe("replyAround", () => {
  // Twenty words over ten seconds: two a second.
  const reply = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty";

  it("keeps what was being said just before the place, and a little after it", () => {
    const near = replyAround(reply, 9000, 10_000).split(" ");
    expect(near[0]).toBe("five");
    expect(near.at(-1)).toBe("twenty");
    expect(replyAround(reply, 1000, 10_000).split(" ")).toEqual(["one", "two", "three", "four", "five", "six", "seven"]);
  });

  it("is the whole reply when the place is not known", () => {
    expect(replyAround(reply, 0, 0)).toBe(reply);
  });

  it("lets words from earlier in a reply through as the user's own", () => {
    const offer = "All forty two tests pass now. Do you want me to open a pull request, or should I spend some more time on cleaning up the old helper module and its many callers first?";
    // Interrupted near the end, nine seconds into ten.
    const heard = replyAround(offer, 9000, 10_000);
    expect(classifyTranscript("All forty two tests pass.", { overReply: true, replyText: heard })).toBe("message");
    expect(classifyTranscript("The old helper module.", { overReply: true, replyText: heard })).toBe("echo");
  });
});

describe("echoNumbers (diagnostic build)", () => {
  it("counts the heard words that are not the reply's, without keeping any", async () => {
    const { echoNumbers } = await import("./talkTurns");
    expect(echoNumbers("the failing test is fixed", "I fixed it: the failing test is fixed now")).toEqual({ words: 5, wrong: 0, replyWords: 9 });
    expect(echoNumbers("open the garage door", "the failing test is fixed now").wrong).toBeGreaterThanOrEqual(3);
    expect(echoNumbers("", "anything")).toEqual({ words: 0, wrong: 0, replyWords: 1 });
  });
});
