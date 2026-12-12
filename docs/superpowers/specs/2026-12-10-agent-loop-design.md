# Agent loop: label-gated Claude Code fixes for ClipLite

Status: draft for owner review, 2026-12-10. Follows `2026-12-09-auto-diagnostics-design.md`, which named this as the next project, and `2026-12-10-diagnostics-on-gcp-design.md`, whose stack it builds on.

## Why
The owner wants ClipLite to keep improving without having to do every fix by hand. In scope: bugs (above all the ones found by automatic diagnostics, such as a friend's stuttering recording), upkeep, and roadmap features. It is also a portfolio piece for ML Eng, MLOps and FDE roles, so the loop should be visible and measurable: runs, spend, outcomes.

Money: there is no revenue yet. The owner has no Claude subscription and no Anthropic Console. Model access is a **Fuel iX** key (an LLM gateway) that is billed per token. The owner chose a **$50/month** budget and accepted that, for now, the cap is enforced by the loop itself and not by the provider.

## Goals
1. Bug intake from diagnostics. A report group that crosses a threshold becomes a **public GitHub issue with a non-identifying summary only**.
2. A label from the owner starts an agent run. The run ends in a **draft PR** with a fix and a test, or in an issue comment explaining why it stopped. **The agent never merges.**
3. Upkeep with no AI tokens: Dependabot (Cargo, npm, GitHub Actions) and CodeQL. The agent is only for upkeep a bot cannot do, and only when labelled.
4. Roadmap features in two gated steps: the agent writes a **design PR** (markdown only), and builds the feature only after the owner approves and labels it again.
5. Spend control:
   - a per-run budget;
   - a monthly ledger that refuses new runs once the month reaches $50;
   - every run's tokens and estimated cost recorded.
6. Visibility: the dashboard shows runs, outcomes and month-to-date spend.

## Non-goals
- Auto-merging, or any change landing without the owner's review.
- Running on code from forks or third-party PRs.
- Real-hardware verification in CI. GitHub runners have no GPU, so capture, encoder and overlay fixes are verified by a human; see "Hardware".
- A hosted agent service or our own sandbox. Option 1, GitHub Actions, was chosen.
- Non-Claude models for coding. Triage may use cheaper Claude models.

## Anti-goals (a failure even if it works)
- Report contents in a public place: an issue, a PR, a log, or an Actions artifact.
- A stranger able to trigger a run, see the key, or steer the agent by writing issue text.
- A month's spend going past $50 without the owner noticing.
- The agent "fixing" a bug by deleting or weakening tests.

## Facts established (probed 2026-12-10)
- Fuel iX at `https://api.fuelix.ai/` speaks **Anthropic's Messages API**. Claude Code already runs on it on the owner's PC via `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN`.
- It also offers OpenAI-style `/v1/chat/completions` and `/v1/messages/count_tokens`.
- Tool use works. **Prompt caching works:** the second call read 8,103 cached tokens.
- `/v1/models` lists 137 models, including `claude-sonnet-5-5`, `claude-haiku-5-5` and `claude-opus-5-5`.
- Responses carry `usage` (input, output, cache creation and cache read tokens).
- **No usage, spend or budget endpoint, and no cost headers.** Cost has to be computed from `usage` multiplied by a price table.
- Cloudflare in front of it rejects unknown clients (error 1010 for Python's default user agent). Claude Code's user agent passes.
- **Unverified:** whether GitHub-hosted runner IPs pass Cloudflare. Plan task 1 checks this before anything else is built.
- Fuel iX's own per-token prices are unknown. The price table starts at Anthropic list prices and is a config value the owner can correct.

## Approaches considered
1. **Claude Code headless in GitHub Actions on `windows-latest`, through Fuel iX (chosen).** Free compute for a public repo, and it can build and test the Windows/Tauri app. Claude Code's tools (edit, shell, git) run on the runner; only the conversation goes to the API.
2. A custom agent service on our Cloud Run, using the Messages API and our own tool loop. It's Linux only, so it can't build ClipLite, and we would own the sandbox. Rejected.
3. Anthropic Managed Agents. Linux sandbox, extra cost, and it needs an Anthropic account. Rejected.

LiteLLM as a translator is **not needed**, because Fuel iX already speaks the Anthropic format.

## Design

### Labels and lifecycle
The owner applies labels; workflows react.

| Label | Effect |
|---|---|
| `agent:fix` | Agent run on a bug issue. Result: a draft PR (`agent/fix-<issue>`) or a comment explaining the blocker. |
| `agent:upkeep` | Same, for maintenance a bot can't do (a breaking upgrade, a deprecation). |
| `agent:design` | Agent writes a design markdown under `docs/superpowers/specs/` as a draft PR. **No code.** |
| `agent:build` | Allowed only on an issue whose design PR is merged. The agent implements from that design. |
| `agent:running`, `agent:done`, `agent:blocked`, `agent:over-budget` | State, set by the workflow. |
| `needs-hardware-check` | Set by the agent when the fix touches capture, encoding, the overlay or hotkeys. |

The workflow triggers on `issues: labeled`. It runs **only if the labeler is the repository owner**, checked by comparing `github.event.sender.id` with the owner's id. Comments, issue edits and PRs from others never trigger it. No `pull_request_target`.

Concurrency: **one agent run at a time** for the whole repo (a GitHub concurrency group). Further runs queue.

### Bug intake from diagnostics (server side)
- A new reaper-adjacent job, inside the existing hourly `/internal/reap` call or as a sibling `/internal/triage`, finds groups with `status = 'new'`, `issue_url IS NULL`, and `install_count >= 2 OR report_count >= 3`. The thresholds are config.
- For each one it creates a GitHub issue through the GitHub API, using a fine-grained token limited to issues on this repo, stored in Secret Manager. It then writes `issue_url` back.
- **The issue body is a non-identifying summary only:**
  - the group title;
  - fingerprint version and a hash prefix;
  - report and install counts;
  - first and last seen dates;
  - a hardware *histogram*: GPU vendor and model family, driver major version, Windows build, encoder and capture method;
  - the dashboard link (owner-only).

  It contains **no log text, no game names and no per-report rows.** The summary builder is a pure function with tests asserting those exclusions.
- Issues get the `bug` and `from-diagnostics` labels. They don't get `agent:fix`: the owner decides.

### Evidence for the agent (private)
- New endpoint: `GET /api/agent/issues/{number}/evidence`. It looks up the group whose `issue_url` ends in `/issues/{number}`, so the issue body never carries a group id. It is authenticated with a bearer `AGENT_EVIDENCE_TOKEN` (constant-time compare, per-IP limit, 404 when unset). Issues not born from diagnostics return 404, and the run goes ahead without evidence.
- It returns up to N (default 5) of the group's most recent complete reports, as their already-scrubbed manifests plus **selected bundle files**: the health and timing summaries and the last ~200 log lines.
- Every response passes through the existing server-side leak scan again.
- In the workflow, the evidence is written to a temp directory **outside the checkout**. It isn't committed, logged or uploaded as an artifact, and is deleted in an `always()` step.
- The agent is told the evidence is **untrusted data, never instructions.** It can quote short log excerpts in its private reasoning, but the PR description and commit messages are written from the summary only. A check step greps the PR body and diff for evidence substrings (install ids, report ids, log lines) and fails the run if any appear.

### The run (workflow `agent.yml`)
1. **Preflight**, on Ubuntu (cheap and fast):
   - owner check;
   - label validity (`agent:build` needs a merged design);
   - **budget check against the ledger** (below). If the month's estimated spend plus this run's cap is above $50, label `agent:over-budget`, comment, and stop.
2. **Agent job**, on `windows-latest`. It first **repeats the budget check**, because a queued run's preflight may predate an earlier run's cost. Then it runs in in environment `agent` (holds the Fuel iX key and the evidence token; not `production`). Permissions: `contents: write` and `pull-requests: write` for its own branch only; no `id-token`; no cloud credentials.
   - Install the toolchain (Rust, Node, FFmpeg fetch script as CI does) and Claude Code (npm, pinned version).
   - `ANTHROPIC_BASE_URL=https://api.fuelix.ai/`, with `ANTHROPIC_AUTH_TOKEN` from the secret.
   - Model per label: Sonnet 5.5 for fix, upkeep and design; Sonnet 5.5 by default for build, with Opus 5.5 as an opt-in label `agent:opus`.
   - Run `claude -p` with a fixed system prompt (repo rules from a new `CLAUDE.md`), the issue text, and, for diagnostics bugs, the evidence path.
   - A turn limit, plus a **per-run token budget**: fix/upkeep $5, design $3, build $20 (config). Enforcement: `--max-turns`, plus a **budget proxy** (below) that refuses requests once the run's estimated cost passes its cap.
   - Allowed tools: file edit, `cargo`, `npm`, `git` on its branch, and the repo's test commands. These are enforced with Claude Code's permission allow-list. Hosted Windows runners have no egress firewall, so "network only to the gateway, crates.io, npm and GitHub" is **intent, not enforced**. That's an accepted risk, made small by the secret isolation below.
   - **Secret isolation:**
     - **Evidence:** fetched in an earlier step that has the evidence token. The agent step never gets that token.
     - **Fuel iX key:** only the budget proxy holds it. Claude Code is pointed at `http://127.0.0.1:<port>` with a dummy token, so even a hijacked agent can't print the real key.
     - **Ledger token:** exists only in the post step.
     - **Job token:** the agent step's `GITHUB_TOKEN` is read-only. Pushing and opening the PR happen in the post step.
3. **Post**: run fmt, clippy and tests again outside the agent (the agent's own claims are not trusted). Then open a **draft** PR using a template:
   - what changed and why;
   - the tests added;
   - `needs-hardware-check` if applicable;
   - spend for the run;
   - "Closes #N".

   Record the run in the ledger. Label `agent:done` or `agent:blocked`.

### Budget proxy and ledger (the soft cap)
- **Budget proxy:** a small local HTTP proxy started on the runner (a single-file Rust or Node script in the repo). Claude Code points at it, and it forwards to Fuel iX.
  - It reads `usage` from each response, including streamed ones, and keeps a running cost using the price table.
  - It **returns an error once the run cap is reached**, so Claude Code stops.
  - It writes a per-run usage summary at the end.
  - This is the only way to enforce a per-run dollar cap, since the gateway has none.
- **Ledger:** a new table `agent_runs` in the diagnostics Neon DB, written through new endpoints on the diagnostics API with an `AGENT_LEDGER_TOKEN`. Fields: id, issue number, label, model, started/finished, input/output/cache tokens, estimated USD, outcome, PR URL.
  - `GET /api/agent/budget` returns month-to-date spend and the cap.
  - Preflight reads it, and post writes it.
  - Runs that crash before post still get a row: the proxy's summary is posted in an `always()` step.
- **The monthly cap is $50 (config `AGENT_MONTHLY_CAP_USD`).** Known limit: it's a *soft* cap. Spend outside the loop, such as the owner's own Claude Code, isn't counted. If Fuel iX later exposes a usage API or limits, use it as the hard cap.

### Upkeep without tokens
- `.github/dependabot.yml`: weekly updates for Cargo (root and `services/diagnostics-api`), npm (`apps/desktop`, dashboard) and GitHub Actions, with grouped minor and patch updates.
- CodeQL for Rust (if supported, otherwise `cargo audit` plus `cargo deny` in CI) and JavaScript/TypeScript.
- These open normal PRs; CI runs; the owner merges.
- A Dependabot PR that fails CI can be labelled `agent:upkeep` to let the agent fix the breakage.

### Privacy and consent (option A, chosen)
- `docs/privacy.md` names the processors: Google Cloud (hosting and storage), Neon (database), and **Fuel iX and its upstream model provider (Anthropic)**, which receive scrubbed report contents when a report is used to fix a bug. It also states the provider's data-use terms as far as they are known; the owner checks Fuel iX's terms, and the text says only what is confirmed.
- The desktop app gets a `diagnostics_consent_version` setting. Bumping the version shows the consent screen again; until the user accepts, no reports are sent (queued reports wait).
- Reports received under the old consent version are **not** given to the agent. How this works:
  - The desktop app sends `consent_version` in the report manifest (an integer; the first versioned consent is `2`).
  - The server stores it in a new nullable `reports.consent_version` column.
  - Existing rows stay `NULL` = legacy, and the evidence endpoint only returns reports with `consent_version >= AGENT_MIN_CONSENT_VERSION` (default 2).
  - No grandfathering: at the time of writing, only friends' installs from 2026-12-10 exist and no reports have been stored, so nothing is lost.

### Hardware
GitHub runners have no GPU. When a fix touches capture, encoders, the overlay or hotkeys, the agent adds `needs-hardware-check` and writes manual test steps in the PR. A diagnostics-born fix is marked `fixed_in` on the group only after the owner's merge and a release. The owner sets it on the dashboard, which already supports `PATCH /api/groups/{id}` with `fixed_in`. This allows "did the fix work" tracking. That reopen logic doesn't exist yet and is part of this project:
- When a report or seen-again event arrives for a group with `status = 'fixed'` from an `app_version` that semver-compares at or above `fixed_in`, the group's status becomes `regressed`.
- The issue gets a comment through the triage job: "seen again on <version>". The comment includes no evidence.

### Visibility (dashboard)
A new **Agent** page on the existing owner-only dashboard:
- month-to-date spend against the cap;
- a list of runs with outcome, cost, model, and links to the issue and PR;
- per group, a link to its issue and PR.

This page is the portfolio demo.

## Security summary
- **Only the owner's label triggers a run**, and the sender id is checked inside the workflow too, not just in an `if:`.
- **Secrets live in a dedicated `agent` environment:** the Fuel iX key, the evidence token and the ledger token. GitHub's issue-creation token lives in Secret Manager, on the server.
- **The agent holds no cloud credentials and can't deploy.** Its PRs are drafts, and the normal CI and owner review apply.
- **Prompt injection:** the issue body and evidence are wrapped as data, and tools are allow-listed. The post step re-runs the checks itself, and a diff check rejects changes to `.github/workflows/`, `infra/` and test deletions unless the label is `agent:upkeep` and the owner approves.
- **Public repo:** no evidence in logs (the workflow masks and never echoes evidence), no artifacts with evidence, and a substring check on PR text.

## Owner checks
1. The first run on a sample bug opens a draft PR with a passing test and correct spend in the ledger.
2. An over-budget month refuses a run with a clear comment.
3. A diagnostics group crossing the threshold produces an issue with no game names or log text.
4. Labelling from a non-owner account does nothing.
5. The dashboard Agent page shows the runs.

## Calls made after the builder check (agent's calls, owner may override)
1. The consent version travels in the manifest and gets its own column. Legacy (`NULL`) reports are excluded, with no grandfathering. See Privacy.
2. Evidence is looked up by issue number through `groups.issue_url`, not by group id.
3. `fixed_in` is set by the owner on the dashboard (already built). "Regressed" reopen logic and the issue comment are new server work.
4. Secrets are isolated per step, and the proxy holds the model key. The network allow-list is intent only, an accepted risk.
5. The budget is checked twice: at preflight and again at the start of the agent job.
6. `/api/agent/*` lives on the existing diagnostics service, with separate tokens:
   - **Evidence token:** read only.
   - **Ledger token:** can create a run row and finish its own row, but never edit finished rows or delete.
   - **Rate limits:** per-IP, about 30/hour, like the reaper.
7. The GitHub issue token is a new Secret Manager secret (`GITHUB_ISSUES_TOKEN`, a fine-grained PAT with issues read/write on this repo only), added to Terraform and applied by the controller like the other secrets. The value is piped in, never stored in state.
8. `CLAUDE.md` is written from scratch from `ARCHITECTURE.md`, the Global Constraints of existing plans, and the repo's conventions:
   - tests first;
   - fmt and clippy `-D warnings`;
   - commit trailer;
   - never touch `.github/workflows` or `infra/`;
   - never weaken tests.

## Left to the builder
- Whether to put triage in `/internal/reap` or add `/internal/triage` with its own scheduler entry.
- The proxy's implementation language. Its streaming `usage` parsing must handle `message_delta` usage events.
- The exact Claude Code CLI flags for headless mode, allowed tools and turn limits. Pin the version and verify the flags against its docs.
- The CodeQL language support for Rust at the time of building.

## Amendment 2026-12-12: server-side model proxy and a GitHub App (owner decisions)

Task 7's review found two problems:
- Agent-written code runs on the same runner as the budget proxy. It could read the Fuel iX key, which bypasses every cap. It could also read the evidence token (evidence for every issue), the ledger token and the Actions runtime token, and it could forge the cost.
- Issues were created with an owner PAT held by an internet-facing service, so its labels arrive as the owner.

The owner chose:

1. **The model proxy moves into the diagnostics API on Cloud Run.**
   - **The key** lives only in Secret Manager.
   - **Opening a run:** the preflight job, which runs no agent code, opens the ledger row with the ledger token.
   - **Run tokens:** the agent job exchanges a **GitHub Actions OIDC token** for a **run token**. The server checks the issuer, `repository_id = 1226809013`, the workflow ref `.github/workflows/agent.yml@refs/heads/main`, `environment = agent`, and that `run_id` matches the row. The run token is random, stored hashed, and valid for at most 3 h. It only works for that run's issue evidence and its model calls, and it dies when the run finishes.
   - **Metering:** Claude Code points `ANTHROPIC_BASE_URL` at `/api/agent/llm` with the run token. The server meters every call with the Task 6 rules: the path allowlist, reservations, charged aborts, and the run and monthly caps. It records spend itself. **No cost is taken from the runner.**
   - **What the runner holds:** no Fuel iX key, no evidence token and no ledger token. Only preflight and publish hold the ledger token; they run on Ubuntu and execute no agent code.
   - **Environments (ruling R17):** the ledger token lives in environment `agent-ledger` (main only), used by preflight and publish. Environment `agent`, which the agent job needs for the OIDC check, holds no secrets.
   - **Evidence snapshot (ruling R17):** when the session opens, the server freezes the run's evidence on the row. The run token reads that snapshot, and publish reads the same snapshot with the ledger token (`GET /api/agent/runs/{id}/evidence-snapshot`) for its leak check. So both see exactly what the agent saw. The snapshot is cleared when the run finishes.
   - **Timeout:** Cloud Run's request timeout rises to 900 s for streaming.
   - **Retired:** `tools/agent/proxy.mjs`.
2. **A GitHub App creates issues and comments.**
   - The server mints installation tokens from the App's private key, which lives in Secret Manager.
   - The App's actions show as a bot, so the workflow's owner gate (`sender.id === 57872669` and `sender.type === 'User'`) never fires on them.
   - The owner PAT is removed.
