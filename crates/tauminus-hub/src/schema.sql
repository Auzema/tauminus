-- SPDX-FileCopyrightText: 2026 Tauminus contributors
-- SPDX-License-Identifier: GPL-3.0-or-later

BEGIN;
CREATE SCHEMA IF NOT EXISTS tauminus_hub;
CREATE TABLE IF NOT EXISTS tauminus_hub.vaults (
    id bytea PRIMARY KEY CHECK (octet_length(id) = 16),
    first_hash bytea NOT NULL CHECK (octet_length(first_hash) = 32),
    sequence bigint NOT NULL CONSTRAINT vaults_sequence_nonnegative CHECK (sequence >= 0),
    head_hash bytea NOT NULL CHECK (octet_length(head_hash) = 32),
    initial_history bytea NOT NULL CHECK (octet_length(initial_history) BETWEEN 1 AND 67125248)
);
-- Existing rows keep their originally verified first batch in vaults.initial_history.
-- The original sequence bound applied to one upload rather than a vault's lifetime.
DO $migration$
BEGIN
    IF EXISTS (SELECT 1 FROM information_schema.columns
               WHERE table_schema='tauminus_hub' AND table_name='vaults' AND column_name='history') THEN
        ALTER TABLE tauminus_hub.vaults RENAME COLUMN history TO initial_history;
    END IF;
    IF EXISTS (SELECT 1 FROM pg_constraint
               WHERE conrelid='tauminus_hub.vaults'::regclass AND conname='vaults_sequence_check') THEN
        ALTER TABLE tauminus_hub.vaults DROP CONSTRAINT vaults_sequence_check,
            ADD CONSTRAINT vaults_sequence_nonnegative CHECK (sequence >= 0);
    END IF;
END
$migration$;
CREATE TABLE IF NOT EXISTS tauminus_hub.membership_batches (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    first_sequence bigint NOT NULL CHECK (first_sequence > 0),
    history bytea NOT NULL CHECK (octet_length(history) BETWEEN 1 AND 67125248),
    PRIMARY KEY (vault, first_sequence)
);
CREATE TABLE IF NOT EXISTS tauminus_hub.item_versions (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    item_id bytea NOT NULL CHECK (octet_length(item_id) = 16),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    envelope bytea NOT NULL CHECK (octet_length(envelope) BETWEEN 1 AND 4194304),
    PRIMARY KEY (vault, digest)
);
-- Allocate share ordinals under the same vault lock as the item write.
CREATE TABLE IF NOT EXISTS tauminus_hub.share_events (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    ordinal bigint NOT NULL CHECK (ordinal > 0),
    membership_sequence bigint NOT NULL CHECK (membership_sequence >= 0),
    actor_device bytea NOT NULL CHECK (octet_length(actor_device) = 16),
    item_id bytea NOT NULL CHECK (octet_length(item_id) = 16),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    PRIMARY KEY (vault, ordinal),
    UNIQUE (vault, digest)
);
-- Session logs are distinct from shared vault items. Neither personal recordings
-- nor the generic item-use path can address these versions.
CREATE TABLE IF NOT EXISTS tauminus_hub.team_log_versions (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    envelope bytea NOT NULL CHECK (octet_length(envelope) BETWEEN 1 AND 4194304),
    PRIMARY KEY (vault, digest)
);
-- Tombstones prevent a retry from bringing a deleted version back.
CREATE TABLE IF NOT EXISTS tauminus_hub.deleted_team_logs (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    PRIMARY KEY (vault, digest)
);
CREATE TABLE IF NOT EXISTS tauminus_hub.team_log_notes (
    vault bytea NOT NULL,
    version bytea NOT NULL,
    ordinal bigint NOT NULL CHECK (ordinal > 0),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    envelope bytea NOT NULL CHECK (octet_length(envelope) BETWEEN 1 AND 65536),
    PRIMARY KEY (vault, version, ordinal),
    UNIQUE (vault, digest),
    FOREIGN KEY (vault, version) REFERENCES tauminus_hub.team_log_versions(vault,digest) ON DELETE CASCADE
);
-- A missing grant denies both actions. Export includes permission to view.
CREATE TABLE IF NOT EXISTS tauminus_hub.team_log_access (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    device bytea NOT NULL CHECK (octet_length(device) = 16),
    may_export boolean NOT NULL,
    PRIMARY KEY (vault, device)
);
-- Keep event rows even when a grant or its target device is removed. The
-- per-vault ordinal is allocated under the same lock as the ACL change.
CREATE TABLE IF NOT EXISTS tauminus_hub.recording_access_events (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    ordinal bigint NOT NULL CHECK (ordinal > 0),
    membership_sequence bigint NOT NULL CHECK (membership_sequence >= 0),
    actor_device bytea NOT NULL CHECK (octet_length(actor_device) = 16),
    target_device bytea NOT NULL CHECK (octet_length(target_device) = 16),
    resulting_grant text NOT NULL CHECK (resulting_grant IN ('none', 'view', 'view_and_export')),
    PRIMARY KEY (vault, ordinal)
);
CREATE INDEX IF NOT EXISTS recording_access_by_target
    ON tauminus_hub.recording_access_events (vault, target_device, ordinal);
-- Only a verified membership writer populates this index. A stale checkpoint
-- cannot authorize a request, including during an upgrade from an older Hub.
ALTER TABLE tauminus_hub.vaults ADD COLUMN IF NOT EXISTS member_devices_head bytea
    CHECK (octet_length(member_devices_head) = 32);
-- The backfill takes the next stale vault in ID order on every iteration.
CREATE INDEX IF NOT EXISTS vaults_stale_member_devices ON tauminus_hub.vaults (id)
    WHERE member_devices_head IS DISTINCT FROM head_hash;
CREATE TABLE IF NOT EXISTS tauminus_hub.member_devices (
    vault bytea NOT NULL REFERENCES tauminus_hub.vaults(id),
    device bytea NOT NULL CHECK (octet_length(device) = 16),
    subject text NOT NULL,
    sign_key bytea NOT NULL CHECK (octet_length(sign_key) = 32),
    seal_key bytea NOT NULL CHECK (octet_length(seal_key) = 32),
    PRIMARY KEY (vault,device)
);
COMMIT;
