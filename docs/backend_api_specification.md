# Backend API Specification

> **Project:** Staff Attendance, Timesheet & Leave Management System  
> **Framework:** Rust (`Axum` + `Tokio`)  
> **Database:** PostgreSQL (`SQLx`)  
> **Base URL:** `https://api.timesheet.internal/v1`  
> **Auth Scheme:** `Bearer <JWT>` (HTTP Authorization Header)  

---

## 1. Global Standards & Error Handling

### 1.1 Response Envelope & Error Format
All API responses return JSON. Errors follow a standard envelope:

```json
{
  "success": false,
  "error": {
    "code": "ACTIVE_CHECKIN_EXISTS",
    "message": "User already has an active check-in session.",
    "details": null
  }
}
```

### 1.2 Standard HTTP Status Codes
- `200 OK`: Request succeeded.
- `201 Created`: Resource successfully created.
- `400 Bad Request`: Validation failure or bad request payload.
- `401 Unauthorized`: Missing or invalid JWT.
- `403 Forbidden`: Authenticated user lacks permission (RBAC failure).
- `404 Not Found`: Resource does not exist.
- `409 Conflict`: Business rule violation (e.g., active check-in exists).
- `500 Internal Error`: Server/Database error.

---

## 2. Authentication & Authorization Module (`/auth`)

### 2.1 Employee Login
- **Endpoint:** `POST /auth/login`
- **Auth Required:** No
- **Request Payload:**
  ```json
  {
    "email": "employee@company.com",
    "password": "SecurePassword123!"
  }
  ```
- **Response `200 OK`:**
  ```json
  {
    "success": true,
    "data": {
      "access_token": "eyJhbGciOiJIUzI1Ni...",
      "token_type": "Bearer",
      "expires_in": 86400,
      "user": {
        "id": "e4a7b520-2b1a-4d2c-8822-6b9ef2829202",
        "email": "employee@company.com",
        "full_name": "Jane Doe",
        "role": "Staff"
      }
    }
  }
  ```

---

## 3. Staff Attendance & Breaks Module (`/attendance`)

### 3.1 Perform Check-In
- **Endpoint:** `POST /attendance/check-in`
- **Auth Required:** Yes (`Staff` or above)
- **Request Payload:**
  ```json
  {
    "notes": "Working from office desk"
  }
  ```
- **Response `201 Created`:**
  ```json
  {
    "success": true,
    "data": {
      "attendance_id": "9b1deb4d-3b7d-41b9-ac5d-35d259ce34f2",
      "check_in": "2026-11-10T08:00:00Z",
      "status": "Active"
    }
  }
  ```

### 3.2 Perform Check-Out
- **Endpoint:** `POST /attendance/check-out`
- **Auth Required:** Yes
- **Request Payload:** (Empty body or optional summary notes)
- **Response `200 OK`:**
  ```json
  {
    "success": true,
    "data": {
      "attendance_id": "9b1deb4d-3b7d-41b9-ac5d-35d259ce34f2",
      "check_in": "2026-11-10T08:00:00Z",
      "check_out": "2026-11-10T17:00:00Z",
      "total_gross_hours": 9.0
    }
  }
  ```

### 3.3 Get Current Active Check-In Status
- **Endpoint:** `GET /attendance/active`
- **Auth Required:** Yes
- **Response `200 OK`:**
  ```json
  {
    "success": true,
    "data": {
      "has_active_checkin": true,
      "attendance": {
        "id": "9b1deb4d-3b7d-41b9-ac5d-35d259ce34f2",
        "check_in": "2026-11-10T08:00:00Z",
        "current_break": null
      }
    }
  }
  ```

### 3.4 Start / End Break
- **Endpoint:** `POST /attendance/breaks/start`
- **Auth Required:** Yes
- **Response `201 Created`:** Returns active break ID and timestamp.
- **Endpoint:** `POST /attendance/breaks/end`
- **Auth Required:** Yes
- **Response `200 OK`:** Returns updated break duration.

---

## 4. Timesheet Module (`/timesheets`)

### 4.1 Get User Timesheets
- **Endpoint:** `GET /timesheets?start_date=2026-11-01&end_date=2026-11-15`
- **Auth Required:** Yes
- **Response `200 OK`:** Array of daily attendance records aggregated into total net, gross, and break hours.

### 4.2 Submit Timesheet for Approval
- **Endpoint:** `POST /timesheets/{id}/submit`
- **Auth Required:** Yes
- **Response `200 OK`:** Changes timesheet status to `Pending`.

### 4.3 Approve / Reject Timesheet (Manager Only)
- **Endpoint:** `POST /timesheets/{id}/decision`
- **Auth Required:** Yes (`Manager` or `Administrator`)
- **Request Payload:**
  ```json
  {
    "status": "Approved", // or "Rejected"
    "comments": "All hours verified against project logs."
  }
  ```

---

## 5. Leave Management Module (`/leave`)

### 5.1 Get User Leave Balances
- **Endpoint:** `GET /leave/balances?year=2026`
- **Auth Required:** Yes
- **Response `200 OK`:** Returns annual entitlements, carry-overs, and remaining balances per leave type.

### 5.2 Submit Leave Request
- **Endpoint:** `POST /leave/requests`
- **Auth Required:** Yes
- **Request Payload:**
  ```json
  {
    "leave_type_id": 1,
    "start_date": "2026-12-01",
    "end_date": "2026-12-05",
    "is_half_day": false,
    "total_days": 5.0,
    "reason": "Family vacation"
  }
  ```

### 5.3 Upload Leave Attachment (e.g., Doctor Certificate)
- **Endpoint:** `POST /leave/requests/{id}/attachments`
- **Auth Required:** Yes
- **Content Type:** `multipart/form-data`
- **Response `201 Created`:** Returns Cloudflare R2 file storage reference path.

---

## 6. System Audit & Reporting Module (`/admin`)

### 6.1 Query Audit Logs (Admin Only)
- **Endpoint:** `GET /admin/audit-logs?entity_name=attendance&limit=50`
- **Auth Required:** Yes (`Administrator`)
- **Response `200 OK`:** Returns paginated JSON list of entity change diffs (`old_values` vs `new_values`).