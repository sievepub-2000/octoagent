<#
.SYNOPSIS
  Read-only object-model snapshot of the running Word / Excel / PowerPoint, as JSON, for the
  foreground simulated-human test (verifies what the agent did independently of the agent).

.EXAMPLE
  powershell -NoProfile -File tools\harness\om_read.ps1 -App word
#>
param([ValidateSet('word', 'excel', 'ppt')][string]$App = 'word', [int]$MaxItems = 60, [string]$OutFile = '')

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

function Get-Office([string]$progId) {
    try { return [Runtime.InteropServices.Marshal]::GetActiveObject($progId) } catch { return $null }
}

function Try([scriptblock]$b, $default = $null) { try { & $b } catch { $default } }

$out = [ordered]@{ app = $App; ok = $false }
switch ($App) {
    'word' {
        $w = Get-Office 'Word.Application'
        if (-not $w -or $w.Documents.Count -eq 0) { $out.error = 'no Word document open'; break }
        $d = $w.ActiveDocument
        $out.name = $d.Name
        $out.full_name = $d.FullName
        $paras = @()
        $n = [Math]::Min($d.Paragraphs.Count, $MaxItems)
        for ($i = 1; $i -le $n; $i++) {
            $p = $d.Paragraphs.Item($i)
            $r = $p.Range
            $paras += [ordered]@{
                i = $i; text = $r.Text.TrimEnd("`r", "`n", [char]7)
                style = (Try { $p.Style.NameLocal } '')
                outline = $p.OutlineLevel
                bold = $r.Bold; italic = $r.Italic; size = $r.Font.Size; font = $r.Font.Name
                align = $p.Alignment
            }
        }
        $out.paragraph_count = $d.Paragraphs.Count
        $out.paragraphs = $paras
        $out.tables = @(for ($t = 1; $t -le $d.Tables.Count; $t++) {
            $tb = $d.Tables.Item($t); [ordered]@{ rows = $tb.Rows.Count; columns = $tb.Columns.Count; first_cell = (Try { $tb.Cell(1, 1).Range.Text.TrimEnd([char]13, [char]7) } '') }
        })
        $out.toc_count = $d.TablesOfContents.Count
        $out.comments = $d.Comments.Count
        $out.revisions = $d.Revisions.Count
        $out.track_revisions = $d.TrackRevisions
        $out.has_vb_project_access = (Try { [void]$d.VBProject.VBComponents.Count; $true } $false)
        $out.vb_components = (Try { $d.VBProject.VBComponents.Count } -1)
        $out.saved = $d.Saved
        $out.ok = $true
    }
    'excel' {
        $x = Get-Office 'Excel.Application'
        if (-not $x -or $x.Workbooks.Count -eq 0) { $out.error = 'no Excel workbook open'; break }
        $b = $x.ActiveWorkbook
        $out.name = $b.Name
        $out.full_name = $b.FullName
        $sheets = @()
        foreach ($ws in $b.Worksheets) {
            $u = $ws.UsedRange
            $cells = @()
            $rows = [Math]::Min($u.Rows.Count, 30); $cols = [Math]::Min($u.Columns.Count, 12)
            for ($r = 1; $r -le $rows; $r++) {
                $line = @()
                for ($c = 1; $c -le $cols; $c++) {
                    $cell = $u.Cells.Item($r, $c)
                    $line += if ($cell.HasFormula) { '=' + $cell.Formula.TrimStart('=') + ' → ' + $cell.Text } else { $cell.Text }
                }
                $cells += , $line
            }
            $charts = @(foreach ($co in $ws.ChartObjects()) {
                $ch = $co.Chart
                [ordered]@{
                    name = $co.Name; type = $ch.ChartType; has_title = $ch.HasTitle
                    title = (Try { $ch.ChartTitle.Text } ''); has_legend = $ch.HasLegend
                    legend_pos = (Try { $ch.Legend.Position } $null); style = (Try { $ch.ChartStyle } $null)
                    x_title = (Try { $ch.Axes(1).AxisTitle.Text } ''); y_title = (Try { $ch.Axes(2).AxisTitle.Text } '')
                }
            })
            $sheets += [ordered]@{ name = $ws.Name; used = $u.Address(); cells = $cells; charts = $charts; list_objects = $ws.ListObjects.Count }
        }
        $out.sheets = $sheets
        $out.has_vb_project_access = (Try { [void]$b.VBProject.VBComponents.Count; $true } $false)
        $out.vb_components = (Try { $b.VBProject.VBComponents.Count } -1)
        $out.ok = $true
    }
    'ppt' {
        $pp = Get-Office 'PowerPoint.Application'
        if (-not $pp -or $pp.Presentations.Count -eq 0) { $out.error = 'no presentation open'; break }
        $pr = $pp.ActivePresentation
        $out.name = $pr.Name
        $out.full_name = $pr.FullName
        $slides = @()
        foreach ($s in $pr.Slides) {
            $shapes = @(foreach ($sh in $s.Shapes) {
                [ordered]@{ name = $sh.Name; text = (Try { if ($sh.HasTextFrame -and $sh.TextFrame.HasText) { $sh.TextFrame.TextRange.Text } else { '' } } '') }
            })
            $anims = @(foreach ($e in $s.TimeLine.MainSequence) {
                [ordered]@{ shape = (Try { $e.Shape.Name } ''); effect = $e.EffectType; trigger = $e.Timing.TriggerType; delay = $e.Timing.TriggerDelayTime; duration = $e.Timing.Duration }
            })
            $t = $s.SlideShowTransition
            $slides += [ordered]@{
                index = $s.SlideIndex; layout = $s.Layout; shapes = $shapes; animations = $anims
                transition = [ordered]@{ entry = $t.EntryEffect; duration = (Try { $t.Duration } $null); advance_on_time = $t.AdvanceOnTime; advance_time = $t.AdvanceTime }
            }
        }
        $out.slides = $slides
        $out.has_vb_project_access = (Try { [void]$pr.VBProject.VBComponents.Count; $true } $false)
        $out.ok = $true
    }
}
$json = $out | ConvertTo-Json -Depth 8
if ($OutFile) {
    # Windows PowerShell 5.1 does not reliably emit UTF-8 on a redirected stdout: write a file.
    [IO.File]::WriteAllText($OutFile, $json, (New-Object Text.UTF8Encoding $false))
} else {
    $json
}
