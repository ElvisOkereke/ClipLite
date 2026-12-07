import { describe, expect, it } from "vitest";
import { isNewerRec } from "./ordering";

describe("isNewerRec", () => {
  it("applies the first and any newer REC snapshot", () => {
    expect(isNewerRec(1, 0)).toBe(true);
    expect(isNewerRec(9, 4)).toBe(true);
  });
  it("drops a snapshot that arrived after a newer one", () => {
    expect(isNewerRec(4, 9)).toBe(false);
    expect(isNewerRec(9, 9)).toBe(false);
  });
});
