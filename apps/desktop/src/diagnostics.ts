import type { Settings } from "./types";

/** The privacy notice (docs/privacy.md). */
export const PRIVACY_URL = "https://github.com/ElvisOkereke/ClipLite/blob/main/docs/privacy.md";

/** Show the consent screen? Only once the real settings loaded, only when
 *  this build can send reports (`available`; null = not known yet), and only
 *  when the user never answered (a missing field counts as never asked) or
 *  said yes under an older policy version (`consent_version_ok === false`).
 *  A "Not now" is left alone. */
export function consentNeeded(settings: Settings, loaded: boolean, available: boolean | null): boolean {
  if (!loaded || available !== true) return false;
  const consent = settings.diagnostics_consent ?? null;
  return consent === null || (consent === true && settings.consent_version_ok === false);
}

/** Shown in Settings → Diagnostics when this build has no diagnostics server. */
export const NO_UPLOAD_TEXT = "This build can't send reports";

/** "Last sent: …" for Settings → Diagnostics (`lastSent` in unix seconds). */
export function lastSentText(lastSent: number | null, now: Date = new Date()): string {
  if (lastSent === null) return "Last sent: never";
  const secs = Math.max(0, Math.floor(now.getTime() / 1000 - lastSent));
  if (secs < 60) return "Last sent: just now";
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `Last sent: ${mins} min ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `Last sent: ${hours} h ago`;
  const days = Math.floor(hours / 24);
  return `Last sent: ${days} ${days === 1 ? "day" : "days"} ago`;
}
