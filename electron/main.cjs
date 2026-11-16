const { app, BrowserWindow, Tray, Menu, ipcMain, Notification, shell, safeStorage, nativeImage } = require('electron');
const path = require('node:path');
const fs = require('node:fs');
const { execFile } = require('node:child_process');
const { promisify } = require('node:util');
const execFileAsync = promisify(execFile);

const API = process.env.DAYLIGHT_API_URL || 'http://localhost:8000';
const tokenPath = () => path.join(app.getPath('userData'), 'session.bin');
let token = null;
let windowRef;
let tray;
let quitting = false;
let usageTimer;
let currentUsage = null;

async function readToken() {
  try {
    if (await safeStorage.isAsyncEncryptionAvailable() && fs.existsSync(tokenPath())) {
      const decrypted = await safeStorage.decryptStringAsync(fs.readFileSync(tokenPath()));
      token = decrypted.result;
      if (decrypted.shouldReEncrypt) await saveToken(token);
    }
  } catch { token = null; }
}

async function saveToken(value) {
  token = value || null;
  try {
    if (!token) { fs.rmSync(tokenPath(), { force: true }); return; }
    if (await safeStorage.isAsyncEncryptionAvailable()) fs.writeFileSync(tokenPath(), await safeStorage.encryptStringAsync(token));
  } catch (error) { console.error('Could not persist the encrypted session:', error.message); }
}

async function api(pathname, method = 'GET', body) {
  const response = await fetch(new URL(pathname, API), {
    method,
    headers: { 'content-type': 'application/json', ...(token ? { authorization: `Bearer ${token}` } : {}) },
    ...(body === undefined ? {} : { body: JSON.stringify(body) })
  });
  const result = await response.json().catch(() => ({}));
  if (!response.ok || result.success === false) throw new Error(result.error?.message || `Request failed (${response.status}) for ${method} ${pathname}`);
  return result.data;
}

function createWindow() {
  windowRef = new BrowserWindow({
    width: 1440, height: 960, minWidth: 980, minHeight: 680,
    backgroundColor: '#f6f7f4', show: false,
    webPreferences: { preload: path.join(__dirname, 'preload.cjs'), contextIsolation: true, nodeIntegration: false, sandbox: true }
  });
  windowRef.loadFile(path.join(__dirname, '..', token ? 'index.html' : 'login.html'));
  windowRef.once('ready-to-show', () => windowRef.show());
  windowRef.webContents.setWindowOpenHandler(({ url }) => {
    if (url.startsWith('https://')) shell.openExternal(url);
    return { action: 'deny' };
  });
  windowRef.on('close', event => {
    if (!quitting) { event.preventDefault(); windowRef.hide(); }
  });
}

function createTray() {
  const icon = nativeImage.createFromDataURL('data:image/svg+xml;charset=utf-8,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 32 32"><rect width="32" height="32" rx="10" fill="#38674d"/><path d="M8 22 22 8m-9 0h9v9" fill="none" stroke="#fff" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"/></svg>'));
  tray = new Tray(icon);
  tray.setToolTip('Daylight');
  tray.setContextMenu(Menu.buildFromTemplate([
    { label: 'Open Daylight', click: () => { windowRef?.show(); windowRef?.focus(); } },
    { label: 'Check in', click: () => api('/v1/attendance/check-in', 'POST', {}).then(() => notify('Checked in', 'Your shift has started.')).catch(e => notify('Could not check in', e.message)) },
    { label: 'Check out', click: () => api('/v1/attendance/check-out', 'POST', {}).then(() => notify('Checked out', 'Your shift has ended.')).catch(e => notify('Could not check out', e.message)) },
    { type: 'separator' },
    { label: 'Sign out', click: async () => { await saveToken(null); windowRef?.loadFile(path.join(__dirname, '..', 'login.html')); windowRef?.show(); } },
    { label: 'Exit', click: () => { quitting = true; app.quit(); } }
  ]));
  tray.on('double-click', () => { windowRef?.show(); windowRef?.focus(); });
}

