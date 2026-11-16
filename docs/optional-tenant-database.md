# Optional Per-Company Isolated Tenant Postgres Database

## Status
Design/operations specification (docs-first). Implementation must follow this document and update it if behavior changes.

## Summary
Daylight currently uses one shared Postgres database (`DATABASE_URL`) for all tenants and isolates data by `company_id`. This feature adds an **optional, post-signup** path for a company to use its **own external Postgres database** for isolated storage.

- **Default:** company stays on the shared fallback DB (current behavior).
- **Optional:** Company Admin configures an external Postgres URL; after provisioning/migration/cutover, that company’s tenant data is served from its isolated DB.
- **External engines:** **Postgres only** in this phase. MySQL is out of scope.

## Confirmed decisions
| ID | Decision |
|---|---|
| A/A1 | When isolated, **all company operational/tenant data and that company’s user accounts/credentials/roles** live in the company’s external DB. When not configured, use shared fallback DB. Control DB keeps platform/company registry, subscription/license/billing, tenant DB connection config, and login-routing/index data. Platform-level operations stay in control DB. |
| R1 | Company/platform auth registration remains in control context via a **global login directory** (email → company/tenant target) for routing; actual tenant user/auth records live in tenant DB when isolated. |
| D1 | Login UX/API stays the same: single email+password (`POST /v1/auth/login`, `login.html`, `electron/renderer.js`). Control DB resolves tenant by normalized email, then authenticates against the routed DB. |
| C1 | External DB is configured **post-signup, self-service by Company Admin** (company workspace/settings). Signup remains on shared/control path. Provide test/save/provision/migrate/cutover/remove flows. |
| S1 | Store tenant DB URL **encrypted at rest** in control DB using an app-managed key (env `TENANT_DB_ENCRYPTION_KEY`). Decrypt only in memory for pool creation. Never return the full URL after save (masked status/host hint only). Support test/rotate/remove. |
| E1 | External tenant DBs are **Postgres only**; reuse existing schema/migration patterns. |

## Current state (baseline)
- **Single pool/state:** `AppState { db: PgPool, jwt_secret }` (`src/main.rs`), connects via `DATABASE_URL`, runs `sqlx::migrate!("./migrations")` and `seed` on that pool, starts retention job, serves all routes from same state.
- **Auth:** request extractor loads user from `state.db` and enforces subscription/trial gate per request; `POST /v1/auth/login` queries `users` in `state.db`; JWT claims currently `sub,email,role,exp`.
- **Schema:** `migrations/0001_core.sql` (core domain/users/operational tables) and `migrations/0002_tenants_billing_usage.sql` (companies, tenancy columns, billing/licensing, app usage, company settings). Most handlers query `s.db` scoped by `u.company_id`/`u.id`.
- **UI/client:** company admin workspace in `company.html` + `electron/renderer.js`; Electron main (`electron/main.cjs`) proxies API calls to `DAYLIGHT_API_URL`.

## Target architecture

### Control DB (always = `DATABASE_URL`)
Holds control-plane and routing data:
- Platform/company registry: `companies`, `subscriptions`, `stripe_events`, `company_licenses`, platform-level records as needed.
- **Tenant DB config** (per company): encrypted connection material, engine (`postgres`), mode/status, masked host/db display metadata, test/provision/migration/cutover timestamps & errors, audit fields.
- **Login directory** (global): normalized email → `company_id` and tenant routing target (and identifiers needed to locate user/role context), maintained on user create/update/delete/rename and tenant moves. Must enforce/maintain global email uniqueness for D1 routing.
- PlatformOwner identity/auth remains control-scoped/resolvable.

### Tenant data store (per company)
- **Shared fallback:** current shared tenant tables in control/shared DB for companies not opted into isolation.
- **External (isolated):** company’s own Postgres containing that company’s tenant schema and data: users/credentials/roles and all operational records (attendance/breaks, timesheets, leave, toil, remote work, approvals-related data, reports inputs, notifications, app usage, audit, company settings, etc.). Uses same logical schema/migration set as tenant data today.

### Request routing
- **Login:** normalize email → control login directory lookup → resolve tenant/shared DB → authenticate user in that DB → enforce access/billing gates using control-plane company state → issue token with routing context.
- **Authenticated requests:** resolve tenant DB from token/request context (company/tenant target) and load user/execute tenant operations against that DB; use control DB for platform/company billing/licensing/config operations.
- Handlers must not assume a single global pool for tenant data.

## Control-plane data model (planned)

### Tenant DB config (illustrative)
Per-company record in control DB (exact column names/types to be finalized in migration/implementation):
- `company_id` (PK/FK to companies)
- `engine` (`postgres` only)
- `mode/status` (e.g. `shared`, `external_pending`, `external_active`, `error`/`disabled` as needed)
- `encrypted_database_url` (or encrypted payload/nonce/tag fields per S1 scheme)
- masked display fields (e.g. host, db name, username hint) — safe to show in UI/API
- `last_tested_at`, `last_provisioned_at`, `last_migrated_at`, `cutover_at`
- `last_error` (sanitized, no secrets)
- timestamps

### Login directory (illustrative)
Global routing index in control DB:
- `email_normalized` (unique)
- `company_id`
- tenant/user locator fields required for D1/R1 (e.g. user id, role hint if useful, platform-owner flag)
- timestamps / sync metadata

Backfill from existing users on migration/startup path as defined during implementation; default existing companies to shared.

