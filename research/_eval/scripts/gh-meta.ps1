param([string[]]$Repos = @('genspark-ai/genoffice', 'iOfficeAI/OfficeCLI', 'iOfficeAI/AionUi', 'presenton/presenton', 'iOfficeAI/AionCore', 'iOfficeAI/aionrs', 'criptogus/HermesOffice', 'sergedoub/open-genoffice'), [string]$Out = 'D:\cc-workspace\octoagent\research\_eval\data\gh-meta.json')
# Repo + release metadata via the unauthenticated core API (60 req/h): ~3 calls per repo.
$h = @{ 'User-Agent' = 'octo-eval'; 'Accept' = 'application/vnd.github+json' }
function Get-Gh($u) { try { Invoke-RestMethod -Headers $h -TimeoutSec 30 -Uri "https://api.github.com/$u" } catch { $null } }
$res = foreach ($r in $Repos) {
    $m = Get-Gh "repos/$r"
    if (-not $m) { [pscustomobject]@{ repo = $r; exists = $false }; continue }
    $rel = @(Get-Gh "repos/$r/releases?per_page=100" | ForEach-Object { $_ })   # PS 5.1 returns the JSON array as one pipeline object
    $assets = $rel | ForEach-Object { $_.assets } | Where-Object { $_ }
    $win = $assets | Where-Object { $_.name -match '(win|windows|\.exe$|\.msi$)' -and $_.name -notmatch '\.(blockmap|yml|sha256)$' }
    $latest = $rel | Where-Object { -not $_.prerelease -and -not $_.draft } | Select-Object -First 1
    $latestWin = $latest.assets | Where-Object { $_.name -match '(win|\.exe$|\.msi$)' -and $_.name -notmatch '\.(blockmap|yml)$' } | ForEach-Object { "$($_.name) ($([math]::Round($_.size/1MB,1))MB, dl=$($_.download_count))" }
    [pscustomobject]@{
        repo = $r; exists = $true; stars = $m.stargazers_count; forks = $m.forks_count; watchers = $m.subscribers_count; openIssuesAndPRs = $m.open_issues_count
        created = "$($m.created_at)".Substring(0, 10); pushed = "$($m.pushed_at)".Substring(0, 10); license = $m.license.spdx_id; archived = $m.archived; sizeKB = $m.size; lang = $m.language
        releasesCount = $rel.Count; latestRelease = $latest.tag_name; latestDate = "$($latest.published_at)".Substring(0, [Math]::Min(10, "$($latest.published_at)".Length))
        totalDownloads = ($assets | Measure-Object download_count -Sum).Sum; windowsDownloads = ($win | Measure-Object download_count -Sum).Sum
        latestWindowsAssets = ($latestWin -join ' | ')
    }
}
$res | ConvertTo-Json -Depth 3 | Out-File $Out -Encoding utf8
$res | Format-List
