Get-Process odt-setup,winget -EA 0 | Stop-Process -Force
Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" | ?{$_.CommandLine -match 'tools.ps1'} | %{ Stop-Process -Id $_.ProcessId -Force }
Remove-Item D:\cc-workspace\_setup\tools.log -EA 0
$r1=Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine='D:\cc-workspace\_setup\odt-setup.exe /configure D:\cc-workspace\_setup\office.xml'}
$r2=Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine='powershell.exe -NoProfile -ExecutionPolicy Bypass -File D:\cc-workspace\_setup\tools2.ps1'}
"$($r1.ReturnValue) $($r2.ReturnValue)"