## Security and secret handling (S1)
- **Encryption:** store tenant DB URLs encrypted at rest in control DB with app-managed key `TENANT_DB_ENCRYPTION_KEY`. Decrypt only in memory when creating/testing pools.
- **Key management:** startup must validate key presence/format with safe errors. Document that key loss/rotation without re-encryption flow breaks stored configs.
- **No secret leakage:** never log, return, or render full DB URLs. API/UI show only masked status/host hints after save. Errors must be sanitized.
- **Validation:** test connection before/when saving or activating as appropriate; reject obviously unsafe/invalid inputs with clear messages.
- **Rotation/remove:** support updating credentials and removing/disconnecting config (with defined behavior for active isolated tenants).

## Lifecycle and flows (C1)

### 1. Signup (unchanged path)
- `POST /v1/companies/signup` continues to create company/admin on shared/control path. Login works immediately via D1 once directory entry exists.

### 2. Configure external DB (Company Admin, post-signup)
- View current mode/status and masked connection info.
- **Test:** validate provided Postgres URL connectivity/auth (no persistence of secrets in logs/response).
- **Save:** encrypt and persist config (S1), set status pending/not-active until provisioned/migrated/cut over.

### 3. Provision
- Create/apply tenant schema/migrations on target external Postgres (reuse existing tenant schema patterns: `0001_core.sql`/`0002_tenants_billing_usage.sql` tenant parts as applicable). Target must support required extensions/features (e.g. `pgcrypto`, `btree_gist`, exclusion/range features used by schema).

### 4. Migrate and cut over
- Copy/move all tenant-scoped records for the company from shared to external DB preserving IDs and relationships/integrity (users, memberships/roles data as needed, attendance/breaks, timesheets, leave*, toil*, remote work, approvals, notifications, app usage, audit, company settings, and other tenant records).
- Update login directory/routing to point company users to external tenant DB.
- Switch company mode to `external_active` only after successful, consistent cutover.
- Keep company on shared if any step fails; provide actionable, sanitized error state.

### 5. Operate, rotate, remove
- Normal requests route to external tenant DB for that company.
- Support credential rotation (re-test/save) and explicit disconnect/remove flow (behavior and data handling to be defined/confirmed during implementation, prioritizing safety).

## Auth and request behavior (D1/R1)
- Login: control directory lookup by normalized email → tenant DB auth → token includes routing context needed to resolve tenant DB (exact JWT shape finalized in implementation, preserving client compatibility).
- Extractor: load user from routed tenant DB; enforce company active/subscription/trial/license checks using **control-plane** records.
- Global email uniqueness maintained across tenants/platform for unambiguous routing.

## Planned API/UI surface (to be finalized in implementation)
Company Admin (self-service) endpoints/UI, authenticated and authorized appropriately:
- Get tenant DB status/config (masked only)
- Test connection
- Save/update encrypted config
- Provision schema
- Migrate & cut over (and status/progress/error reporting)
- Rotate/remove/disconnect

UI: add **Database (optional, advanced)** section in company workspace/settings (`company.html` / `electron/renderer.js`, using existing request bridge patterns) with clear states, warnings, and no credential echo after save.

Platform Owner support endpoints/actions may be added if needed (implementation decision).

## Background jobs and operations
- Retention/maintenance (e.g. app usage aggregation/expiry) must run across all relevant tenant stores (shared + active external companies) safely.
- Seed/demo bootstrap and company/member lifecycle must keep tenant data and control login directory consistent.

## Operational requirements
- **Env/config:** `DATABASE_URL` (control/shared), `TENANT_DB_ENCRYPTION_KEY` (S1), existing app config; update `.env.example`, `compose.yaml`, and runtime docs.
- **External Postgres:** Postgres only, reachable from API, with privileges/extensions required by schema (`pgcrypto`, `btree_gist`, etc.).
- **Pooling:** external tenant pools need bounds/eviction/lifecycle handling to avoid resource exhaustion and to handle rotated/revoked configs.

## Risks and edge cases
- Large refactor of single-pool assumptions across `src/main.rs` handlers and jobs.
- Cross-DB operations lack transactions: provisioning/migration/cutover/directory updates must be ordered, recoverable, and idempotent where feasible.
- Live cutover consistency and potential need for maintenance/lock or staged sync.
- Encryption key loss/rotation impacts stored configs.
- Global email uniqueness and directory sync correctness on all user mutations.
- Postgres-specific schema features constrain external DB compatibility.

## Validation
- **Automated:** crypto/masking, email normalization/routing, config validation; integration/script checks for shared vs external login (D1), routing/auth gating, provisioning empty external DB, migration/cutover, member lifecycle after cutover, retention across stores.
- **Manual/E2E:** signup remains shared; admin config/test/save/provision/migrate; verify core workflows on external DB; verify masked UI/no leaks; verify failures keep company on shared.
- **Build:** `cargo check`/tests and client smoke checks as applicable.

## Out of scope (this phase)
- MySQL/non-Postgres tenant DBs.
- Multi-region orchestration, auto-managed DB provisioning, or zero-downtime replication beyond defined cutover.
- Changing login UX to require company identifier.
- External secret managers/Vault for DB URL storage.

## Implementation notes / open checkpoints
- **Migration strategy (confirmed M1):** keep `migrations/` as tenant/shared schema applied to every tenant DB and the shared fallback; add separate control-only migration path `migrations_control/` run on the control DB only for control tables (tenant DB config, login directory, etc.). Tenant DBs get only operational schema. Backfill and `sqlx::migrate!`/provisioning wiring to be finalized in implementation.
- Finalize exact table/column names, status enum values, JWT claim additions, and API endpoint paths/contracts.
- Finalize cutover/disconnect semantics (including rollback and in-flight request handling) with explicit confirmation before irreversible behavior is implemented.
- Keep `README.md` and this doc in sync with implemented behavior.
