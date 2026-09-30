# usage: r.ps1 -File script.ps1   (runs a PowerShell script on 2号机 via EncodedCommand, UTF-8 out)
param([string]$File,[string]$Cmd)
if($File){$Cmd=Get-Content $File -Raw -Encoding UTF8}
$pre='[Console]::OutputEncoding=[Text.Encoding]::UTF8;$ProgressPreference="SilentlyContinue";'
$b=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($pre+$Cmd))
& "C:\Program Files\OpenSSH\ssh.exe" -o BatchMode=yes -o ServerAliveInterval=30 fpp@192.168.10.2 "powershell -NoProfile -NonInteractive -EncodedCommand $b" 2>&1 | %{ "$_" }
