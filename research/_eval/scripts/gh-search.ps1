param([string[]]$Queries, [int]$MinStars = 300, [string]$Out = "D:\cc-workspace\octoagent\research\_eval\data\search.json")
$h = @{ 'User-Agent' = 'octo-eval'; 'Accept' = 'application/vnd.github+json' }
$all = @{}
if (Test-Path $Out) { (Get-Content $Out -Raw | ConvertFrom-Json) | ForEach-Object { $all[$_.full_name] = $_ } }
foreach ($q in $Queries) {
    Start-Sleep -Seconds 7   # unauthenticated search API: 10 req/min
    try {
        $r = Invoke-RestMethod -Headers $h -TimeoutSec 30 -Uri ("https://api.github.com/search/repositories?q=" + [uri]::EscapeDataString($q) + "&sort=stars&order=desc&per_page=15")
        foreach ($i in $r.items) {
            $all[$i.full_name] = [pscustomobject]@{ full_name = $i.full_name; stars = $i.stargazers_count; forks = $i.forks_count; lang = $i.language; pushed = "$($i.pushed_at)".Substring(0, 10); created = "$($i.created_at)".Substring(0, 10); license = $i.license.spdx_id; issues = $i.open_issues_count; desc = "$($i.description)" -replace '\s+', ' ' }
        }
    } catch { "ERR $q : $($_.Exception.Message)" }
}
New-Item -ItemType Directory -Force (Split-Path $Out) | Out-Null
$all.Values | Sort-Object stars -Descending | ConvertTo-Json -Depth 3 | Out-File $Out -Encoding utf8
$all.Values | Where-Object { $_.stars -ge $MinStars } | Sort-Object stars -Descending | ForEach-Object {
    $d = $_.desc; if ($d.Length -gt 110) { $d = $d.Substring(0, 110) }
    "{0,-42} {1,7} {2,-10} {3} {4}" -f $_.full_name, $_.stars, $_.lang, $_.pushed, $d
}