function notify(title, body) {
  if (Notification.isSupported()) new Notification({ title, body }).show();
}

ipcMain.handle('daylight:request', (_event, pathname, method, body) => api(pathname, method, body));
ipcMain.handle('daylight:login', async (_event, credentials) => {
  const result = await api('/v1/auth/login', 'POST', credentials);
  await saveToken(result.access_token);
  return result;
});
ipcMain.handle('daylight:signup', (_event, data) => api('/v1/companies/signup', 'POST', data));
ipcMain.handle('daylight:signout', async () => { await saveToken(null); windowRef?.loadFile(path.join(__dirname, '..', 'login.html')); });
ipcMain.handle('daylight:notify', (_event, title, body) => notify(title, body));
ipcMain.handle('daylight:session', async () => {
  if (!token) return null;
  try { return await api('/v1/auth/me'); } catch { await saveToken(null); return null; }
});
ipcMain.handle('daylight:checkout', async () => {
  const result = await api('/v1/billing/checkout', 'POST', {});
  await shell.openExternal(result.url);
  return true;
});

async function startUsageAgent() {
  if (process.platform !== 'win32' || usageTimer) return;
  if (app.isPackaged) app.setLoginItemSettings({ openAtLogin: true, openAsHidden: true });
  const readForegroundProcess = async () => {
    const { stdout } = await execFileAsync('powershell.exe', ['-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-File',path.join(__dirname,'foreground-app.ps1')], { windowsHide: true, timeout: 5000, maxBuffer: 16 * 1024 });
    return JSON.parse(stdout.trim());
  };
  const flush = async () => {
    if (!currentUsage) return;
    const elapsed = Math.min(60, Math.max(1, Math.floor((Date.now() - currentUsage.startedMs) / 1000)));
    try {
      await api('/v1/app-usage/events', 'POST', {
        app_name: currentUsage.appName,
        process_name: currentUsage.processName,
        started_at: new Date(currentUsage.startedMs).toISOString(),
        duration_seconds: elapsed
      });
    } catch (error) {
      if (!/forbidden|permission/i.test(error.message)) console.warn('App usage event was not recorded:', error.message);
    }
    currentUsage = null;
  };
  const sample = async () => {
    if (!token) { currentUsage = null; tray?.setToolTip('Daylight · app tracking off'); return; }
    let state;
    try { state = await api('/v1/app-usage/state'); }
    catch { currentUsage = null; tray?.setToolTip('Daylight · disconnected'); return; }
    if (!state.tracking) {
      currentUsage = null;
      tray?.setToolTip(state.opted_in ? 'Daylight · app tracking paused' : 'Daylight · app tracking off');
      return;
    }
    tray?.setToolTip('Daylight · app tracking on');
    let active;
    try { active = await readForegroundProcess(); } catch { return; }
    const processName = active?.process_name?.trim();
    if (!processName || /^(Daylight|electron)(\.exe)?$/i.test(processName)) { await flush(); return; }
    const appName = active.app_name || processName.replace(/\.exe$/i, '');
    if (currentUsage && currentUsage.processName === processName) {
      await flush();
      currentUsage = { appName, processName, startedMs: Date.now() };
      return;
    }
    await flush();
    currentUsage = { appName, processName, startedMs: Date.now() };
  };
  usageTimer = setInterval(() => sample().catch(error => console.warn(error)), 10_000);
  sample().catch(error => console.warn(error));
}

app.whenReady().then(async () => {
  app.setAppUserModelId('com.daylight.staffworkspace');
  await readToken();
  createWindow();
  createTray();
  startUsageAgent().catch(error => console.warn(error));
  app.on('activate', () => { if (BrowserWindow.getAllWindows().length === 0) createWindow(); else windowRef?.show(); });
});
app.on('before-quit', () => { quitting = true; });
app.on('window-all-closed', event => event.preventDefault());
