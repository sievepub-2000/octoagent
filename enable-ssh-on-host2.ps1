# 在 2号机 上用「管理员 PowerShell」运行：安装并启用 OpenSSH Server，写入 3号机公钥，放行 22 端口
$ErrorActionPreference = 'Stop'
$cap = Get-WindowsCapability -Online -Name 'OpenSSH.Server*'
if ($cap.State -ne 'Installed') { Add-WindowsCapability -Online -Name $cap.Name }
Set-Service sshd -StartupType Automatic
Start-Service sshd
$key = 'ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAACAQCoJ0xwNBq7cqccnGyr0/L76tWxoMu0XKaP7dc3GVOt/KSd2hWgCU51H4deCpnwQ8zElXIbAysqy7aCB9qafWeVA35Bjm7qWYyp9jGfJwaH8WxiMS+y3Wx2ig98+d5DGcg/VwWCNYZn4fUvYLWGP0gNa67IXm0IEvsEkAMOvLMqDjysXkls+APvsJQ8raNYTDc1+4wue2a9QvQrvLSp+5q+GkCDAMzyfwwmfm7y0eSco1rD1ZE4uqgmkt5DJxE9XfDhBYLWGiJCCmxNsOXVWVH4VWhyfHMHmud9p5jvPLy/3o9YU1NH4lobud/KyKQ0JQ5smR/SAACPP2+1XH3gYwYBPv1muBzkF+rmiyDimvbZWV1I+JKwTDXhSaHMJ+uZnqW383SAnUyPDvwicCNlo5cYTP9e1ki6Em2GmO86ecOjBFjOMz30jbz+8YWdOXDycWcrWM5WxBmMaAThLiDCQhQAoxQxSc0FWSXnsY9PQVwPBZuBjkI/0Mz/s1Ab2JufLvSJg5jPN6t97FpMFAH86Tj5tNlzlncQ6K6M5njwF/imUVShgw4M2fAUFIV01y9peX8NLo6KvpOKit9b6JsFh1vRU4gnzfDytWp/xmah06YpzgRHSBtJhxGw+W/eNY9WwC6c2NW3suTWVrmtCWsjAepYMuwtnSZTAlB0I/PTHu7vAw== administrator@PC-20260508QVIV'
$f = "$env:ProgramData\ssh\administrators_authorized_keys"
if (-not (Test-Path $f) -or -not (Select-String -Path $f -SimpleMatch $key -Quiet)) { Add-Content -Path $f -Value $key -Encoding ascii }
icacls $f /inheritance:r /grant 'Administrators:F' /grant 'SYSTEM:F' | Out-Null
if (-not (Get-NetFirewallRule -Name 'sshd-in' -ErrorAction SilentlyContinue)) {
  New-NetFirewallRule -Name 'sshd-in' -DisplayName 'OpenSSH Server' -Enabled True -Direction Inbound -Protocol TCP -Action Allow -LocalPort 22 | Out-Null
}
Get-Service sshd | Format-Table Name,Status
ipconfig | findstr IPv4
whoami
