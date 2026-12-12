-- The `regressed_on` version a regression comment was last posted for (on the group's
-- GitHub issue), so each regression is announced once. NULL: no comment posted yet.
ALTER TABLE groups ADD COLUMN regression_notified_on text;
