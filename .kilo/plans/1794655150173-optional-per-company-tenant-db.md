# Optional per-company isolated tenant Postgres DB (plan)

## Decisions (confirmed)
- **A/A1:** When a company opts in, **all company operational/tenant data and that company’s user accounts/credentials/roles** live in the company’s external Postgres DB; if not configured, company uses shared fallback DB (current behavior). Control DB keeps platform/company registry, subscription/license/billing, tenant DB connection config, and login-routing/index data. Platform-level operations stay in control DB.
- **R1:** Keep company/platform auth registration in control context via a **global login directory** (email → company/tenant target) for routing; actual tenant user records/auth data live in tenant DB when isolated.
- **D1:** Login remains single email+password UX/API (`POST /v1/auth/login`, `login.html`, `electron/renderer.js:23-40`) — control DB resolves tenant by normalized email, then authenticates against routed DB.
- **C1:** Optional external DB is configured **post-signup** by Company Admin (self-service) from company workspace/settings; signup stays on shared/control path. Provide test/save/provision/migrate/cutover/remove flows.
- **S1:** Store tenant DB URL **encrypted at rest** in control DB (app-managed key, e.g. env `TENANT_DB_ENCRYPTION_KEY`), decrypt only in memory for pool creation; never return full URL after save (masked status/host hint only). Support test/rotate/remove.
- **E1:** External tenant DBs are **Postgres only** (reuse existing schema/migration patterns). MySQL out of scope for this phase.
- **Docs-first (requested):** Before implementation changes, create a design/operations Markdown doc in `docs/` (recommended: `docs/optional-tenant-database.md`) describing this feature; implementation must follow it and update it if behavior changes. Final doc name/scope to confirm (see Open questions).

## Current state (codebase facts)
- Single Postgres pool/state: `AppState { db: PgPool, jwt_secret }` (`src/main.rs:23-27`), `DATABASE_URL` connect + `sqlx::migrate!("./migrations")` + `seed` on that pool, single retention job, router state (`src/main.rs:1612-1697`).
- Auth extractor loads user from `state.db` and enforces subscription/trial gate per request (`src/main.rs:123-172`); login queries `users` in `state.db` (`src/main.rs:179-206`); JWT claims are `sub,email,role,exp` only (`src/main.rs:29-35`).
- Tenant/operational schema: `migrations/0001_core.sql` (roles/permissions/users, attendance/breaks/timesheets, leave*, toil*, remote_working, notifications, audit_logs, settings, seeds) + `migrations/0002_tenants_billing_usage.sql` (companies, `company_id` tenancy columns/indexes, company_settings, subscriptions, stripe_events, company_licenses, app_tracking_consents, app_usage_*). Almost all handlers in `src/main.rs` run against `s.db` and scope by `u.company_id`/`u.id`.
- UI: company admin workspace in `company.html` driven by `electron/renderer.js` (signup/login/session/company summary/members/billing/license/app-usage flows); Electron main proxies API at `electron/main.cjs` (`DAYLIGHT_API_URL`).

## Target architecture
1. **Control DB (always, = existing `DATABASE_URL`)**: platform/registry tables — `companies`, `subscriptions`, `stripe_events`, `company_licenses`, platform-level audit/events as needed, **tenant DB config** (encrypted URL, engine=`postgres`, status, last test/provision/migration metadata, masked display fields), and **login directory** (`email_normalized` unique/global or with tenant mapping) → company/tenant routing. PlatformOwner identity/auth remains control-scoped.
2. **Tenant data store (per company)**: either **shared fallback DB** (control DB / current shared tenant tables for non-opted companies) or **company’s external Postgres** containing that company’s tenant schema + data (roles/users/auth credentials for company users, operational tables). Use same logical schema/migrations as current tenant data.
3. **Routing**: resolve `TenantDb` (pool/connection target) per request from authenticated context (company_id/tenant id in JWT or looked up) or, for login, from control login directory by email. Handlers must execute against the resolved tenant DB, never assuming a single global pool for tenant data.

## Implementation steps (ordered, actionable)

