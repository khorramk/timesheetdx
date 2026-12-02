const { safeStorage } = require('electron');
const path = require('node:path');
const fs = require('node:fs');

let tokenPath;
let encryptionAvailable = null;

function setTokenPath(userDataPath) {
  tokenPath = path.join(userDataPath, 'session.bin');
}

async function ensureEncryptionChecked() {
  if (encryptionAvailable === null) {
    try {
      encryptionAvailable = await safeStorage.isAsyncEncryptionAvailable();
    } catch (error) {
      console.error('[tokenStore] safeStorage encryption check failed:', error.message);
      encryptionAvailable = false;
    }
    if (!encryptionAvailable) {
      console.error('[tokenStore] Electron safeStorage encryption is unavailable on this system; persistent sessions are disabled. Login still works, but tokens will not survive restarts.');
    }
  }
  return encryptionAvailable;
}

async function readToken() {
  try {
    await ensureEncryptionChecked();
    if (!encryptionAvailable || !tokenPath || !fs.existsSync(tokenPath)) return null;
    const decrypted = await safeStorage.decryptStringAsync(fs.readFileSync(tokenPath));
    if (decrypted.shouldReEncrypt) {
      fs.writeFileSync(tokenPath, await safeStorage.encryptStringAsync(decrypted.result));
    }
    return decrypted.result;
  } catch (error) {
    console.error('[tokenStore] Could not read encrypted session token:', error.message);
    return null;
  }
}

async function saveToken(value) {
  const token = value || null;
  try {
    await ensureEncryptionChecked();
    if (!encryptionAvailable) {
      console.error('[tokenStore] safeStorage encryption unavailable; token will not persist across restarts.');
      return null;
    }
    if (!token) {
      fs.rmSync(tokenPath, { force: true });
      return null;
    }
    fs.writeFileSync(tokenPath, await safeStorage.encryptStringAsync(token));
    return token;
  } catch (error) {
    console.error('[tokenStore] Could not persist the encrypted session token:', error.message);
    return null;
  }
}

async function clearToken() {
  try {
    if (tokenPath) fs.rmSync(tokenPath, { force: true });
  } catch (error) {
    console.error('[tokenStore] Could not clear the encrypted session token:', error.message);
  }
}

module.exports = { setTokenPath, readToken, saveToken, clearToken };
