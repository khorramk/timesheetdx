-- Control-plane tables for multi-tenant DB routing (M1). Runs on control DB only.
CREATE TABLE IF NOT EXISTS tenant_db_configs (
    company_id UUID PRIMARY KEY REFERENCES companies(id) ON DELETE CASCADE,
    engine TEXT NOT NULL DEFAULT 'postgres' CHECK (engine IN ('postgres')),
    status TEXT NOT NULL DEFAULT 'shared' CHECK (status IN ('shared','pending','external_active','error','disabled')),
    encrypted_database_url TEXT,
    display_host TEXT,
    display_database TEXT,
    display_username TEXT,
    last_tested_at TIMESTAMPTZ,
    last_provisioned_at TIMESTAMPTZ,
    last_migrated_at TIMESTAMPTZ,
    cutover_at TIMESTAMPTZ,
    last_error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS login_directory (
    email_normalized TEXT PRIMARY KEY,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id UUID NOT NULL,
    is_platform_owner BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_login_directory_company ON login_directory(company_id);

-- Backfill routing for existing users (shared fallback)
INSERT INTO login_directory(email_normalized, company_id, user_id, is_platform_owner)
SELECT lower(u.email), u.company_id, u.id, (r.name = 'PlatformOwner')
FROM users u
JOIN roles r ON r.id = u.role_id
ON CONFLICT (email_normalized) DO UPDATE SET
    company_id = EXCLUDED.company_id,
    user_id = EXCLUDED.user_id,
    is_platform_owner = EXCLUDED.is_platform_owner,
    updated_at = now();

-- Ensure every company has a config row (shared default)
INSERT INTO tenant_db_configs(company_id, status)
SELECT id, 'shared' FROM companies
ON CONFLICT (company_id) DO NOTHING;
