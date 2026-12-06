-- SPDX-License-Identifier: Apache-2.0
-- Fictional append-only fixture. Apply once to a fresh T0 database.
INSERT INTO crm.query_document_accounts (account_id, region) VALUES (1, 'west');
INSERT INTO crm.query_document_events (event_id, account_id, effective_on, amount, private_note)
VALUES (1, 1, '2026-09-30', 10, 'hidden-fixture');
