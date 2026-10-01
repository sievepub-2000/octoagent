<#
.SYNOPSIS
  End of one app's test, as a person would end it: save the open document to the Desktop under
  -Name (when given) and close the program. -Discard closes without saving (empty leftovers).
  Prints JSON: { app, saved, path, closed }.

.EXAMPLE
  powershell -NoProfile -File tools\harness\office_close.ps1 -App word -Name "OctoAgent测试-word"
#>
param([ValidateSet('word', 'excel', 'ppt')][string]$App = 'word', [string]$Name = '', [switch]$Discard)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$progId = @{ word = 'Word.Application'; excel = 'Excel.Application'; ppt = 'PowerPoint.Application' }[$App]
$exe = @{ word = 'WINWORD'; excel = 'EXCEL'; ppt = 'POWERPNT' }[$App]
$ext = @{ word = 'docx'; excel = 'xlsx'; ppt = 'pptx' }[$App]
$out = [ordered]@{ app = $App; saved = $false; path = ''; closed = $false }
try { $o = [Runtime.InteropServices.Marshal]::GetActiveObject($progId) } catch { $o = $null }
if ($o) {
    try { $o.DisplayAlerts = $(if ($App -eq 'ppt') { 1 } else { 0 }) } catch {}
    # Not through `switch`: PowerShell would unroll the collection into its items.
    if ($App -eq 'word') { $docs = $o.Documents } elseif ($App -eq 'excel') { $docs = $o.Workbooks } else { $docs = $o.Presentations }
    if (-not $Discard -and $Name -and $docs.Count -gt 0) {
        if ($App -eq 'word') { $doc = $o.ActiveDocument } elseif ($App -eq 'excel') { $doc = $o.ActiveWorkbook } else { $doc = $o.ActivePresentation }
        $path = Join-Path ([Environment]::GetFolderPath('Desktop')) "$Name.$ext"
        if ($doc.FullName -ne $path) {
            if (Test-Path $path) { Remove-Item $path -Force }
            switch ($App) {
                'word' { $doc.SaveAs2($path, 16) }
                'excel' { $doc.SaveAs($path, 51) }
                'ppt' { $doc.SaveAs($path, 24) }
            }
        } else { $doc.Save() }
        $out.saved = Test-Path $path
        $out.path = $path
    }
    # Close every document without further questions, then the program.
    for ($i = $docs.Count; $i -ge 1; $i--) {
        $d = $docs.Item($i)
        switch ($App) { 'word' { $d.Close(0) } 'excel' { $d.Close($false) } 'ppt' { $d.Saved = -1; $d.Close() } }
    }
    try { $o.Quit() } catch {}
    [void][Runtime.InteropServices.Marshal]::ReleaseComObject($o)
    $o = $null
    [GC]::Collect(); [GC]::WaitForPendingFinalizers()
}
for ($i = 0; $i -lt 40 -and (Get-Process $exe -ErrorAction SilentlyContinue); $i++) { Start-Sleep -Milliseconds 250 }
$out.closed = -not (Get-Process $exe -ErrorAction SilentlyContinue)
$out | ConvertTo-Json -Compress
