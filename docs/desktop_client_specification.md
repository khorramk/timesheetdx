# .NET Desktop Client Specification

> **Project:** Staff Attendance, Timesheet & Leave Management System  
> **Framework:** .NET 10 / .NET MAUI (Windows and Android)  
> **Pattern:** MVVM (Model-View-ViewModel) using `CommunityToolkit.Mvvm`  
> **HTTP Client:** `HttpClient` + `Refit` for type-safe API calls  
> **Local Database:** SQLite via Entity Framework Core (for offline buffering & caching)  

---

## 1. Client Architecture & Layering

The application follows a clean MVVM architecture split into logical layers:

```
┌─────────────────────────────────────────────────────────┐
│                   MAUI UI Layer                         │
│   (Pages, XAML Controls, Converters, Custom Themes)     │
└───────────────────────────┬─────────────────────────────┘
                            │ Data Binding / Commands
┌───────────────────────────▼─────────────────────────────┐
│                   ViewModel Layer                       │
│  (CommunityToolkit.Mvvm, ObservableProperties, Commands)│
└───────────────────────────┬─────────────────────────────┘
                            │ Service Injections
┌───────────────────────────▼─────────────────────────────┐
│                    Services Layer                       │
│  (AuthService, AttendanceService, SyncManager, Storage) │
└─────────────┬─────────────────────────────┬─────────────┘
              │ Direct HTTP Calls           │ Local SQLite
┌─────────────▼─────────────┐ ┌─────────────▼─────────────┐
│     Remote Rust API       │ │    Local SQLite DB      │
│  (Axum + PostgreSQL VPS)  │ │ (Offline Queue & Cache) │
└───────────────────────────┘ └───────────────────────────┘
```

---

## 2. UI Modules & Dashboard Layout

### 2.1 Navigation & Main Window Structure
* **Sidebar Navigation:**
  * **Dashboard:** Quick check-in/out, active break status, daily timer, notification badges.
  * **Timesheets:** Weekly grid view, total gross/net hours breakdown, submit-for-approval actions.
  * **Leave & TOIL:** Request leave form, attachment uploader, balance meters, TOIL balance summary.
  * **Team Approvals (Managers Only):** Review pending timesheets and leave requests.
  * **Settings:** API connection options, system tray preferences, notification alerts.

### 2.2 Core Views & Components

#### **A. Daily Punch & Break Timer View**
* Large visual toggle button: `Check In` / `Check Out`.
* Secondary toggle: `Start Break` / `End Break`.
* Live elapsed shift counter (timer ticks locally without triggering continuous API traffic).
* Real-time network status indicator (`Online` / `Offline - Changes Buffered`).

#### **B. Enterprise Timesheet Data Grid**
* Uses MAUI `Grid` and `CollectionView` layouts with custom template cells.
* Weekly overview with inline editing for notes/corrections.
* Color-coded status tags: `Draft` (Gray), `Pending` (Yellow), `Approved` (Green), `Rejected` (Red).
* Export to Excel (`EPPlus`) / PDF (`QuestPDF`) buttons.

#### **C. System Tray Integration**
* Minimizes to Windows Notification Area (System Tray) on window close (`X`).
* Context menu options on tray icon:
  * `Quick Check-In`
  * `Quick Check-Out`
  * `Open Dashboard`
  * `Exit`

---

## 3. Offline Mode & Local Synchronization

To handle network outages or API latency, the client implements a **Local-First Sync Manager**:

### 3.1 Offline Event Queueing
1. When an employee clicks `Check In` or `Check Out` without internet connectivity:
   * The event is immediately saved to the local SQLite `OfflineEventQueue` table with a `PendingSync` flag and local UTC timestamp.
   * UI updates state immediately to present a seamless experience.
2. The `SyncManager` background service polls network status every 30 seconds.
3. Upon reconnection, queued check-ins/outs are replayed sequentially to `POST /v1/attendance/check-in` on the Rust backend.

### 3.2 Offline SQLite Schema
* `LocalUser`: Caches user profiles, roles, and permissions.
* `LocalAttendance`: Stores recent punch records for offline history display.
* `OfflineQueue`: Queue table holding `Endpoint`, `PayloadJson`, `CreatedAtUtc`, and `RetryCount`.

---

## 4. API Integration & Authentication Handling

### 4.1 Refit API Interface Definition (`ITimesheetApi.cs`)

```csharp
using Refit;
using System.Threading.Tasks;

public interface ITimesheetApi
{
    [Post("/auth/login")]
    Task<ApiResponse<LoginResponseDto>> LoginAsync([Body] LoginRequestDto request);

    [Get("/attendance/active")]
    Task<ApiResponse<ActiveCheckinDto>> GetActiveCheckinAsync([Header("Authorization")] string bearerToken);

    [Post("/attendance/check-in")]
    Task<ApiResponse<CheckinResponseDto>> CheckInAsync([Header("Authorization")] string bearerToken, [Body] CheckinRequestDto request);

    [Post("/attendance/check-out")]
    Task<ApiResponse<CheckoutResponseDto>> CheckOutAsync([Header("Authorization")] string bearerToken);
}
```

### 4.2 Secure Token Storage
* JWT tokens are **never** stored in plain text configuration files.
* Tokens are encrypted using Windows **DPAPI (Data Protection API)** via `System.Security.Cryptography.ProtectedData` before saving to local app data storage.

---

## 5. Project Dependencies & Nuget Packages

```xml
<ItemGroup>
  <!-- MVVM Toolkit -->
  <PackageReference Include="CommunityToolkit.Mvvm" Version="8.2.2" />
  
  <!-- HTTP & API Client -->
  <PackageReference Include="Refit" Version="7.0.0" />
  <PackageReference Include="Refit.HttpClientFactory" Version="7.0.0" />
  
  <!-- SQLite & EF Core for Local Cache -->
  <PackageReference Include="Microsoft.EntityFrameworkCore.Sqlite" Version="8.0.0" />
  
  <!-- UI Components & Icons -->
  <PackageReference Include="MahApps.Metro" Version="2.4.10" />
  <PackageReference Include="MaterialDesignThemes" Version="4.9.0" />
  
  <!-- PDF & Excel Exporting -->
  <PackageReference Include="QuestPDF" Version="2023.12.0" />
  <PackageReference Include="EPPlus" Version="7.0.0" />
</ItemGroup>
```
