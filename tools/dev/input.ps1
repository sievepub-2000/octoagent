# Minimal Win32 input / window helpers for local UI verification (dot-source this file).
#   . tools\dev\input.ps1; Click 100 200; Move-Win $hwnd 300 200 800 600; Find-Win notepad
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class OaInput {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool repaint);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
"@ -ErrorAction SilentlyContinue
[void][OaInput]::SetProcessDPIAware()

function Click([int]$X, [int]$Y) {
    [void][OaInput]::SetCursorPos($X, $Y); Start-Sleep -Milliseconds 60
    [OaInput]::mouse_event(0x02, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 40
    [OaInput]::mouse_event(0x04, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 80
}
function RightClick([int]$X, [int]$Y) {
    [void][OaInput]::SetCursorPos($X, $Y); Start-Sleep -Milliseconds 250
    [OaInput]::mouse_event(0x08, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 40
    [OaInput]::mouse_event(0x10, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 80
}
function Find-Win([string]$Process) {
    $ids = @(Get-Process $Process -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    $found = New-Object System.Collections.ArrayList
    [OaInput]::EnumWindows({ param($h, $l)
        $p = 0; [void][OaInput]::GetWindowThreadProcessId($h, [ref]$p)
        if ($ids -contains $p -and [OaInput]::IsWindowVisible($h)) {
            $r = New-Object OaInput+RECT; [void][OaInput]::GetWindowRect($h, [ref]$r)
            if (($r.R - $r.L) -gt 50) { [void]$found.Add([pscustomobject]@{ Hwnd = $h; L = $r.L; T = $r.T; R = $r.R; B = $r.B }) }
        }
        $true }, [IntPtr]::Zero) | Out-Null
    $found
}
function Move-Win($Hwnd, [int]$X, [int]$Y, [int]$W, [int]$H) { [void][OaInput]::MoveWindow($Hwnd, $X, $Y, $W, $H, $true) }
function Front($Hwnd) { [void][OaInput]::SetForegroundWindow($Hwnd) }
# Press at (X1,Y1), glide to (X2,Y2) in $Steps moves, release. Used to exercise window dragging,
# edge resizing and the magnetic snap, which all need a real move sequence rather than a jump.
function Drag([int]$X1, [int]$Y1, [int]$X2, [int]$Y2, [int]$Steps = 20, [int]$DelayMs = 20) {
    [void][OaInput]::SetCursorPos($X1, $Y1); Start-Sleep -Milliseconds 120
    [OaInput]::mouse_event(0x02, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 60
    for ($i = 1; $i -le $Steps; $i++) {
        $x = [int]($X1 + ($X2 - $X1) * $i / $Steps)
        $y = [int]($Y1 + ($Y2 - $Y1) * $i / $Steps)
        [void][OaInput]::SetCursorPos($x, $y); Start-Sleep -Milliseconds $DelayMs
    }
    Start-Sleep -Milliseconds 80
    [OaInput]::mouse_event(0x04, 0, 0, 0, [IntPtr]::Zero); Start-Sleep -Milliseconds 150
}
# Geometry of one window, as "L,T,R,B  WxH".
function Win-Rect($Hwnd) {
    $r = New-Object OaInput+RECT; [void][OaInput]::GetWindowRect($Hwnd, [ref]$r)
    "{0},{1},{2},{3}  {4}x{5}" -f $r.L, $r.T, $r.R, $r.B, ($r.R - $r.L), ($r.B - $r.T)
}
