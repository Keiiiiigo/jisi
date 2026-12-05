import { beforeEach, describe, expect, it } from "vitest";
import { readJournal, writeJournal } from "../../src/features/capture/recovery-journal";
describe("E02 metadata-only recovery journal oracle", () => {
  beforeEach(() => localStorage.clear());
  it("rejects complete capture and idea body structures", () => {
    expect(() => writeJournal("capture.commit", "op", "g", { captureId: "c", text: "secret" })).toThrow(
      /sensitive_field/,
    );
    expect(() => writeJournal("idea.convert", "op2", "g", { idea: { notes: "secret" } })).toThrow(/sensitive_field/);
    expect(localStorage.length).toBe(0);
  });
  it("persists identity hash and monotonic journal revision only", () => {
    const binding = {
      captureId: "c",
      version: 2,
      captureType: "task",
      payloadHash: "abc",
      targetId: "t",
      nextCaptureId: "n",
    };
    expect(writeJournal("capture.commit", "op", "g", binding).journalRevision).toBe(1);
    expect(writeJournal("capture.commit", "op", "g", binding, "result_unknown").journalRevision).toBe(2);
    expect(readJournal<typeof binding>("op")?.binding).toEqual(binding);
    expect(localStorage.getItem("jisi.recovery.v1.op")).not.toContain("secret");
  });
});
