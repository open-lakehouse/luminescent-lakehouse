-- The callers the function's tests authenticate as, in the test database
-- (neondb's stand-in): five Neon Auth users, and six service accounts with
-- API keys, plus a revoked and an expired key. Every grant comes from the
-- function's reference grants, through the groups `luminescent-migrate
-- workgraph` creates on a branch (created here too): one account's two levels
-- up. A plain Postgres has no `neon_auth`, so its `user` table is created here
-- with the columns the server reads. `authz` comes from `luminescent-migrate
-- authz`. The ids are this fixture's own (3c0f…), apart from unitycatalog's
-- and authz's. Safe to run again.

CREATE SCHEMA IF NOT EXISTS neon_auth;
CREATE TABLE IF NOT EXISTS neon_auth."user" (
    id            uuid PRIMARY KEY,
    email         text,
    "emailVerified" bool,
    role          text,
    banned        bool,
    "banReason"   text,
    "banExpires"  timestamptz
);

INSERT INTO neon_auth."user" (id, email, "emailVerified", role, banned)
VALUES
    -- An operator and an approver: MCP Apps.
    ('3c0f0000-0000-4000-8000-000000000001', 'operator@example.com', true, NULL, false),
    -- An operator, no apps.
    ('3c0f0000-0000-4000-8000-000000000002', 'watcher@example.com', true, NULL, false),
    -- An operator, but banned.
    ('3c0f0000-0000-4000-8000-000000000003', 'banned@example.com', true, NULL, true),
    -- In no group.
    ('3c0f0000-0000-4000-8000-000000000004', 'nobody@example.com', true, NULL, false),
    -- Only an approver: no role.
    ('3c0f0000-0000-4000-8000-000000000005', 'approver@example.com', true, NULL, false)
ON CONFLICT (id) DO UPDATE SET role = EXCLUDED.role, banned = EXCLUDED.banned, "banExpires" = NULL;

INSERT INTO authz.service_accounts (id, name, description)
VALUES
    ('3c0f0000-0000-4000-8000-0000000000a1', 'wg-planner', 'workgraph-neon smoke tests: the planner'),
    ('3c0f0000-0000-4000-8000-0000000000a2', 'wg-reviewer', 'workgraph-neon smoke tests: the reviewer'),
    ('3c0f0000-0000-4000-8000-0000000000a3', 'wg-stranger', 'workgraph-neon smoke tests: no grant'),
    ('3c0f0000-0000-4000-8000-0000000000a6', 'wg-member', 'workgraph-neon smoke tests: a planner by a nested group'),
    ('3c0f0000-0000-4000-8000-0000000000a7', 'wg-executor', 'workgraph-neon smoke tests: the executor'),
    ('3c0f0000-0000-4000-8000-0000000000a8', 'wg-sly', 'workgraph-neon smoke tests: a planner in factory-approvers')
ON CONFLICT (id) DO UPDATE SET name = EXCLUDED.name, disabled_at = NULL;

-- The reference grants' groups (luminescent_migrate::WORKGRAPH_GROUPS), by
-- name: a deploy may have made them already. wg-env is one environment's
-- agents, in factory-planners.
INSERT INTO authz.groups (name, description)
VALUES
    ('factory-operators', 'workgraph: the operator role'),
    ('factory-planners', 'workgraph: the planner role'),
    ('factory-executors', 'workgraph: the executor role'),
    ('factory-reviewers', 'workgraph: the reviewer role'),
    ('factory-approvers', 'workgraph: MCP Apps and approve'),
    ('wg-env', 'workgraph-neon smoke tests: one environment''s agents')
ON CONFLICT (name) DO NOTHING;
INSERT INTO authz.memberships (group_id, principal_type, principal_id)
SELECT g.id, m.principal_type, m.principal_id
FROM (VALUES
    ('factory-operators', 'user', '3c0f0000-0000-4000-8000-000000000001'),
    ('factory-approvers', 'user', '3c0f0000-0000-4000-8000-000000000001'),
    ('factory-operators', 'user', '3c0f0000-0000-4000-8000-000000000002'),
    ('factory-operators', 'user', '3c0f0000-0000-4000-8000-000000000003'),
    ('factory-approvers', 'user', '3c0f0000-0000-4000-8000-000000000005'),
    ('factory-planners', 'service_account', '3c0f0000-0000-4000-8000-0000000000a1'),
    ('factory-reviewers', 'service_account', '3c0f0000-0000-4000-8000-0000000000a2'),
    ('factory-executors', 'service_account', '3c0f0000-0000-4000-8000-0000000000a7'),
    ('factory-planners', 'service_account', '3c0f0000-0000-4000-8000-0000000000a8'),
    ('factory-approvers', 'service_account', '3c0f0000-0000-4000-8000-0000000000a8'),
    ('wg-env', 'service_account', '3c0f0000-0000-4000-8000-0000000000a6')
) AS m (grp, principal_type, principal_id)
JOIN authz.groups g ON g.name = m.grp
ON CONFLICT DO NOTHING;
INSERT INTO authz.memberships (group_id, principal_type, principal_id)
SELECT parent.id, 'group', child.id::text
FROM authz.groups parent, authz.groups child
WHERE parent.name = 'factory-planners' AND child.name = 'wg-env'
ON CONFLICT DO NOTHING;

-- The keys smoke.test.mjs sends: olk_<id>_<64 hex>, the hex `3c` repeated.
INSERT INTO authz.api_keys (id, account_id, sha256, revoked_at, expires_at)
SELECT k.id, k.account_id::uuid,
       sha256(convert_to('olk_' || k.id || '_' || repeat('3c', 32), 'UTF8')),
       k.revoked_at, k.expires_at
FROM (VALUES
    ('3c0f00000000a001', '3c0f0000-0000-4000-8000-0000000000a1', NULL::timestamptz, NULL::timestamptz),
    ('3c0f00000000a002', '3c0f0000-0000-4000-8000-0000000000a2', NULL, NULL),
    ('3c0f00000000a003', '3c0f0000-0000-4000-8000-0000000000a3', NULL, NULL),
    -- The planner's, revoked and expired.
    ('3c0f00000000a004', '3c0f0000-0000-4000-8000-0000000000a1', now() - interval '1 hour', NULL),
    ('3c0f00000000a005', '3c0f0000-0000-4000-8000-0000000000a1', NULL, now() - interval '1 hour'),
    ('3c0f00000000a006', '3c0f0000-0000-4000-8000-0000000000a6', NULL, NULL),
    ('3c0f00000000a007', '3c0f0000-0000-4000-8000-0000000000a7', NULL, NULL),
    ('3c0f00000000a008', '3c0f0000-0000-4000-8000-0000000000a8', NULL, NULL)
) AS k (id, account_id, revoked_at, expires_at)
ON CONFLICT (id) DO UPDATE
SET sha256 = EXCLUDED.sha256, revoked_at = EXCLUDED.revoked_at, expires_at = EXCLUDED.expires_at;
