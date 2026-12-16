-- Durable model spend: a metered call's reservation is written here before it is forwarded
-- and moved into est_usd when it settles, so a crash leaves it counted (startup charges any
-- leftover). Rows are bound to one GitHub run attempt.
ALTER TABLE agent_runs
    ADD COLUMN reserved_usd        numeric(14,6) NOT NULL DEFAULT 0,
    ADD COLUMN github_run_attempt  integer;
CREATE UNIQUE INDEX agent_runs_github_run_attempt_idx ON agent_runs (github_run_id, github_run_attempt);
