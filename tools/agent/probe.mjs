// Gateway reachability probe: one minimal Messages API call.
// Node built-ins only. Prints the HTTP status and usage.input_tokens; never the key.

const rawBase = process.env.FUELIX_BASE_URL ?? "";
const key = process.env.FUELIX_API_KEY ?? "";

if (!rawBase || !key) {
  console.error("missing environment variable: FUELIX_BASE_URL and FUELIX_API_KEY must both be set");
  process.exit(1);
}

const base = rawBase.replace(/\/+$/, "");

let res;
let body;
try {
  res = await fetch(`${base}/v1/messages`, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${key}`,
      "anthropic-version": "2023-06-01",
      "content-type": "application/json",
      "User-Agent": "claude-cli/probe (agent-loop)",
    },
    body: JSON.stringify({
      model: "claude-haiku-5-5",
      max_tokens: 5,
      messages: [{ role: "user", content: "ok" }],
    }),
  });
  body = await res.text();
} catch (err) {
  console.error(`request failed: ${err?.name ?? "Error"}`);
  process.exit(1);
}

if (res.status !== 200) {
  // Scrub the key in case the gateway echoes it back.
  const safe = body.split(key).join("<k>").slice(0, 200);
  console.error(`status: ${res.status}`);
  console.error(`body: ${safe}`);
  process.exit(1);
}

let inputTokens;
try {
  inputTokens = JSON.parse(body)?.usage?.input_tokens;
} catch {
  inputTokens = undefined;
}

console.log(`status: ${res.status}`);
console.log(`usage.input_tokens: ${inputTokens ?? "unknown"}`);
process.exit(0);