### 1) Control-plane schema & migrations (control DB)
- Add migration (e.g. `migrations/0003_control_tenant_db.sql`, control-only concerns): tenant DB config table keyed by `company_id` with encrypted connection material, engine enum/check (`postgres`), mode/status (`shared`|`external_pending`|`external_active`|`error`), masked host/db metadata, timestamps, last_error/test/provision/migration fields; and login directory table (normalized email unique, `company_id`, user_id/tenant locator, is_platform_owner flag as needed) with indexes.
- Define strategy for **separating control vs tenant schema**: either (a) keep existing migrations as “tenant schema” applied to every tenant DB (and control DB for shared fallback) while control-only tables live in a control-only migration path, or (b) introduce explicit control/tenant migration sets. Choose and implement one consistent mechanism so `sqlx::migrate!`/provisioning runs the correct set per DB type. Document behavior for existing installs (backfill login directory from current users, default all companies to shared).
- Ensure PlatformOwner rows remain resolvable via control routing; backfill directory for existing demo/seeded users.

### 2) Secret/config plumbing (S1)
- Add required config/env for encryption key (e.g. `TENANT_DB_ENCRYPTION_KEY`) and safe startup validation/error messaging; update `.env.example`, `compose.yaml`, `Dockerfile`/runtime docs, `README.md`.
- Implement encrypt/decrypt helpers (authenticated encryption) and masking utility (never log or return full URL). Add unit tests for round-trip, tamper/failure handling, and masking.

### 3) App state, pool management, and DB routing
- Refactor `AppState` (`src/main.rs:23-27`) to hold control pool, tenant pool resolver/cache (e.g. map company/tenant → `PgPool` for external DBs, bounded/TTL/eviction as appropriate), and encryption/config handles. Keep shared-fallback resolution path.
- Provide helpers: `control_db()`, `tenant_db_for_company(...)`, `tenant_db_for_user/request(...)`; ensure handlers/jobs/seed use the correct DB. Add connection/test routine that validates a provided Postgres URL (connect + basic query) without persisting secrets in logs/responses.
- Update startup (`main`) to init control pool, run control migrations/backfill, build resolver, and adjust retention/maintenance jobs to iterate all relevant tenant stores (shared + active external companies) safely.

### 4) Auth and login routing (D1, R1)
- Extend auth model/JWT (`Claims`, `User`, extractor `src/main.rs:29-172`, `login` `179-206`, `me` `207-211`) to carry tenant routing context needed to resolve the correct DB per request (e.g. company_id/tenant target) while preserving existing client fields/behavior.
- Rework login: normalize email, lookup in control login directory → resolve tenant DB (or shared/control as applicable), fetch/verify user and role from that tenant DB, enforce active/subscription gates with control-plane company/billing state as appropriate, issue token with routing claims. Keep response shape compatible with renderer (`access_token`, `user{...}`).
- Ensure extractor loads user from routed tenant DB and continues to enforce company subscription/trial/active checks using control-plane records (`companies`/`subscriptions`/`company_licenses`) without requiring those tables to exist in tenant DBs.

### 5) Tenant DB provisioning, migration, and cutover flows (C1)
- Implement Company Admin (and optionally Platform Owner) API endpoints to: get current DB config/status (masked), test connection, save/update encrypted config, provision schema/migrations on target external DB, run/track data migration & cutover from shared to external (and define/implement rollback or disable path back to shared), and remove/disconnect config. Reuse/adapt tenant schema migrations (`0001_core.sql`, `0002_tenants_billing_usage.sql` tenant parts) for provisioning external DBs.
- Data migration must copy/move all tenant-scoped records for the company (users/roles/permissions links as needed, attendance/breaks, timesheets, leave, toil, remote work, notifications, app usage, audit, company_settings, etc.) preserving IDs/relationships and integrity; update login directory/routing to point to the new tenant DB atomically/safely; handle in-flight requests and idempotency/retry where practical.
- Define failure modes: bad URL/credentials, unreachable DB, missing extensions/permissions, partial migration, schema version mismatch — surface actionable errors, keep company on shared until cutover completes successfully.

