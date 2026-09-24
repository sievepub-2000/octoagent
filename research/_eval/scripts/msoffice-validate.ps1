# Open generated files in the installed Microsoft Office (hidden, read-only, via COM) and read back structure.
# Proves the output is consumable by real Office, not just schema-valid. Never saves anything.
param([string]$Dir = 'D:\cc-workspace\octoagent\research\bench\officecli', [string]$Out = 'D:\cc-workspace\octoagent\research\_eval\data\msoffice-validate.json')
$R = [ordered]@{}
function Time([scriptblock]$sb) { $sw = [Diagnostics.Stopwatch]::StartNew(); $v = & $sb; $sw.Stop(); @($v, [math]::Round($sw.Elapsed.TotalMilliseconds)) }

$word = New-Object -ComObject Word.Application; $word.Visible = $false; $word.DisplayAlerts = 0
$R.office = "Word $($word.Version) build $($word.Build)"
foreach ($f in Get-ChildItem $Dir -Filter *.docx) {
    try {
        $x = Time { $word.Documents.Open($f.FullName, $false, $true, $false) }; $d = $x[0]
        $p1 = $d.Paragraphs.Item(1)
        $R["word:$($f.Name)"] = [ordered]@{ ok = $true; openMs = $x[1]; paragraphs = $d.Paragraphs.Count; pages = $d.ComputeStatistics(2); firstStyle = "$($p1.Style.NameLocal)"; firstText = "$($p1.Range.Text)".Trim() }
        $d.Close(0)
    } catch { $R["word:$($f.Name)"] = [ordered]@{ ok = $false; error = $_.Exception.Message } }
}
$word.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($word)

$xl = New-Object -ComObject Excel.Application; $xl.Visible = $false; $xl.DisplayAlerts = $false
foreach ($f in Get-ChildItem $Dir -Filter *.xlsx) {
    try {
        $x = Time { $xl.Workbooks.Open($f.FullName, 0, $true) }; $wb = $x[0]; $ws = $wb.Worksheets.Item(1)
        $cached = $ws.Range('D1').Value2; $formula = $ws.Range('D1').Formula
        $xl.CalculateFull(); $recalc = $ws.Range('D1').Value2
        $R["excel:$($f.Name)"] = [ordered]@{ ok = $true; openMs = $x[1]; usedRange = $ws.UsedRange.Address(); d1Formula = "$formula"; d1CachedValue = $cached; d1AfterRecalc = $recalc; b10 = $ws.Range('B10').Value2 }
        $wb.Close($false)
    } catch { $R["excel:$($f.Name)"] = [ordered]@{ ok = $false; error = $_.Exception.Message } }
}
$xl.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($xl)

$pp = New-Object -ComObject PowerPoint.Application
foreach ($f in Get-ChildItem $Dir -Filter *.pptx) {
    try {
        # ReadOnly=msoTrue(-1), Untitled=msoFalse(0), WithWindow=msoFalse(0)
        $x = Time { $pp.Presentations.Open($f.FullName, -1, 0, 0) }; $p = $x[0]
        $shapes = 0; foreach ($s in $p.Slides) { $shapes += $s.Shapes.Count }
        $t = if ($p.Slides.Count -gt 0) { ($p.Slides.Item(1).Shapes | Where-Object { $_.HasTextFrame } | ForEach-Object { $_.TextFrame.TextRange.Text }) -join ' | ' } else { '' }
        $R["powerpoint:$($f.Name)"] = [ordered]@{ ok = $true; openMs = $x[1]; slides = $p.Slides.Count; shapes = $shapes; slide1Text = $t }
        $p.Close()
    } catch { $R["powerpoint:$($f.Name)"] = [ordered]@{ ok = $false; error = $_.Exception.Message } }
}
$pp.Quit(); [void][Runtime.InteropServices.Marshal]::ReleaseComObject($pp)
[GC]::Collect()
$R | ConvertTo-Json -Depth 4 | Out-File $Out -Encoding utf8
$R | ConvertTo-Json -Depth 4
