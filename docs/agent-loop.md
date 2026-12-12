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

Set all three or none. With none, `POST /internal/triage` is not registered. With only some, the service refuses to start, and the error names what is missing without echoing the key. `GITHUB_ISSUES_TOKEN` is retired.

### App manifest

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

### Owner steps

1. Create the App, either way:
   - **Manifest flow:** open `https://github.com/settings/apps/new?manifest=<the JSON above, URL-encoded>`. Confirm the name and create it.
   - **By hand:** go to Settings, Developer settings, GitHub Apps, New GitHub App. Use the name and URL above, untick Webhook Active, and keep "Only on this account". Under Repository permissions set Issues to Read and write (Metadata is Read-only automatically). Subscribe to no events.
2. On the App's page, generate a private key. GitHub downloads a `.pem` file.
3. Install the App on `ElvisOkereke/ClipLite` only (Install App, Only select repositories).
4. Note the App id (the App's settings page) and the installation id (the number at the end of the installation's URL, `.../settings/installations/<id>`).
5. Store the three values as the service's secrets, piping the key in so it never lands in shell history or state, then delete the downloaded `.pem`.
