// Dashboard API client. Same-origin only; the session cookie is HttpOnly, so the app
// never sees it. State-changing requests carry the CSRF header the server requires.
import type { AgentRuns, Group, GroupDetail, LogPage, Me, ReportDetail, Status } from "./types";

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const method = (init.method ?? "GET").toUpperCase();
  const headers: Record<string, string> = { accept: "application/json" };
  if (init.body) headers["content-type"] = "application/json";
  if (method !== "GET") headers["x-cliplite-csrf"] = "1";
  const r = await fetch(path, { ...init, method, headers, credentials: "same-origin", cache: "no-store" });
  if (r.status === 401) {
    window.location.assign("/login");
    throw new ApiError(401, "Signed out");
  }
  if (!r.ok) {
    const body = (await r.json().catch(() => null)) as { message?: string } | null;
    throw new ApiError(r.status, body?.message ?? `HTTP ${r.status}`);
  }
  if (r.status === 204) return undefined as T;
  return (await r.json()) as T;
}

export const api = {
  me: () => request<Me>("/api/me"),
  agentRuns: () => request<AgentRuns>("/api/agent-runs"),
  groups: (q: { status?: string; since?: string }) => {
    const p = new URLSearchParams();
    if (q.status) p.set("status", q.status);
    if (q.since) p.set("since", q.since);
    const qs = p.toString();
    return request<{ groups: Group[] }>(`/api/groups${qs ? `?${qs}` : ""}`).then((r) => r.groups);
  },
  group: (id: string) => request<GroupDetail>(`/api/groups/${encodeURIComponent(id)}`),
  patchGroup: (
    id: number,
    patch: { status?: Status; note?: string | null; issue_url?: string | null; fixed_in?: string | null },
  ) => request<Group>(`/api/groups/${id}`, { method: "PATCH", body: JSON.stringify(patch) }),
  report: (id: string) => request<ReportDetail>(`/api/reports/${encodeURIComponent(id)}`),
  logs: (id: string, file: string | null, offset: number, limit: number) => {
    const p = new URLSearchParams({ offset: String(offset), limit: String(limit) });
    if (file) p.set("file", file);
    return request<LogPage>(`/api/reports/${encodeURIComponent(id)}/logs?${p}`);
  },
  downloadUrl: (id: string) => `/api/reports/${encodeURIComponent(id)}/download`,
  logout: () => request<void>("/auth/logout", { method: "POST" }),
};
