const ERRORS: Record<string, string> = {
  not_allowed: "That GitHub account is not allowed to use this dashboard.",
  denied: "GitHub sign-in was cancelled.",
  github: "GitHub sign-in failed. Try again.",
};

export default function Login({ error }: { error: string | null }) {
  return (
    <div className="login">
      <div className="login-card">
        <div className="brand">
          <i /> ClipLite <span className="brand-sub">triage</span>
        </div>
        <h1>Diagnostics dashboard</h1>
        <p className="muted">
          Owner-only. Reports sent by ClipLite installs with diagnostics turned on, grouped by symptom.
        </p>
        {error && (
          <div className="banner banner-error" role="alert">
            {ERRORS[error] ?? "Sign-in failed."}
          </div>
        )}
        <a className="btn primary login-btn" href="/auth/login">
          Sign in with GitHub
        </a>
        <p className="small muted">
          What is collected and how long it is kept:{" "}
          <a href="/privacy" target="_blank" rel="noreferrer">
            privacy notice
          </a>
          .
        </p>
      </div>
    </div>
  );
}
