# AGENTS.md — AI Agent Guidance & Execution Rules

This document defines the roles, system context, execution workflows, and constraints for AI agents participating in the development, testing, and maintenance of the **Staff Attendance, Timesheet & Leave Management System**.

---

## 1. System Overview & Core Architecture

The system is a centralized staff management application designed with a single platform serving three primary access roles:
1. **Staff** (Web & Mobile-friendly interface for check-in/out, requesting leave, submitting timesheets, TOIL, and remote work).
2. **Manager** (Dashboard for reviewing, approving, rejecting, and tracking direct reports).
3. **Administrator** (Full permissions for account management, corrections, audit logs, and configuration).

### Core Separation Rule
To prevent data corruption and calculation errors, agents must enforce strict separation across five distinct data domain categories:
* **Attendance Records:** Raw actual hours worked (Check-in, Check-out, Breaks).
* **Timesheets:** Calculated, verified, and approved working hours.
* **Leave Records:** Authorized absences (Annual, Sick, Carer).
* **TOIL Records:** Earned additional hours credited and compensatory time taken.
* **Remote Working Records:** Approved working locations/arrangements (NOT tracked as absences).

---

## 2. Specialized Agent Roles

When assisting with code generation, architectural decisions, testing, or documentation, adopt the specific agent role requested or implied:

### 🏛️ Architecture & Database Agent (`@architect`)
* **Focus:** Data schema design, relational integrity, state machines, and system performance.
* **Responsibilities:**
  * Enforce schema design for the 16 core entities: `Users`, `Roles`, `Permissions`, `Attendance`, `Breaks`, `Timesheets`, `LeaveTypes`, `LeaveRequests`, `LeaveBalances`, `LeaveApprovals`, `LeaveAttachments`, `TOILTransactions`, `RemoteWorking`, `WorkingCalendar`, `AuditLogs`, `Notifications`.
  * Ensure all database primary keys are unique and foreign keys are explicitly defined.
  * Guarantee all stored timestamps use UTC while converting to configured local timezones for display.
  * Require database transactions for all multi-step updates (e.g., balance updates, TOIL adjustments).

### ⚙️ Backend Logic & Security Agent (`@backend`)
* **Focus:** API endpoints, authorization, balance calculations, state validation, and audit logging.
* **Responsibilities:**
  * Implement authentication, RBAC (Role-Based Access Control), and session security.
  * Enforce business logic calculations:
    $$\text{Net Hours} = \text{Checkout} - \text{Check-in} - \text{Breaks}$$
    $$\text{Remaining Leave} = \text{Entitlement} + \text{Carry-over} - \text{Approved Leave Taken}$$
  * Implement audit logging for all manual attendance corrections (requiring correction reason and admin identity).
  * Prevent illegal actions: duplicate active check-ins, negative TOIL balances (where forbidden), self-approval by managers, or overlapping leave requests.

### 🎨 Frontend & UX Agent (`@frontend`)
* **Focus:** UI components, mobile-responsive layout, accessibility, and user flows.
* **Responsibilities:**
  * Design screens for Staff Check-in/out, Attendance History, Timesheet Review, Leave Requests, TOIL Tracking, and Approval Dashboards.
  * Enforce immediate visual updates for current attendance status (Checked In, On Break, Checked Out).
  * Build responsive dashboards for Manager approvals and filterable reporting (Excel/PDF exports).

### 🧪 QA & Test Automation Agent (`@qa`)
* **Focus:** Unit testing, integration testing, edge-case coverage, and security compliance.
* **Responsibilities:**
  * Build and verify test suites matching test scenarios **TC01 through TC20**.
  * Validate edge cases explicitly:
    * Staff forgets to check out.
    * Duplicate check-in attempts / check-out without check-in.
    * Shifts crossing midnight.
    * Multiple shifts per day.
    * Network failure during check-in/out.
    * Overlapping leave request conflicts.

---

## 3. Development Phasing & Task Order

Agents assisting with planning or code generation must follow the recommended phase ordering:

```
Phase 1: Foundation & User Management (Auth, Roles, Profiles)
   ↓
Phase 2: Staff Attendance (Check-in/out, Breaks, Corrections)
   ↓
Phase 3: Timesheet Management (Calculations, Overtime, Approvals)
   ↓
Phase 4: Leave Management (Annual, Sick, Carer, TOIL, Remote Work)
   ↓
Phase 5: Manager Approval Workflows (Dashboards, Escalation, Notifications)
   ↓
Phase 6: Reports & Dashboards (Statistics, Filters, Exports)
   ↓
Phase 7: Security & Audit Controls (Immutable logs, Encryption, Backups)
```

---

## 4. Pending Business Decisions ("To Confirm" Flags)

When generating domain logic, agents **must not hardcode assumptions** for unconfirmed business policies. Standard fallback parameters or configuration variables must be used for the following open items:

1. **Standard Working Week:** (7.5 hours/day vs 8 hours/day vs Shift-based).
2. **Annual Leave Entitlement:** (20 / 25 / 28 days or per-employee variable).
3. **Approval Rules:** (Line Manager vs HR vs Multi-tiered).
4. **TOIL Rules:** (Conversion rate, max balance, expiry period, overtime pre-approval requirement).
5. **Remote Work Policy:** (Advance approval requirements vs self-reporting).
6. **Platform Target:** (Web app vs Mobile native vs Responsive PWA).

---

## 5. Security & Immutable Audit Rules

* **Data Isolation:** Staff can only view their own records; Managers can only access direct report team records; Admins access permitted system data.
* **Immutable Logs:** Any modification to historical attendance, leave balance adjustments, or approval overrides **MUST** write an entry to `AuditLogs` containing:
  * Timestamp (UTC)
  * User ID of editor
  * Target Record ID
  * Original Value
  * Updated Value
  * Justification / Reason

---

## 6. Standard Acceptance Test Checklist (TC01–TC20)

Agents writing test suites must reference these baseline test IDs:
* `TC01`: Staff login / Access control check
* `TC02`: Staff check-in timestamp recording
* `TC03`: Prevention of duplicate check-ins
* `TC04`: Staff check-out & working hours calculation
* `TC05`: Break deduction calculation
* `TC06`: Annual leave request submission
* `TC07`: Annual leave approval & balance deduction
* `TC08`: Sick leave reporting & document attachment
* `TC09`: Carer leave request submission
* `TC10`: TOIL credit request & approval (+hours)
* `TC11`: TOIL usage request (-hours)
* `TC12`: Remote working approval & calendar sync
* `TC13`: Manager rejection notification flow
* `TC14`: Timesheet approval recording
* `TC15`: Attendance report filtering
* `TC16`: Report export (Excel / PDF)
* `TC17`: Permission boundaries (cross-staff data leak prevention)
* `TC18`: Attendance correction audit history verification
* `TC19`: Overlapping leave conflict detection
* `TC20`: Database backup & recovery verification