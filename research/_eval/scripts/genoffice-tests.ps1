# Run GenOffice workspace vitest suites serially on Windows, one JSON report each (results appended to _summary.txt).
# Sheets' own `test` script first builds the Rust sidecar (needs cargo), so vitest is invoked directly.
param([string[]]$Only, [switch]$NoFixtures)
. D:\cc-workspace\octoagent\research\_eval\scripts\env.ps1
$env:CHROME_PATH = 'C:\Program Files\Google\Chrome\Application\chrome.exe'   # html2docx renders through a real Chromium
$repo = 'D:\cc-workspace\octoagent\research\repos\genoffice'
$out = 'D:\cc-workspace\octoagent\research\_eval\data\test-logs\genoffice'
New-Item -ItemType Directory -Force $out | Out-Null
Set-Location $repo
if (-not $NoFixtures) {
    & npm run fixtures *> "$out\_fixtures.log"
    "fixtures exit=$LASTEXITCODE" | Out-File "$out\_summary.txt"
}
$ws = if ($Only) { $Only } else {
    @('packages/i18n', 'packages/electron-utils', 'packages/font-metrics', 'packages/docx-engine', 'packages/pdf2docx', 'packages/html2docx', 'packages/file-parse',
        'packages/pptx-engine', 'packages/pptx-render', 'packages/ai-search', 'packages/agent-core', 'packages/ai-provider', 'packages/project-store', 'packages/ui',
        'apps/docs', 'apps/sheets', 'apps/shell', 'apps/slides', 'apps/pdf', 'apps/markdown', 'apps/html')
}
$summarize = "const j=require(process.argv[1]);const r=j.testResults;console.log('files='+r.length+' failedFiles='+r.filter(x=>x.status!=='passed').length+' tests='+j.numTotalTests+' pass='+j.numPassedTests+' fail='+j.numFailedTests+' skip='+(j.numPendingTests+j.numTodoTests))"
foreach ($w in $ws) {
    $name = $w -replace '/', '_'
    Set-Location "$repo\$w"
    $t = Get-Date
    & node "$repo\node_modules\vitest\vitest.mjs" run --reporter=json --outputFile="$out\$name.json" *> "$out\$name.log"
    $code = $LASTEXITCODE
    $secs = [int]((Get-Date) - $t).TotalSeconds
    $s = if (Test-Path "$out\$name.json") { (& node -e $summarize "$out\$name.json") } else { 'no-json' }
    "{0,-24} exit={1} {2,4}s {3}" -f $w, $code, $secs, $s | Out-File "$out\_summary.txt" -Append
}
Get-Content "$out\_summary.txt"
