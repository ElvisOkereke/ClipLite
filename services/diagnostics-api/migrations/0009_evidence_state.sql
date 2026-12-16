-- What a run's evidence snapshot means, so a dropped snapshot never reads as "no evidence":
-- 'present' (the snapshot holds the evidence the agent saw), 'none' (the session opened
-- with no evidence), 'cleared' (a snapshot existed and was dropped by finish, the reaper or
-- "Delete my data"). NULL until the session opens. evidence_install_ids lists the installs
-- whose reports the snapshot holds, so "Delete my data" can purge it.
ALTER TABLE agent_runs
    ADD COLUMN evidence_state text CHECK (evidence_state IN ('none', 'present', 'cleared')),
    ADD COLUMN evidence_install_ids uuid[];
-- Rows from before this migration: a snapshot is 'present'; an opened session without one
-- is unknown, so it fails closed as 'cleared'.
UPDATE agent_runs SET evidence_state = CASE
        WHEN evidence_snapshot IS NOT NULL THEN 'present'
        WHEN session_opened_at IS NOT NULL THEN 'cleared'
    END;
CREATE INDEX agent_runs_evidence_install_ids_idx ON agent_runs USING gin (evidence_install_ids);
