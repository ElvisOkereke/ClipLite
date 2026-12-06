import { describe, it, expect } from "vitest";
import { enqueueToast } from "./toastQueue";

const t = (id: number, sticky = false, open = true) => ({ id, open, duration: sticky ? Infinity : undefined });

describe("enqueueToast", () => {
  it("appends and drops closed toasts", () => {
    expect(enqueueToast([t(1), t(2, false, false)], t(3), 4).map(i => i.id)).toEqual([1, 3]);
  });
  it("evicts the oldest non-sticky toast when full", () => {
    expect(enqueueToast([t(1), t(2), t(3), t(4)], t(5), 4).map(i => i.id)).toEqual([2, 3, 4, 5]);
  });
  it("never evicts a sticky toast", () => {
    expect(enqueueToast([t(1, true), t(2), t(3), t(4)], t(5), 4).map(i => i.id)).toEqual([1, 3, 4, 5]);
    expect(enqueueToast([t(1, true), t(2, true), t(3, true), t(4, true)], t(5), 4).map(i => i.id))
      .toEqual([1, 2, 3, 4, 5]);
  });
});
