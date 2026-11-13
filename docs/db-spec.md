# Database Architecture & Schema Reference

> **Project:** Staff Attendance, Timesheet & Leave Management System  
> **Database:** PostgreSQL 16+  
> **Backend Integration:** Rust (`sqlx` with compile-time checked queries)  
> **Timezone Standard:** UTC (`TIMESTAMPTZ`) across all tables  

---

## 1. Core Domains & Module Separation

The database is divided into 6 strictly separated domains to ensure clean architecture and independent feature scalability:
1. **User Management & RBAC:** Roles, users, permissions, and hierarchical manager relationships.
2. **Attendance & Breaks:** Daily check-ins, check-outs, break periods, and anti-duplicate check-in locks.
3. **Timesheets:** Aggregated gross/net hours, overtime calculations, and manager approval flows.
4. **Leave Management:** Leave types, balances, multi-day requests, and cloud file attachments (R2/S3).
5. **TOIL & Remote Work:** Time Off In Lieu (TOIL) ledger tracking and remote working location schedules.
6. **System Audit & Calendar:** Immutable JSONB audit logs and company working calendar/holiday flags.

---

## 2. Table Schemas & Relationships

### A. Users & Roles
* `roles`: Defines system access levels (`Staff`, `Manager`, `Administrator`).
* `users`: Core user entity with a self-referential `manager_id` foreign key for line management.
* `permissions` & `role_permissions`: Granular RBAC join tables.

### B. Attendance & Breaks (`attendance`, `breaks`)
* Tracks daily punch-ins.
* **Critical Guardrail:** The partial unique index `idx_unique_active_checkin` ensures a user cannot have more than one active check-in where `check_out IS NULL`.
* `breaks` links 1-to-many to `attendance` to record multiple break sessions per shift.

### C. Timesheets (`timesheets`)
* Aggregates weekly or bi-weekly periods (`period_start` to `period_end`).
* Stores pre-calculated `total_gross_hours`, `total_break_hours`, `total_net_hours`, and `overtime_hours`.
* Status managed via `approval_status` enum (`Pending`, `Approved`, `Rejected`).

### D. Leave Management (`leave_types`, `leave_balances`, `leave_requests`, `leave_attachments`)
* `leave_balances`: Tracks yearly entitlements, carry-overs, taken, and pending hours per user and leave type.
* `leave_requests`: Manages date ranges, half-day flags, and approval statuses.
* `leave_attachments`: Stores metadata pointing to cloud storage objects (AWS S3 / Cloudflare R2).

### E. TOIL & Remote Work (`toil_transactions`, `remote_working`)
* `toil_transactions`: Ledger-based tracking where hours can be `Earned`, `Used`, `Adjustment`, or `Expired`.
* `remote_working`: Tracks planned or approved remote/hybrid working dates.

### F. Audit & Calendar (`audit_logs`, `working_calendar`)
* `audit_logs`: Stores `JSONB` snapshots (`old_values` and `new_values`) for every critical state change.
* `working_calendar`: Stores public holidays and company-defined weekends.

---

## 3. SQLx & Rust Integration Guidelines for AI Agents

When writing Rust backend queries using `sqlx`, adhere to the following standards:

1. **Compile-Time Safety:** Always prefer `sqlx::query!` or `sqlx::query_as!` macros over dynamic string queries to leverage compile-time schema checking.
2. **Enum Mapping:** Map PostgreSQL custom enums (`approval_status`, `toil_transaction_type`) directly to Rust enums using `#[sqlx(rename_all = "PascalCase")]` or `#[sqlx(type_name = "approval_status")]`.
3. **UUID Handling:** Use `sqlx::types::Uuid` for all primary and foreign key ID fields.
4. **Timezones:** Always query and store datetimes as `chrono::DateTime<chrono::Utc>`.