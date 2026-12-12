-- Server-side run sessions: a run row knows its GitHub Actions run and its dollar cap, holds
-- the SHA-256 of its one run token, and accumulates the metered model spend itself.
ALTER TABLE agent_runs
    ADD COLUMN github_run_id      bigint,
    ADD COLUMN cap_usd            numeric(10,4),
    ADD COLUMN token_hash         text UNIQUE,
    ADD COLUMN token_expires_at   timestamptz,
    ADD COLUMN session_opened_at  timestamptz,
    ADD COLUMN llm_requests       integer NOT NULL DEFAULT 0;
-- Per-call increments are small (a haiku call can cost well under $0.0001): keep six places.
ALTER TABLE agent_runs ALTER COLUMN est_usd TYPE numeric(14,6);
