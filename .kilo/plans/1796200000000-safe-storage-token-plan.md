# Plan: Harden token storage with Electron safeStorage

## Goal
Standardize and harden encrypted session-token storage in the Daylight Windows Electron client using Electron's built-in `safeStorage` (Windows DPAPI), keeping tokens in the main process and out of the renderer.

## Current state
- `electron/main.cjs` already uses `safeStorage` async methods (`isAsyncEncryptionAvailable`, `encryptStringAsync`, `decryptStringAsync`) to read/write `session.bin` in `userData`.
- `userData` and `cache` are redirected to `%LOCALAPPDATA%\Daylight` to avoid OneDrive file-lock permission errors.
- Token lives only in main-process memory + encrypted file; renderer accesses API via narrow IPC (`preload.cjs` contextBridge).
- Electron `^45.3.1`; async methods preferred (sync deprecated for removal in Electron 46).

## Decisions
1. Keep `safeStorage` (built-in, zero native dependencies). Do NOT switch to `@napi-rs/keyring` unless Credential Manager cross-uninstall persistence is required.
2. Keep token storage in main process only; never expose `getToken()` or raw token to renderer via `contextBridge`.
3. Keep async `safeStorage` methods; do not use deprecated synchronous variants.
4. Store token file at `%LOCALAPPDATA%\Daylight\session.bin` (userData redirect already in place).
5. Fail closed: if encryption unavailable or read/write fails, treat as no token and surface a clear console error (no silent swallow).

## Tasks
1. Extract token read/write/clear into a dedicated module `electron/tokenStore.cjs` using `safeStorage` async methods.
2. Move `tokenPath`, `readToken`, `saveToken`, `clearToken` into the module; export async functions.
3. Ensure `app.setPath('userData', ...)` and `app.setPath('cache', ...)` run before any tokenStore call (before `app.whenReady`).
4. Add explicit error handling/logging in tokenStore (no empty catch blocks swallowing errors).
5. Add a `safeStorage` availability check at startup; if unavailable, log error and disable persistent sessions (token = null, login still works but won't survive restart).
6. Update `main.cjs` to import and call tokenStore functions; remove inline token functions.
7. Preserve existing IPC handlers (`daylight:login`, `daylight:signout`, `daylight:session`) calling tokenStore.
8. Migration note: existing `session.bin` encrypted under the same Windows user remains valid after userData redirect; if encryption key becomes unavailable (different Windows account), treat as no token.

## Failure modes
- `safeStorage` unavailable (no Windows user-profile encryption): tokenStore throws on save; login still returns token from API but won't persist across restarts. Log error, continue without persistence.
- `session.bin` corrupt/unreadable (different machine/user): decrypt throws; `readToken` returns null; user redirected to login.
- OneDrive lock on `%LOCALAPPDATA%`: unlikely (not synced); redirect already avoids the main OneDrive path.

## Validation
- Launch app, log in with demo credentials → token stored encrypted; restart app → session persists (no relogin).
- Sign out → `session.bin` deleted / token cleared; relaunch → login screen shown.
- Console shows no silent token-persistence errors; `safeStorage` errors are logged with context.
- Build: `npm run build:win` succeeds; packaged exe retains token persistence.

## Open questions
- None blocking. If the user wants token to survive app uninstall (Credential Manager), switch to `@napi-rs/keyring` instead (native addon, rebuild required).
