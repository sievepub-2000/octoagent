# Capture the visible top-level windows of a process (plus a margin) and print their geometry.
#   & tools\dev\winshot.ps1 -Process oa-spike-glass -Out dir\shot.png [-Margin 20]
param(
    [Parameter(Mandatory = $true)][string]$Process,
    [Parameter(Mandatory = $true)][string]$Out,
    [int]$Margin = 20
)
Add-Type @"
using System; using System.Runtime.InteropServices; using System.Text;
public static class W32Shot {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
[void][W32Shot]::SetProcessDPIAware()
$ids = @(Get-Process $Process -ErrorAction Stop | ForEach-Object { $_.Id })
$rects = New-Object System.Collections.ArrayList
[W32Shot]::EnumWindows({ param($h, $l)
    $p = 0; [void][W32Shot]::GetWindowThreadProcessId($h, [ref]$p)
    if ($ids -contains $p -and [W32Shot]::IsWindowVisible($h)) {
        $r = New-Object W32Shot+RECT; [void][W32Shot]::GetWindowRect($h, [ref]$r)
        if (($r.R - $r.L) -gt 50) { [void]$rects.Add($r) }
    }
    $true }, [IntPtr]::Zero) | Out-Null
if ($rects.Count -eq 0) { throw "no visible window for $Process" }
$l = ($rects | Measure-Object -Property L -Minimum).Minimum - $Margin
$t = ($rects | Measure-Object -Property T -Minimum).Minimum - $Margin
$r = ($rects | Measure-Object -Property R -Maximum).Maximum + $Margin
$b = ($rects | Measure-Object -Property B -Maximum).Maximum + $Margin
foreach ($x in $rects) { "window ($($x.L),$($x.T))-($($x.R),$($x.B)) size $($x.R-$x.L)x$($x.B-$x.T)" }
& "$PSScriptRoot\screenshot.ps1" -Out $Out -X ([Math]::Max(0,$l)) -Y ([Math]::Max(0,$t)) -W ($r - [Math]::Max(0,$l)) -H ($b - [Math]::Max(0,$t))
