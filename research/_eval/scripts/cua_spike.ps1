# Cua Driver Windows spike (2026-09-25): does it read UI trees and act in the background without
# taking the foreground from the user? Prints one line per step with timing and the foreground window.
$ErrorActionPreference = 'Continue'
$d = 'D:\cc-workspace\octoagent\research\build\cua-target\release\cua-driver.exe'
$env:CUA_DRIVER_RS_TELEMETRY_ENABLED = '0'
$env:CUA_TELEMETRY_ENABLED = '0'

Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class Fg {
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  public static string Now() { var h = GetForegroundWindow(); var sb = new StringBuilder(256); GetWindowText(h, sb, 256); return h.ToInt64() + " '" + sb + "'"; }
}
"@

function Call-Tool($tool, $json) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    # PowerShell 5.1 strips the quotes from JSON passed as an argument; stdin keeps them.
    $out = $json | & $d call $tool 2>&1 | Out-String
    $sw.Stop()
    return @{ ms = $sw.ElapsedMilliseconds; out = $out }
}

$daemon = Start-Process -FilePath $d -ArgumentList 'serve' -WindowStyle Hidden -PassThru
Start-Sleep -Seconds 3
"daemon pid       : $($daemon.Id) running=$(-not $daemon.HasExited)"
"fg before        : $([Fg]::Now())"
$r = Call-Tool 'launch_app' '{"path":"C:\\Windows\\System32\\notepad.exe"}'
"launch_app       : $($r.ms) ms"
$r.out.Substring(0, [Math]::Min(600, $r.out.Length))
"fg after launch  : $([Fg]::Now())"
$pid2 = ([regex]::Match($r.out, '"pid"\s*:\s*(\d+)')).Groups[1].Value
if (-not $pid2) { $pid2 = ([regex]::Match($r.out, 'pid\D{0,4}(\d{3,})')).Groups[1].Value }
$wid = ([regex]::Match($r.out, '"window_id"\s*:\s*(\d+)')).Groups[1].Value
"notepad pid      : $pid2  window_id: $wid"
Start-Sleep -Milliseconds 800

$r = Call-Tool 'get_window_state' ('{"pid":' + $pid2 + ',"window_id":' + $wid + '}')
"get_window_state : $($r.ms) ms, $($r.out.Length) chars"
$tok = ([regex]::Match($r.out, '"element_token"\s*:\s*"([^"]+)"')).Groups[1].Value
"edit token       : $tok"
$r.out.Substring(0, [Math]::Min(1500, $r.out.Length))
"fg after state   : $([Fg]::Now())"

$r = Call-Tool 'type_text' ('{"pid":' + $pid2 + ',"text":"Hello from cua-driver \u4e2d\u6587\u6d4b\u8bd5","delay_ms":5}')
"type_text        : $($r.ms) ms"
$r.out.Substring(0, [Math]::Min(500, $r.out.Length))
"fg after type    : $([Fg]::Now())"
Start-Sleep -Milliseconds 500
$r = Call-Tool 'set_value' ('{"pid":' + $pid2 + ',"window_id":' + $wid + ',"element_token":"' + $tok + '","value":"Set via UIA 中文测试"}')
"set_value        : $($r.ms) ms"
$r.out.Substring(0, [Math]::Min(400, $r.out.Length))
"fg after set     : $([Fg]::Now())"
Start-Sleep -Milliseconds 300

$r = Call-Tool 'get_window_state' ('{"pid":' + $pid2 + ',"window_id":' + $wid + '}')
"set landed       : $($r.out -match 'Set via UIA')"
($r.out -split "`n" | Select-String -Pattern 'Hello|Edit|edit|文本' | Select-Object -First 6) -join "`n"
"text landed      : $($r.out -match 'Hello from cua-driver')  (CJK: $($r.out -match [regex]::Unescape('\u4e2d\u6587')))"
"fg at end        : $([Fg]::Now())"
Stop-Process -Id $pid2 -Force -ErrorAction SilentlyContinue

& $d stop 2>&1 | Out-Null
Start-Sleep -Milliseconds 500
if (-not $daemon.HasExited) { Stop-Process -Id $daemon.Id -Force -ErrorAction SilentlyContinue }
