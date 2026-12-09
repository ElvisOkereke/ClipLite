-- ClipLite diagnostics ingestion schema.

CREATE TABLE installs (
    id          uuid PRIMARY KEY,
    -- Hex SHA-256 of the install secret (the secret itself is never stored).
    secret_hash text NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    -- Set by "Delete my data"; every later request for this id gets 410.
    deleted_at  timestamptz
);
CREATE INDEX installs_secret_hash_idx ON installs (secret_hash);

CREATE TABLE groups (
    id            bigserial PRIMARY KEY,
    fp_version    integer NOT NULL,
    -- Full server-computed fingerprint, "v<fp_version>:<sha256 hex>".
    fingerprint   text NOT NULL,
    title         text NOT NULL,
    status        text NOT NULL DEFAULT 'new',
    note          text,
    issue_url     text,
    first_seen    timestamptz NOT NULL DEFAULT now(),
    last_seen     timestamptz NOT NULL DEFAULT now(),
    -- Completed reports plus seen-again occurrences.
    report_count  bigint NOT NULL DEFAULT 0,
    install_count bigint NOT NULL DEFAULT 0,
    UNIQUE (fp_version, fingerprint)
);

CREATE TABLE reports (
    id              uuid PRIMARY KEY,
    install_id      uuid NOT NULL REFERENCES installs (id),
    group_id        bigint NOT NULL REFERENCES groups (id),
    app_version     text NOT NULL,
    git_sha         text NOT NULL,
    trigger         text NOT NULL,
    -- The request manifest after server-side leak redaction.
    manifest        jsonb NOT NULL,
    object_key      text NOT NULL,
    bundle_bytes    bigint NOT NULL,
    state           text NOT NULL DEFAULT 'pending'
                    CHECK (state IN ('pending', 'complete', 'redacted')),
    server_redacted boolean NOT NULL DEFAULT false,
    created_at      timestamptz NOT NULL DEFAULT now(),
    completed_at    timestamptz
);
CREATE INDEX reports_install_idx ON reports (install_id);
CREATE INDEX reports_group_idx ON reports (group_id);
CREATE INDEX reports_state_created_idx ON reports (state, created_at);
CREATE INDEX reports_object_key_idx ON reports (object_key);

CREATE TABLE report_seen (
    install_id  uuid NOT NULL REFERENCES installs (id),
    fingerprint text NOT NULL,
    app_version text NOT NULL,
    count       bigint NOT NULL,
    last_seen   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (install_id, fingerprint, app_version)
);
CREATE INDEX report_seen_fingerprint_idx ON report_seen (fingerprint);
