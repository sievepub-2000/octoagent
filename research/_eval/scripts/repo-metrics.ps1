param([string[]]$Repos = @('genoffice', 'OfficeCLI', 'AionUi', 'presenton'), [string]$Root = 'D:\cc-workspace\octoagent\research\repos', [string]$Out = 'D:\cc-workspace\octoagent\research\_eval\data')
# Static metrics: LOC by language, test files, CI workflows, git activity.
$langs = @{ '.ts' = 'TypeScript'; '.tsx' = 'TypeScript'; '.mts' = 'TypeScript'; '.js' = 'JavaScript'; '.jsx' = 'JavaScript'; '.mjs' = 'JavaScript'; '.cjs' = 'JavaScript';
    '.cs' = 'C#'; '.rs' = 'Rust'; '.py' = 'Python'; '.go' = 'Go'; '.css' = 'CSS'; '.scss' = 'CSS'; '.less' = 'CSS'; '.vue' = 'Vue'; '.html' = 'HTML';
    '.sh' = 'Shell'; '.ps1' = 'PowerShell'; '.md' = 'Markdown'; '.java' = 'Java'; '.kt' = 'Kotlin'; '.swift' = 'Swift'; '.c' = 'C/C++'; '.cpp' = 'C/C++'; '.h' = 'C/C++' }
$skip = '\\(\.git|node_modules|dist|build|out|vendor|third_party|\.next|target|bin|obj|__pycache__|\.venv|fixtures|assets|readme_assets|resources|public)\\'
New-Item -ItemType Directory -Force $Out | Out-Null
$result = foreach ($n in $Repos) {
    $p = Join-Path $Root $n
    $files = Get-ChildItem $p -Recurse -File -Force -ErrorAction SilentlyContinue | Where-Object { $_.FullName.Substring($p.Length) -notmatch $skip }
    $loc = @{}; $tests = 0; $testLoc = 0
    foreach ($f in $files) {
        $lang = $langs[$f.Extension.ToLower()]; if (-not $lang) { continue }
        if ($f.Length -gt 2MB) { continue }   # generated bundles
        $c = 0; foreach ($l in [IO.File]::ReadLines($f.FullName)) { if ($l.Trim()) { $c++ } }
        $loc[$lang] += $c
        $rel = $f.FullName.Substring($p.Length)
        if ($lang -ne 'Markdown' -and ($rel -match '(\.|_)(test|spec)\.[a-z]+$' -or $rel -match '\\(tests?|__tests__|e2e|spec)\\' -or $f.Name -match '^test_.*\.py$' -or $f.Name -match 'Tests?\.cs$')) { $tests++; $testLoc += $c }
    }
    $g = "git -C `"$p`""
    $authors = (git -C $p log --format='%aE' | Sort-Object -Unique | Measure-Object).Count
    $c30 = [int](git -C $p rev-list --count --since='30 days ago' HEAD)
    $c90 = [int](git -C $p rev-list --count --since='90 days ago' HEAD)
    $first = git -C $p log --reverse --format=%cs | Select-Object -First 1
    $tags = (git -C $p tag | Measure-Object).Count
    $wf = Get-ChildItem (Join-Path $p '.github\workflows') -File -ErrorAction SilentlyContinue
    $winCi = @($wf | Where-Object { (Get-Content $_.FullName -Raw) -match 'windows-(latest|20\d\d|11)' }).Name
    [pscustomobject]@{
        repo = $n; firstCommit = $first; commits = [int](git -C $p rev-list --count HEAD); commits30d = $c30; commits90d = $c90; authors = $authors; tags = $tags
        codeLoc = ($loc.GetEnumerator() | Where-Object Name -ne 'Markdown' | Measure-Object Value -Sum).Sum
        locByLang = ($loc.GetEnumerator() | Sort-Object Value -Descending | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join '; '
        testFiles = $tests; testLoc = $testLoc; workflows = @($wf).Count; windowsCiWorkflows = ($winCi -join ',')
    }
}
$result | ConvertTo-Json -Depth 3 | Out-File (Join-Path $Out 'metrics.json') -Encoding utf8
$result | Format-List
