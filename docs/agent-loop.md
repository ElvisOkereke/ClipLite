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
