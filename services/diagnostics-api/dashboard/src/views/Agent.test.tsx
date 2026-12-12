import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentView, prNumber } from "./Agent";
import type { AgentRuns } from "../types";

const REPO = "ElvisOkereke/ClipLite";

function run(over: Partial<AgentRuns["runs"][number]> = {}): AgentRuns["runs"][number] {
  return {
    id: 1,
    issue_number: 42,
    label: "agent:fix",
    model: "claude-x",
    started_at: "2026-12-01T10:00:00Z",
    finished_at: "2026-12-01T10:05:00Z",
    est_usd: 1.5,
    outcome: "pr",
    pr_url: `https://github.com/${REPO}/pull/7`,
    llm_requests: 12,
    cap_usd: 5,
    in_flight: false,
    ...over,
  };
}

function data(runs: AgentRuns["runs"], spent = 12.5, cap = 50): AgentRuns {
  return { month: "2026-12", spent_usd: spent, cap_usd: cap, github_repo: REPO, runs };
}

const render = (d: AgentRuns) => renderToStaticMarkup(<AgentView data={d} />);

describe("Agent page", () => {
  it("shows month-to-date spend against the cap", () => {
    const html = render(data([run()]));
    expect(html).toContain("$12.50");
    expect(html).toContain("$50.00");
    expect(html).toContain("2026-12");
    expect(html).toMatch(/role="progressbar"[^>]*aria-valuenow="25"/);
    expect(html).toContain("width:25%");
  });

  it("caps the bar at 100% and flags an exceeded cap", () => {
    const html = render(data([], 60, 50));
    expect(html).toContain("width:100%");
    expect(html).toContain("over cap");
  });

  it("links the issue and a PR on this repo", () => {
    const html = render(data([run()]));
    expect(html).toContain(`href="https://github.com/${REPO}/issues/42"`);
    expect(html).toContain(`href="https://github.com/${REPO}/pull/7"`);
    expect(html).toContain("$1.50");
    expect(html).toContain("claude-x");
    expect(html).toContain("pr");
  });

  it("never links a pr_url that is not a pull request on this repo", () => {
    for (const bad of [
      "javascript:alert(1)",
      "https://evil.example/pull/1",
      "https://github.com/other/repo/pull/1",
      `https://github.com/${REPO}/pullx/1`,
      `http://github.com/${REPO}/pull/1`,
      `https://github.com/${REPO}/pull/1/../../evil`,
      `https://github.com/${REPO}/pull/1?x=y`,
      `https://github.com/${REPO}/pull/1#f`,
      `https://github.com/${REPO}/pull/1x`,
    ]) {
      expect(prNumber(bad, REPO)).toBeNull();
      const html = render(data([run({ pr_url: bad })]));
      expect(html).not.toContain(`href="${bad}"`);
      expect(html).toContain(bad.replace(/&/g, "&amp;"));
    }
    expect(prNumber(`https://github.com/${REPO}/pull/3`, REPO)).toBe("3");
    expect(prNumber("https://github.com/ElvisOkereke/ClipLiteX/pull/3", "ElvisOkereke/ClipLite")).toBeNull();
  });

  it("marks in-flight runs and handles missing cost and outcome", () => {
    const html = render(data([run({ in_flight: true, finished_at: null, outcome: null, est_usd: null, pr_url: null })]));
    expect(html).toContain("running");
    expect(html).not.toContain("NaN");
  });

  it("shows an empty state", () => {
    expect(render(data([]))).toContain("No agent runs yet");
  });
});
