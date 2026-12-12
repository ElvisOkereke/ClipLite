-- Ledger of automated agent runs: one row per run, finished once with its token use and cost.
CREATE TABLE agent_runs (
    id                 bigserial PRIMARY KEY,
    issue_number       integer NOT NULL,
    label              text NOT NULL,
    model              text NOT NULL,
    started_at         timestamptz NOT NULL DEFAULT now(),
    finished_at        timestamptz,
    input_tokens       bigint,
    output_tokens      bigint,
    cache_read_tokens  bigint,
    cache_write_tokens bigint,
    est_usd            numeric(10,4),
    outcome            text CHECK (outcome IN ('pr', 'blocked', 'over_budget', 'error')),
    pr_url             text
);
CREATE INDEX agent_runs_started_idx ON agent_runs (started_at);
