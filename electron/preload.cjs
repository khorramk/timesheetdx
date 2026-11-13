const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('daylight', {
  request: (pathname, method = 'GET', body) => ipcRenderer.invoke('daylight:request', pathname, method, body),
  login: credentials => ipcRenderer.invoke('daylight:login', credentials),
  signup: company => ipcRenderer.invoke('daylight:signup', company),
  signout: () => ipcRenderer.invoke('daylight:signout'),
  session: () => ipcRenderer.invoke('daylight:session'),
  checkout: () => ipcRenderer.invoke('daylight:checkout'),
  notify: (title, body) => ipcRenderer.invoke('daylight:notify', title, body)
});
