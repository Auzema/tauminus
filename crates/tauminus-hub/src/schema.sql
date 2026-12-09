-- SPDX-FileCopyrightText: 2026 Tauminus contributors
-- SPDX-License-Identifier: GPL-3.0-or-later

BEGIN;
CREATE SCHEMA IF NOT EXISTS tauminus_hub;
CREATE TABLE IF NOT EXISTS tauminus_hub.vaults (
    id bytea PRIMARY KEY CHECK (octet_length(id) = 16),
    first_hash bytea NOT NULL CHECK (octet_length(first_hash) = 32),
    sequence bigint NOT NULL CHECK (sequence BETWEEN 0 AND 4095),
    head_hash bytea NOT NULL CHECK (octet_length(head_hash) = 32),
    history bytea NOT NULL CHECK (octet_length(history) BETWEEN 1 AND 67125248)
);
CREATE TABLE IF NOT EXISTS tauminus_hub.item_versions (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    item_id bytea NOT NULL CHECK (octet_length(item_id) = 16),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    envelope bytea NOT NULL CHECK (octet_length(envelope) BETWEEN 1 AND 4194304),
    PRIMARY KEY (vault, digest)
);
COMMIT;
