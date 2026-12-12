// Shapes returned by the dashboard API (services/diagnostics-api/src/routes/dashboard_api.rs).
import type { HealthSample } from "./lib/chart";
import type { LogLine } from "./lib/logs";

export const STATUSES = ["new", "investigating", "known", "fixed", "regressed"] as const;
export type Status = (typeof STATUSES)[number];

export interface Me {
  github_id: number;
  login: string;
}

export interface Group {
  id: number;
  title: string;
  status: Status;
  note: string | null;
  issue_url: string | null;
  fixed_in: string | null;
  first_seen: string;
  last_seen: string;
  report_count: number;
  install_count: number;
  versions: string[];
  /** Completed reports per UTC day, oldest first; the last entry is today. */
  trend: number[];
}

export interface Count {
  value: string;
  count: number;
}

export type BreakdownKey =
  | "gpu"
  | "gpu_vendor"
  | "driver"
  | "app_version"
  | "os_build"
  | "encoder"
  | "capture_source"
  | "hybrid";

export type Breakdowns = { total: number } & Record<BreakdownKey, Count[]>;

export interface ReportSummary {
  id: string;
  install_id: string;
  app_version: string;
  trigger: string;
  trigger_detail: string | null;
  state: "pending" | "complete" | "redacted";
  server_redacted: boolean;
  bundle_bytes: number;
  created_at: string;
  completed_at: string | null;
}

export interface GroupDetail {
  group: Group;
  breakdowns: Breakdowns;
  reports: ReportSummary[];
}

export interface GpuInfo {
  vendor: string;
  name: string;
  driver_version: string;
  drives_display: boolean;
}

export interface DisplayInfo {
  width: number;
  height: number;
  refresh_hz: number;
  scale: number;
  adapter_index: number;
  primary: boolean;
}

export interface ClipTiming {
  nominal_fps: number;
  actual_fps: number;
  frames: number;
  span_s: number;
  gap_histogram: [number, number][];
  largest_gaps_ms: number[];
}

export interface Manifest {
  schema_version: number;
  app_version: string;
  git_sha: string;
  created_at: string;
  trigger: { kind: string; detail: string };
  system: {
    os_build: string;
    cpu: string;
    ram_mb: number;
    gpus: GpuInfo[];
    displays: DisplayInfo[];
    hybrid: boolean;
    encoder_detected: string;
    encoder_used: string;
    capture_source: string;
  };
  settings: unknown;
  health: HealthSample[];
  clip_timing: ClipTiming | null;
  note: string | null;
}

export interface ReportDetail extends Omit<ReportSummary, "trigger_detail"> {
  group_id: number;
  group_title: string;
  git_sha: string;
  manifest: Manifest;
}

export interface LogPage {
  files: string[];
  file: string | null;
  total: number;
  offset: number;
  /** Where the next page starts; null at the end of the file. */
  next_offset: number | null;
  /** The page stopped early at the server's byte budget. */
  truncated: boolean;
  lines: LogLine[];
}

export interface AgentRun {
  id: number;
  issue_number: number;
  label: string;
  model: string;
  started_at: string;
  finished_at: string | null;
  est_usd: number | null;
  outcome: string | null;
  pr_url: string | null;
  llm_requests: number;
  cap_usd: number | null;
  /** Budget is still reserved: the run has not settled. */
  in_flight: boolean;
}

export interface AgentRuns {
  /** UTC month, `YYYY-MM`. */
  month: string;
  /** Month-to-date settled plus reserved spend. */
  spent_usd: number;
  cap_usd: number;
  github_repo: string;
  runs: AgentRun[];
}
