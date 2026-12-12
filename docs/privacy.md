# ClipLite privacy notice: diagnostics

ClipLite can send a diagnostics report when something goes wrong, so problems get found and fixed without you having to describe them. This page explains what is sent, why, how long it is kept, and how to turn it off or delete it.

Diagnostics are **off until you say yes**. ClipLite asks once, on the first launch after this feature arrived. If you choose **Not now** or close the question, no reports are made or sent. ClipLite still keeps its own logs and crash records on your PC, as it always has; they never leave it unless you send a report yourself.

## When a report is made

Only while diagnostics are on, and only when something goes wrong:

- recording runs much slower than it should (below 80% of the target frame rate for 30 seconds)
- recording stutters often (more than 10 stalls a minute)
- the capture engine has to restart 3 or more times within 10 minutes
- ClipLite crashes
- saving a clip fails
- the same action fails 3 or more times within 10 minutes

You can also send one yourself from **Settings → Diagnostics → Send a report now**, with an optional note. ClipLite first opens the report in Explorer so you can look inside, and sends it only if you confirm. That works even when automatic diagnostics are off.

## What a report contains

A report is a zip file of at most 5 MB:

- **System info:** Windows version, CPU, amount of memory, graphics cards (model and driver version), displays (resolution, refresh rate, scaling), and which video encoder and capture method ClipLite used.
- **ClipLite settings,** with folder paths cleaned (see below).
- **Capture health:** frames per second, stalls and buffer length for the last 5 minutes.
- **Logs:** ClipLite's own logs since it started, cleaned, at most 3 MB. After ClipLite closed unexpectedly, the last 256 KB of the previous session's log (`previous_session.log`) too.
- **Clip timing,** when the problem is about the last saved clip: a summary of frame timing (no video).
- **Crash details** when ClipLite crashed.
- Your **note**, if you wrote one.
- A random **install id**. It is not tied to you or your PC; it only groups reports from the same install so repeats are counted instead of re-sent.

**Game and app names are included,** because many problems only happen with a certain game.

## What is never sent

- Video, screenshots or audio. Clips never leave your PC.
- Your name, your Windows user name or your PC's name.

Before a report leaves your PC, ClipLite replaces your user name, home folder (including the short `C:\Users\NAME~1` form), PC name and audio device names with placeholders like `<user>`, `<home>`, `<machine>` and `<mic-1>`. Email addresses and IP addresses are masked too. The server checks every report again for anything that looks like a user folder, an email or an IP address and removes it.

Like any internet service, the server sees your IP address when a report arrives. It uses it only to limit abuse (rate limits) and does not store it with reports. Google's front end necessarily handles the IP address in transit to route the request, and the hosting platform's per-request logs, which would otherwise record it, are excluded from storage.

## Why

Only to find and fix problems in ClipLite: to see which hardware, drivers and settings a problem happens on, and whether a fix worked. Reports are not sold or used for advertising, and are shared only with the processors listed below.

## Who processes reports

These services handle report data on ClipLite's behalf:

- **Google Cloud** (hosting and file storage, US region): receives and stores every report.
- **Neon** (database, US region): stores the report summary data (the fields listed above, without logs). While a report is being used to work on fixing a bug, it also holds a temporary copy of the scrubbed reports used (including the end of their logs), for at most a few hours.
- **Fuel iX**, and its upstream model provider **Anthropic**: receive scrubbed report contents only when a report is used to work on fixing a bug. Their own data-use terms apply to what they receive.
- **GitHub** (Actions runners): while a report is used to work on fixing a bug, a temporary copy of the scrubbed reports used (including the end of their logs) is on the GitHub-hosted machine doing that work, for the length of that one run. It is deleted when the run ends and is never printed, uploaded or published.

No other service receives report contents.

### Public problem summaries

ClipLite's code and issue tracker are public on GitHub. When the same problem is seen on at least 2 installs **and** in at least 3 reports, ClipLite's bot opens a public GitHub issue for it. The issue holds only a summary: fixed categories (problem type, fps band, GPU vendor and family, driver major version, Windows build, encoder, capture method), counts, first- and last-seen dates, app versions and a short fingerprint prefix. It never contains logs, game or app names, notes, file paths, or install or report ids. Only reports sent after you agreed to a version of this notice that describes these summaries are counted in them.

## How it is sent and kept

- Reports go over an encrypted connection (HTTPS) to ClipLite's diagnostics server. The files are kept in private storage (Google Cloud Storage, US region) that only the developer can read after signing in.
- If you're offline, reports wait on your PC (at most 20 reports or 50 MB, oldest dropped first) in the `reports` folder of ClipLite's data folder (`%USERPROFILE%\.cliplite\reports`). Use **Open reports folder** to see them.
- If the same problem happens again within 24 hours, ClipLite only sends a small "seen again" count instead of another full report.

**Retention:** report files are deleted after **90 days**. The summary data (the fields listed above, without logs) is deleted after **1 year**. A temporary copy made while working on a bug fix is deleted when that work ends, and within about 5 hours at most.

## When this policy changes

If this notice changes in a way that affects what is sent or who receives it, ClipLite asks for your consent again. Until you answer, no automatic reports are made or sent. Automatic reports that were waiting on your PC from before the change are deleted when the question appears. A report you chose to send yourself is not affected. A **Not now** answer stays as it is.

## Turning it off

Untick **Send diagnostics automatically** in **Settings → Diagnostics**. No more reports are made or sent, and reports waiting on your PC are deleted. A report that is already uploading at that moment may still finish.

## Deleting your data

**Settings → Diagnostics → Delete my data** deletes everything the server holds for your install, deletes reports waiting on your PC, turns diagnostics off, and gives your install a new random id. If you're offline at that moment, ClipLite deletes the server data as soon as it can reach the server again.

A few small things remain after a delete:

- The server keeps the old random install id and a one-way hash of its secret, marked as deleted, so that late requests from the old install (for example a report that was still uploading) are refused instead of being stored again. Neither is personal data: both are random and say nothing about you or your PC.
- Report files are removed right away in normal operation, but if storage cleanup fails at that moment, a file can stay in private storage for up to about 25 hours until the hourly cleanup removes it.
- Reports of the same problem are grouped, and each group has a short title built from the error text with personal details removed. When a delete leaves a group with no reports, its title is replaced with "(reports deleted)". If other people's reports of the same problem remain, the group and its title stay, because they describe those reports too. Notes the maintainer wrote about a problem (for example "fixed in 1.5") are kept.

## Questions

Open an issue on GitHub: <https://github.com/ElvisOkereke/ClipLite/issues>. Please don't paste a report into a public issue.
