# Daylight

Daylight is a multi-tenant staff workspace with a Rust/Axum/PostgreSQL API and a Windows-only Electron client. The Electron client loads the HTML mock demos as its renderer, preserving their visual design while connecting sign-in, company onboarding, staff workflows, billing, and app-usage controls to the API.

## Local development

1. Copy `.env.example` to `.env` and set local secrets and, when billing is enabled, Stripe keys and a recurring per-seat Price ID.
2. Start the API and database from the repository root:

   ```powershell
   docker compose up --build
   ```

3. In a second terminal, install the Windows client dependencies and launch the app:

   ```powershell
   npm install
   npm run start
   ```

4. Create a company from the sign-in screen, or use one of the local demo accounts below.

To build the Windows installer:

```powershell
npm run build:win
```

Set `DAYLIGHT_API_URL` to point the client at another API host. Do not run Android builds; the retired MAUI project has only the Windows target configured.

## Local demo accounts

All accounts use `DemoPass123!` in a local development environment:

| Role | Email |
| --- | --- |
| Staff | `jordan.davis@daylight.example` |
| Manager | `alex.morgan@daylight.example` |
| Company Admin | `admin@daylight.example` |
| Platform Owner | `owner@daylight.example` |

Set `PLATFORM_OWNER_EMAIL` and `PLATFORM_OWNER_PASSWORD` before starting the API to choose the seeded Platform Owner credentials. `DEMO_PASSWORD` sets the Staff, Manager, and Company Admin demo password.

## Product behavior

- A company self-registers with a 14-day trial, then uses a per-seat Stripe subscription or activates a license issued by the Platform Owner. Stripe Checkout opens in the system browser; the Rust server creates sessions and validates signed webhooks. Stripe must support the country of the platform billing entity.
- Tenant roles are Platform Owner, Company Admin, Manager, and Staff. Staff accounts belong to one company. Company data and approvals are scoped to the active tenant.
- Optional app-usage reporting records the foreground app and process name only while the opted-in employee is on shift and not on a break. Window titles are not stored. The tray indicator shows when tracking is active. These records do not alter official attendance or timesheets.
- Detailed app-usage events are aggregated and deleted after 90 days. Daily app aggregates remain in `app_usage_daily`.
- Closing the Electron window hides it to the Windows tray. The per-user Electron agent starts at Windows sign-in and collects only after staff opt in and are on shift.

## API and data

The API is available at `http://localhost:8000`. Existing routes cover attendance, breaks, timesheets, leave, TOIL, remote work, approvals, reports, notifications, profile, and audit history. Tenant and onboarding additions include:

- `POST /v1/companies/signup`, `GET/POST /v1/company/members`, `GET /v1/company/summary`
- `GET /v1/platform/companies`, `POST /v1/licenses/issue`, `POST /v1/licenses/redeem`
- `POST /v1/billing/checkout`, `POST /v1/billing/stripe-webhook`
- `GET /v1/app-usage/state`, `POST /v1/app-usage/consent`, `POST /v1/app-usage/events`, `GET /v1/app-usage`

The HTML files remain directly openable for visual reference. In the Electron client, they use the secure preload bridge to make authenticated API calls.

## Configuration and deployment notes

Compose environment variables are listed in `.env.example`. Defaults are for local development only. Stripe uses `STRIPE_SECRET_KEY`, `STRIPE_WEBHOOK_SECRET`, and `STRIPE_PRICE_ID`. Configure the webhook endpoint as `POST /v1/billing/stripe-webhook` and subscribe it to Checkout completion and subscription lifecycle events.

The MAUI files are retained temporarily as migration history. Do not use Android, demo passwords, default Compose secrets, or permissive development CORS in a production deployment. The current app-usage agent and Electron signing/auto-update are Windows-client features; production rollout still needs signed installer distribution and organization-specific privacy/legal review.
# Docker HTTPS for the API

The Compose stack exposes the API through Nginx on ports 80 and 443. The API container is only reachable on the Docker network. Nginx proxies all paths to the API and redirects HTTP traffic to HTTPS, apart from the ACME challenge path used for certificate renewal.

Set `DOMAIN` in `.env` to a DNS name that points to this server, and make sure inbound TCP ports 80 and 443 are open. Obtain the initial Let's Encrypt certificate before starting Nginx:

```sh
docker compose run --rm --entrypoint certbot -p 80:80 certbot certonly \
  --standalone --email you@example.com --agree-tos --no-eff-email \
  -d "$DOMAIN"
docker compose up -d
```

The Certbot container checks for renewal twice daily. Nginx reloads its configuration every 12 hours so renewed certificates are picked up. Keep the `letsencrypt` and `certbot_www` Docker volumes when updating the stack.
