-- Dashboard triage: the version a group was fixed in (with status 'fixed').
ALTER TABLE groups ADD COLUMN fixed_in text;
