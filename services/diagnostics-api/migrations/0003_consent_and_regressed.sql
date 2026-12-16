-- The consent text version the user agreed to when the report was sent (NULL: old client).
ALTER TABLE reports ADD COLUMN consent_version integer;
-- A 'fixed' group that a report from the fixed version or later reopens as 'regressed';
-- this is the app version that report came from.
ALTER TABLE groups ADD COLUMN regressed_on text;
