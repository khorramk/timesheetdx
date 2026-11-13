$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class DaylightForegroundWindow {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);
}
'@
$handle = [DaylightForegroundWindow]::GetForegroundWindow()
$processId = [uint32]0
[void][DaylightForegroundWindow]::GetWindowThreadProcessId($handle, [ref]$processId)
if ($handle -eq [IntPtr]::Zero -or $processId -eq 0) { exit 0 }
try {
    $processName = (Get-Process -Id $processId -ErrorAction Stop).ProcessName
    [pscustomobject]@{ app_name = $processName; process_name = "$processName.exe" } | ConvertTo-Json -Compress
} catch { exit 0 }
