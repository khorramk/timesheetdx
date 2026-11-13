CREATE EXTENSION IF NOT EXISTS pgcrypto;
CREATE EXTENSION IF NOT EXISTS btree_gist;

CREATE TABLE roles (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL UNIQUE CHECK (name IN ('Staff','Manager','Administrator')),
    description TEXT NOT NULL DEFAULT ''
);
CREATE TABLE permissions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    code TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT ''
);
CREATE TABLE role_permissions (
    role_id UUID NOT NULL REFERENCES roles(id) ON DELETE CASCADE,
    permission_id UUID NOT NULL REFERENCES permissions(id) ON DELETE CASCADE,
    PRIMARY KEY (role_id, permission_id)
);
CREATE TABLE users (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    role_id UUID NOT NULL REFERENCES roles(id),
    manager_id UUID REFERENCES users(id),
    email TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    full_name TEXT NOT NULL,
    job_title TEXT NOT NULL DEFAULT '',
    department TEXT NOT NULL DEFAULT '',
    phone TEXT,
    timezone TEXT NOT NULL DEFAULT 'UTC',
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE attendance (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    check_in TIMESTAMPTZ NOT NULL DEFAULT now(),
    check_out TIMESTAMPTZ,
    notes TEXT,
    location TEXT NOT NULL DEFAULT 'Office',
    correction_reason TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (check_out IS NULL OR check_out >= check_in)
);
CREATE UNIQUE INDEX idx_unique_active_checkin ON attendance(user_id) WHERE check_out IS NULL;
CREATE INDEX idx_attendance_user_checkin ON attendance(user_id, check_in DESC);
CREATE TABLE breaks (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    attendance_id UUID NOT NULL REFERENCES attendance(id) ON DELETE CASCADE,
    started_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    ended_at TIMESTAMPTZ,
    CHECK (ended_at IS NULL OR ended_at >= started_at)
);
CREATE UNIQUE INDEX idx_one_open_break_per_shift ON breaks(attendance_id) WHERE ended_at IS NULL;

CREATE TABLE timesheets (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    period_start DATE NOT NULL,
    period_end DATE NOT NULL,
    total_gross_hours NUMERIC(8,2) NOT NULL DEFAULT 0,
    total_break_hours NUMERIC(8,2) NOT NULL DEFAULT 0,
    total_net_hours NUMERIC(8,2) NOT NULL DEFAULT 0,
    overtime_hours NUMERIC(8,2) NOT NULL DEFAULT 0,
    approval_status TEXT NOT NULL DEFAULT 'Draft' CHECK (approval_status IN ('Draft','Pending','Approved','Rejected')),
    submitted_at TIMESTAMPTZ,
    decided_at TIMESTAMPTZ,
    decided_by UUID REFERENCES users(id),
    decision_comments TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (period_end >= period_start),
    UNIQUE (user_id, period_start, period_end)
);
CREATE INDEX idx_timesheets_user_period ON timesheets(user_id, period_start DESC);

CREATE TABLE leave_types (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    name TEXT NOT NULL UNIQUE,
    unit TEXT NOT NULL DEFAULT 'days' CHECK (unit IN ('days','hours')),
    requires_approval BOOLEAN NOT NULL DEFAULT TRUE,
    enabled BOOLEAN NOT NULL DEFAULT TRUE
);
CREATE TABLE leave_balances (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    leave_type_id UUID NOT NULL REFERENCES leave_types(id),
    year INTEGER NOT NULL,
    entitlement NUMERIC(8,2) NOT NULL DEFAULT 0,
    carry_over NUMERIC(8,2) NOT NULL DEFAULT 0,
    taken NUMERIC(8,2) NOT NULL DEFAULT 0,
    pending NUMERIC(8,2) NOT NULL DEFAULT 0,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (user_id, leave_type_id, year),
    CHECK (entitlement >= 0 AND carry_over >= 0 AND taken >= 0 AND pending >= 0)
);
CREATE TABLE leave_requests (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    leave_type_id UUID NOT NULL REFERENCES leave_types(id),
    start_date DATE NOT NULL,
    end_date DATE NOT NULL,
    is_half_day BOOLEAN NOT NULL DEFAULT FALSE,
    total_days NUMERIC(6,2) NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'Pending' CHECK (status IN ('Pending','Approved','Rejected','Cancelled')),
    submitted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at TIMESTAMPTZ,
    decided_by UUID REFERENCES users(id),
    decision_comments TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (end_date >= start_date),
    CHECK (total_days > 0)
);
ALTER TABLE leave_requests ADD CONSTRAINT no_overlapping_active_leave
    EXCLUDE USING gist (user_id WITH =, daterange(start_date,end_date,'[]') WITH &&)
    WHERE (status IN ('Pending','Approved'));
CREATE INDEX idx_leave_requests_user_dates ON leave_requests(user_id, start_date, end_date);
CREATE TABLE leave_approvals (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    leave_request_id UUID NOT NULL REFERENCES leave_requests(id) ON DELETE CASCADE,
    approver_id UUID NOT NULL REFERENCES users(id),
    decision TEXT NOT NULL CHECK (decision IN ('Approved','Rejected')),
    comments TEXT NOT NULL DEFAULT '',
    decided_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE leave_attachments (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    leave_request_id UUID NOT NULL REFERENCES leave_requests(id) ON DELETE CASCADE,
    uploaded_by UUID NOT NULL REFERENCES users(id),
    object_key TEXT NOT NULL,
    file_name TEXT NOT NULL,
    content_type TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE toil_transactions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    transaction_type TEXT NOT NULL CHECK (transaction_type IN ('Earned','Used','Adjustment','Expired')),
    hours NUMERIC(8,2) NOT NULL CHECK (hours <> 0),
    reason TEXT NOT NULL,
    source_id UUID,
    expires_at TIMESTAMPTZ,
    created_by UUID REFERENCES users(id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_toil_user_created ON toil_transactions(user_id, created_at DESC);
CREATE TABLE toil_requests (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    request_type TEXT NOT NULL CHECK (request_type IN ('Credit','Usage')),
    hours NUMERIC(8,2) NOT NULL CHECK (hours > 0),
    requested_date DATE NOT NULL,
    reason TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'Pending' CHECK (status IN ('Pending','Approved','Rejected','Cancelled')),
    submitted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at TIMESTAMPTZ,
    decided_by UUID REFERENCES users(id),
    decision_comments TEXT
);

CREATE TABLE remote_working (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    start_date DATE NOT NULL,
    end_date DATE NOT NULL,
    location TEXT NOT NULL,
    arrangement TEXT NOT NULL DEFAULT 'Full day' CHECK (arrangement IN ('Full day','Morning only','Afternoon only')),
    notes TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'Pending' CHECK (status IN ('Pending','Approved','Rejected','Cancelled')),
    submitted_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    decided_at TIMESTAMPTZ,
    decided_by UUID REFERENCES users(id),
    decision_comments TEXT,
    CHECK (end_date >= start_date)
);
ALTER TABLE remote_working ADD CONSTRAINT no_overlapping_remote_arrangements
    EXCLUDE USING gist (user_id WITH =, daterange(start_date,end_date,'[]') WITH &&)
    WHERE (status IN ('Pending','Approved'));
CREATE INDEX idx_remote_user_dates ON remote_working(user_id,start_date,end_date);
CREATE TABLE working_calendar (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    calendar_date DATE NOT NULL UNIQUE,
    name TEXT NOT NULL,
    is_working_day BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE audit_logs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    occurred_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    actor_id UUID REFERENCES users(id),
    entity_name TEXT NOT NULL,
    entity_id UUID NOT NULL,
    action TEXT NOT NULL,
    old_values JSONB,
    new_values JSONB,
    reason TEXT
);
CREATE INDEX idx_audit_entity ON audit_logs(entity_name,entity_id,occurred_at DESC);
CREATE OR REPLACE FUNCTION reject_audit_mutation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE EXCEPTION 'audit_logs are append-only'; END $$;
CREATE TRIGGER audit_logs_no_update BEFORE UPDATE OR DELETE ON audit_logs
    FOR EACH ROW EXECUTE FUNCTION reject_audit_mutation();
CREATE TABLE notifications (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id UUID NOT NULL REFERENCES users(id),
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    read_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX idx_notifications_user ON notifications(user_id,created_at DESC);

CREATE TABLE business_settings (
    setting_key TEXT PRIMARY KEY,
    setting_value JSONB NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
INSERT INTO roles(name,description) VALUES
 ('Staff','Staff self-service access'),('Manager','Direct-report management'),('Administrator','System administration') ON CONFLICT DO NOTHING;
INSERT INTO permissions(code,description) VALUES
 ('attendance:self','View and manage own attendance'),('timesheets:self','View and submit own timesheets'),
 ('leave:self','View and request own leave'),('toil:self','View and request own TOIL'),
 ('remote:self','View and request own remote work'),('reports:team','View direct-report summaries'),
 ('approvals:team','Review direct-report requests'),('admin:all','Manage permitted system records') ON CONFLICT DO NOTHING;
INSERT INTO role_permissions(role_id,permission_id)
 SELECT r.id,p.id FROM roles r CROSS JOIN permissions p
 WHERE (r.name='Staff' AND p.code LIKE '%:self')
    OR (r.name='Manager' AND p.code IN ('attendance:self','timesheets:self','leave:self','toil:self','remote:self','reports:team','approvals:team'))
    OR r.name='Administrator' ON CONFLICT DO NOTHING;
INSERT INTO leave_types(name,unit) VALUES ('Annual leave','days'),('Sick leave','days'),('Carer leave','days') ON CONFLICT DO NOTHING;
INSERT INTO business_settings(setting_key,setting_value,description) VALUES
 ('standard_week_hours','37.5','Standard weekly hours; confirm against company schedules.'),
 ('annual_leave_entitlement_days','25','Demo default only; configure per employee/company policy.'),
 ('approval_policy','"line_manager"','Demo default; supported policy must be confirmed.'),
 ('toil_conversion_rate','1.0','Demo default multiplier; confirm TOIL policy.'),
 ('toil_max_balance_hours','null','No cap configured until policy is confirmed.'),
 ('toil_expiry_days','null','No expiry configured until policy is confirmed.'),
 ('remote_work_approval_required','true','Demo default; confirm remote work policy.'),
 ('workweek_days','[1,2,3,4,5]','ISO weekdays considered working days by demo defaults.')
 ON CONFLICT (setting_key) DO NOTHING;
