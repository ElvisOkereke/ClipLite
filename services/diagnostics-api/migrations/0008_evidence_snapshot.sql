-- The evidence a run's agent saw, frozen when its session opened (the exact JSON the
-- evidence route returns; NULL when there was none). The publish job's leak check reads the
-- same snapshot with the ledger token. Cleared when the run finishes, and by the reaper for
-- runs that never finished.
ALTER TABLE agent_runs ADD COLUMN evidence_snapshot jsonb;
