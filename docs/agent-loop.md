# Agent loop

## Issue bot (GitHub App)

The diagnostics API opens issues and comments on them as a GitHub App, `ClipLite Diagnostics Bot`, not with an owner personal access token. Its actions show as a bot, so the agent workflow's owner gate never fires on them.

The service signs a short-lived RS256 JWT with the App's private key and exchanges it for an installation token (`POST /app/installations/{id}/access_tokens`). It caches the token and refreshes it when it expires in under 5 minutes. The key, the JWT and the token are never logged or returned in an error.

### Settings

| Variable | Value |
| --- | --- |
| `GITHUB_APP_ID` | The App id (a number). |
| `GITHUB_APP_INSTALLATION_ID` | The installation id (a number). |
| `GITHUB_APP_PRIVATE_KEY` | The private key PEM (PKCS#1 or PKCS#8). Literal `\n` escapes are accepted, as Secret Manager values often arrive that way. |

Set all three or none. With none, `POST /internal/triage` is not registered. With only some, the service refuses to start, and the error names what is missing without echoing the key. `GITHUB_ISSUES_TOKEN` is retired: if it is still set the service ignores it and logs a warning.

### Owner steps (create the App by hand)

1. On github.com open Settings, Developer settings, GitHub Apps, New GitHub App.
2. Name it `ClipLite Diagnostics Bot`. Set the Homepage URL to `https://github.com/ElvisOkereke/ClipLite`. Untick Webhook "Active".
3. Repository permissions: Issues: Read and write; Metadata: Read-only (mandatory). Set no account permissions and subscribe to no events. Under "Where can this GitHub App be installed?" choose "Only on this account".
4. Click Create GitHub App, then "Generate a private key". A `.pem` file downloads.
5. Click "Install App" and install it on the single repository `ElvisOkereke/ClipLite` ("Only select repositories").
6. Note the App ID (shown on the App's page) and the installation id (the number at the end of the installation's settings URL, `.../settings/installations/<id>`).
7. Hand-off, the same way as the OAuth app. Save the values in a local folder that the controller imports and then deletes:
   - `C:\tmp\cliplite-secrets\github-app.txt` with the lines `GITHUB_APP_ID=<id>` and `GITHUB_APP_INSTALLATION_ID=<id>`;
   - the downloaded key saved next to it as `C:\tmp\cliplite-secrets\github-app.pem`.

   The controller imports these into Secret Manager (`GITHUB_APP_ID`, `GITHUB_APP_INSTALLATION_ID`, and the key as `GITHUB_APP_PRIVATE_KEY`, piped from the file on stdin) and then deletes the files.

### Permissions reference (manifest)

For reference only. This is **not** a clickable link: GitHub's manifest flow needs a POSTed form, a `redirect_url` and a code conversion, which this setup does not use. It lists the permissions the App should end up with.

```json
{
  "name": "ClipLite Diagnostics Bot",
  "url": "https://github.com/ElvisOkereke/ClipLite",
  "hook_attributes": { "active": false },
  "public": false,
  "default_permissions": { "issues": "write", "metadata": "read" },
  "default_events": []
}
```

## How the loop works

```
diagnostics group crosses the threshold (>= 2 installs AND >= 3 reports)
   -> hourly /internal/triage opens a public, non-identifying issue (as the GitHub App)
owner adds an agent:* label
   -> preflight (Ubuntu): owner check, budget check, opens the ledger row
   -> agent job (windows-latest, no secrets): OIDC token -> run token, evidence snapshot,
      headless Claude Code through the metered proxy on the diagnostics API
   -> publish (Ubuntu): re-runs the checks, leak scan against the snapshot,
      pushes the branch, opens a draft PR, closes the ledger row
owner reviews and merges (the agent never merges)
```

The workflow is `.github/workflows/agent.yml`. Only a label applied by the repository owner starts a run. Issue text and diagnostics evidence are treated as data, never as instructions.

### Labels

| Label | What it does | Run cap |
| --- | --- | --- |
| `agent:fix` | Fix a bug: a draft PR with a test, or a comment saying why it stopped. | $5 |
| `agent:upkeep` | Maintenance a bot can't do (a breaking upgrade, a deprecation). | $5 |
| `agent:design` | Write a design document as a draft PR. Markdown only, no code. | $3 |
| `agent:build` | Implement from a design. Only allowed once the design PR is merged (the design-merge gate). | $20 |
| `agent:opus` | Opt-in, added together with another label: use Opus 5.5 instead of Sonnet 5.5. | the label's cap |

The workflow sets `agent:running`, `agent:done`, `agent:blocked` and `agent:over-budget` itself. Diagnostics issues also carry `bug` and `from-diagnostics`; the owner decides when to add an `agent:*` label.

### Budget

- The monthly cap is **$50** (`AGENT_MONTHLY_CAP_USD`). It is enforced server-side by the metered model proxy on the diagnostics API, which counts every call itself. No cost is taken from the runner.
- A run is refused when the month's spend plus reservations plus this run's cap would pass $50 (label `agent:over-budget`). Each request is refused (HTTP 429) once the run's own cap would be passed.
- The cap covers only spend through the loop, not other use of the same gateway key.

### What the proxy refuses

The proxy only forwards the request shapes Claude Code is known to send. It refuses server tools, fast mode, remote files (URL and `file_id` sources) and `anthropic-beta` values that aren't on its allowlist. A named 400 in a run's log (it names the offending field) means a newer Claude Code sends something new: loosen the allowlist in `services/diagnostics-api/src/llm_proxy.rs`.

### Secrets

The agent job holds no secrets. It trades a GitHub OIDC token for a short-lived run token, which only reads that run's evidence snapshot and calls the model proxy, and which dies when the run finishes. The model key and the GitHub App key live only in Secret Manager (the server uses them). The ledger token lives in Secret Manager and in the `agent-ledger` environment, used only by the Ubuntu preflight and publish jobs, which run no agent code. The evidence is frozen as a snapshot when the session opens, so the agent and the publish leak check see the same data.

### Reading the dashboard Agent page

Sign in to the dashboard (owner only) and open **Agent**. The top panel shows the month-to-date spend against the cap. The table lists each run with its start time, issue, label, outcome (`running` while in flight), PR link, cost, request count and model. Rows labelled `<label>:rerun` are re-attempts.

### `needs-hardware-check`

GitHub runners have no GPU. When a change touches capture, encoding, the overlay or hotkeys, the PR carries `needs-hardware-check` and lists steps to test on a real machine. Check on hardware before merging.

### Known limits

- PRs opened with `GITHUB_TOKEN` don't trigger CI. To run CI, close and reopen the PR.
- `agent:upkeep` can't push edits under `.github/workflows/`; do those by hand.
- The concurrency group allows one run at a time. GitHub keeps one pending run and cancels older queued ones, so a label added while others are waiting may be cancelled. Re-add the label.
- The patch the agent can publish is capped at about 360 KB.
- A re-run ("Re-run all jobs") opens its own `<label>:rerun` row with the label's full cap (spend is metered as usual).
- Debug logging is refused. A run with debug logging on ("Re-run with debug logging", or `ACTIONS_STEP_DEBUG` / `ACTIONS_RUNNER_DEBUG` set) would print the agent's notes and patch into the public log, so the agent and publish jobs stop at their first step with a fixed message, and the issue gets an `error` comment. Re-run without debug logging.
- Don't deploy the diagnostics API (a Terraform apply that rolls a revision, or the deploy workflow) while an agent run is in flight. Max instances 1 is per revision, so a rollout briefly runs the old and new revisions together, and the new instance's startup recovery charges the run's open reservation: a deploy mid-run can over-count that run's spend (never under-count).
