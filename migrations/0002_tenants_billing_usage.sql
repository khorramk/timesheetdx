CREATE TABLE companies (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL,
    slug TEXT NOT NULL UNIQUE,
    status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','suspended','closed')),
    subscription_status TEXT NOT NULL DEFAULT 'trialing' CHECK (subscription_status IN ('trialing','active','past_due','canceled','licensed')),
    trial_ends_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
INSERT INTO companies(name,slug,subscription_status,trial_ends_at)
VALUES ('Daylight Demo Company','daylight-demo','licensed',now()+interval '100 years')
ON CONFLICT(slug) DO NOTHING;

ALTER TABLE users ADD COLUMN company_id UUID REFERENCES companies(id) ON DELETE CASCADE;
UPDATE users SET company_id=(SELECT id FROM companies WHERE slug='daylight-demo') WHERE company_id IS NULL;
ALTER TABLE users ALTER COLUMN company_id SET NOT NULL;
ALTER TABLE roles DROP CONSTRAINT IF EXISTS roles_name_check;
ALTER TABLE roles ADD CONSTRAINT roles_name_check CHECK (name IN ('Staff','Manager','Administrator','CompanyAdmin','PlatformOwner'));
INSERT INTO roles(name,description) VALUES
 ('CompanyAdmin','Manage one company workspace and billing'),
 ('PlatformOwner','Manage platform-level company and license operations')
ON CONFLICT(name) DO NOTHING;
CREATE INDEX idx_users_company_role ON users(company_id,role_id);

DO $$
DECLARE t TEXT;
BEGIN
  FOREACH t IN ARRAY ARRAY['attendance','timesheets','leave_balances','leave_requests','toil_transactions','toil_requests','remote_working','notifications'] LOOP
    EXECUTE format('ALTER TABLE %I ADD COLUMN company_id UUID REFERENCES companies(id) ON DELETE CASCADE', t);
    EXECUTE format('UPDATE %I x SET company_id=u.company_id FROM users u WHERE u.id=x.user_id', t);
    EXECUTE format('ALTER TABLE %I ALTER COLUMN company_id SET NOT NULL', t);
    EXECUTE format('CREATE INDEX ON %I(company_id)', t);
  END LOOP;
  ALTER TABLE breaks ADD COLUMN company_id UUID REFERENCES companies(id) ON DELETE CASCADE;
  UPDATE breaks b SET company_id=a.company_id FROM attendance a WHERE a.id=b.attendance_id;
  ALTER TABLE breaks ALTER COLUMN company_id SET NOT NULL;
  ALTER TABLE leave_approvals ADD COLUMN company_id UUID REFERENCES companies(id) ON DELETE CASCADE;
  UPDATE leave_approvals a SET company_id=r.company_id FROM leave_requests r WHERE r.id=a.leave_request_id;
  ALTER TABLE leave_approvals ALTER COLUMN company_id SET NOT NULL;
  ALTER TABLE leave_attachments ADD COLUMN company_id UUID REFERENCES companies(id) ON DELETE CASCADE;
  UPDATE leave_attachments a SET company_id=r.company_id FROM leave_requests r WHERE r.id=a.leave_request_id;
  ALTER TABLE leave_attachments ALTER COLUMN company_id SET NOT NULL;
  ALTER TABLE audit_logs ADD COLUMN company_id UUID REFERENCES companies(id) ON DELETE CASCADE;
  UPDATE audit_logs SET company_id=(SELECT id FROM companies WHERE slug='daylight-demo') WHERE company_id IS NULL;
  ALTER TABLE audit_logs ALTER COLUMN company_id SET NOT NULL;
END $$;

CREATE TABLE company_settings (
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    setting_key TEXT NOT NULL,
    setting_value JSONB NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY(company_id,setting_key)
);
INSERT INTO company_settings(company_id,setting_key,setting_value,description)
SELECT c.id,s.setting_key,s.setting_value,s.description FROM companies c CROSS JOIN business_settings s;

CREATE TABLE subscriptions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    company_id UUID NOT NULL UNIQUE REFERENCES companies(id) ON DELETE CASCADE,
    provider TEXT NOT NULL DEFAULT 'stripe',
    provider_customer_id TEXT,
    provider_subscription_id TEXT UNIQUE,
    provider_price_id TEXT,
    seat_count INTEGER NOT NULL DEFAULT 1 CHECK (seat_count > 0),
    status TEXT NOT NULL DEFAULT 'trialing' CHECK (status IN ('trialing','active','past_due','canceled','incomplete')),
    trial_ends_at TIMESTAMPTZ,
    current_period_end TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE stripe_events (
    event_id TEXT PRIMARY KEY,
    processed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE company_licenses (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    license_hash TEXT NOT NULL UNIQUE,
    seat_limit INTEGER NOT NULL CHECK (seat_limit > 0),
    expires_at TIMESTAMPTZ,
    issued_by UUID NOT NULL REFERENCES users(id),
    activated_company_id UUID REFERENCES companies(id) ON DELETE SET NULL,
    activated_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE app_tracking_consents (
    user_id UUID PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    opted_in BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE app_usage_events (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    app_name TEXT NOT NULL,
    process_name TEXT NOT NULL,
    started_at TIMESTAMPTZ NOT NULL,
    duration_seconds INTEGER NOT NULL CHECK (duration_seconds > 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_app_usage_company_user_date ON app_usage_events(company_id,user_id,started_at DESC);
CREATE TABLE app_usage_daily (
    company_id UUID NOT NULL REFERENCES companies(id) ON DELETE CASCADE,
    user_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    usage_date DATE NOT NULL,
    app_name TEXT NOT NULL,
    process_name TEXT NOT NULL,
    duration_seconds BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY(company_id,user_id,usage_date,process_name)
);