### 6) Update business handlers and background jobs for multi-DB routing
- Audit and refactor all tenant-data handlers in `src/main.rs` (attendance, breaks, timesheets, leave, toil, remote working, approvals, reports, notifications, profile, app usage/consent/events, audit logs, company members/summary where member/user data moves, etc.) to operate on the resolved tenant DB; keep platform/billing/license/stripe/platform-company endpoints on control DB as appropriate.
- Ensure `company_signup` (`src/main.rs` ~signup section), member add/list, role/seed defaults, and user create/update flows write to the correct tenant DB **and** maintain control login directory consistency (email uniqueness globally, renames/deletes/deactivation). Update `seed`/demo bootstrap to work with control+shared layout.
- Update `aggregate_and_expire_usage`/retention and any scheduled maintenance to run per tenant store (including external) or be redesigned accordingly.

### 7) UI/API integration (company self-service)
- Extend `electron/preload.cjs` exposure if needed (or use existing `request`) and update `electron/renderer.js` + `company.html` (and any related settings/admin pages) to add a **Database (optional, advanced)** section: show current mode/status (shared/external), masked connection info, form to enter Postgres URL, buttons for Test/Save/Provision & Migrate/Cutover/Remove with clear progress/error states and warnings (credentials not shown after save).
- Preserve existing flows: signup → shared path, login UX unchanged (D1), billing/license/team management continue to work for both shared and external companies.

### 8) Documentation & configuration
- Update `README.md`, `.env.example`, `compose.yaml` notes for new env vars (encryption key), external Postgres requirements (e.g. extensions like `pgcrypto`/`btree_gist` as used by schema), operational guidance, and security caveats. Clarify that only Postgres is supported for tenant DBs in this phase.

## Data/consistency rules to enforce
- Global email uniqueness across all tenants/platform (enforced/maintained via control login directory and tenant write paths) to keep D1 routing unambiguous.
- Company subscription/trial/licensing remains source-of-truth in control DB; access gating must work regardless of tenant DB location.
- Never expose decrypted DB URLs or secrets in API responses, logs, or UI; mask persisted display values.
- Cross-DB transactions are not possible — design provisioning/cutover/directory updates to be ordered, recoverable, and idempotent where feasible.

## Risks / edge cases
- **Complexity:** splitting control vs tenant data in a currently single-pool, ~1700-line `main.rs` with many direct `s.db` calls — high refactor risk; prefer introducing clear routing abstractions and incremental handler migration.
- **Postgres-specific features:** existing schema uses `gen_random_uuid()/pgcrypto`, `btree_gist`, exclusion constraints, `daterange`, PL/pgSQL triggers — external tenant Postgres must allow required extensions/privileges.
- **Cutover consistency:** moving live tenant data and switching login directory without downtime/data loss is non-trivial; plan for maintenance/lock or staged sync and explicit operator feedback.
- **Pool lifecycle:** per-company pools need limits/eviction to avoid resource exhaustion; handle revoked/rotated URLs.
- **Encryption key management:** losing/rotating `TENANT_DB_ENCRYPTION_KEY` without re-encryption flow breaks access to stored configs.
- **PlatformOwner/demo seed:** must remain functional under split architecture.

## Validation plan
- **Automated:** unit tests for crypto/masking, email normalization/directory mapping, tenant routing resolution, and config validation; integration tests (or scripted checks) for: login on shared vs external tenant (D1), request routing/auth gating, provisioning an empty external Postgres, migration/cutover of a seeded company, member create/login after cutover, retention job across stores.
- **Manual/E2E (Electron + API):** fresh signup stays shared; configure/test/save external DB as Company Admin; provision+migrate and verify all key workflows (attendance, timesheets, leave/toil/remote, approvals, reports, notifications, app usage) against external DB; verify masked UI and no secret leakage; verify failure cases (bad URL, unreachable DB) keep company usable on shared.
- **Build checks:** `cargo check`/tests for API, and app/client smoke run as applicable in this repo.

## Out of scope (this phase)
- MySQL (or non-Postgres) tenant DBs (E2 deferred).
- Multi-region DB orchestration, automatic managed provisioning of databases, or zero-downtime live replication beyond the defined cutover flow.
- Changing login UX to require company identifier (D2 not chosen) except internal routing behavior.
- Storing tenant DB URLs in external secret managers (S3 not chosen) unless later requested.
