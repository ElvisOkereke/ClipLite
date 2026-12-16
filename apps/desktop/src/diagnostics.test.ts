import { describe, it, expect } from "vitest";
import { consentNeeded, lastSentText } from "./diagnostics";
import { SAMPLE } from "./settingsFixture";

describe("consentNeeded", () => {
  it("asks once settings loaded and consent was never given", () => {
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: null }, true, true)).toBe(true);
  });
  it("never asks before settings loaded (the placeholder is not the user's answer)", () => {
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: null }, false, true)).toBe(false);
  });
  it("does not ask again after Turn on or Not now", () => {
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: true }, true, true)).toBe(false);
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: false }, true, true)).toBe(false);
  });
  it("treats a missing field (older backend) as never asked", () => {
    const { diagnostics_consent: _, ...rest } = SAMPLE;
    expect(consentNeeded(rest as typeof SAMPLE, true, true)).toBe(true);
  });
  it("never asks when this build cannot send reports (or that is not known yet)", () => {
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: null }, true, false)).toBe(false);
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: null }, true, null)).toBe(false);
  });
});

describe("consentNeeded (policy version)", () => {
  it("asks again when consent was given under an older policy", () => {
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: true, consent_version_ok: false }, true, true)).toBe(true);
  });
  it("does not ask when the version is current or not reported", () => {
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: true, consent_version_ok: true }, true, true)).toBe(false);
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: true }, true, true)).toBe(false);
  });
  it("leaves a Not now answer alone, and respects loaded/available", () => {
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: false, consent_version_ok: false }, true, true)).toBe(false);
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: true, consent_version_ok: false }, false, true)).toBe(false);
    expect(consentNeeded({ ...SAMPLE, diagnostics_consent: true, consent_version_ok: false }, true, false)).toBe(false);
  });
});

describe("lastSentText", () => {
  const now = new Date("2027-01-10T12:00:00Z");
  it("says never when nothing was sent", () => {
    expect(lastSentText(null, now)).toBe("Last sent: never");
  });
  it("uses relative wording for recent sends", () => {
    expect(lastSentText(Date.parse("2027-01-10T11:59:30Z") / 1000, now)).toBe("Last sent: just now");
    expect(lastSentText(Date.parse("2027-01-10T11:15:00Z") / 1000, now)).toBe("Last sent: 45 min ago");
    expect(lastSentText(Date.parse("2027-01-10T09:00:00Z") / 1000, now)).toBe("Last sent: 3 h ago");
    expect(lastSentText(Date.parse("2027-01-08T12:00:00Z") / 1000, now)).toBe("Last sent: 2 days ago");
  });
});
