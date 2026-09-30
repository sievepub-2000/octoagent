$d='D:\cc-workspace\_setup'; New-Item -ItemType Directory -Force $d | Out-Null
Invoke-WebRequest https://officecdn.microsoft.com/pr/wsus/setup.exe -OutFile "$d\odt-setup.exe" -UseBasicParsing
@'
<Configuration>
  <Add OfficeClientEdition="64" Channel="PerpetualVL2021">
    <Product ID="ProPlus2021Volume"><Language ID="zh-cn"/><Language ID="en-us"/></Product>
    <Product ID="VisioPro2021Volume"><Language ID="zh-cn"/><Language ID="en-us"/></Product>
    <Product ID="ProjectPro2021Volume"><Language ID="zh-cn"/><Language ID="en-us"/></Product>
  </Add>
  <Display Level="None" AcceptEULA="TRUE"/>
  <Logging Level="Standard" Path="D:-workspace_setupog"/>
  <Property Name="AUTOACTIVATE" Value="0"/>
</Configuration>
'@ | Set-Content "$d\office.xml" -Encoding UTF8

"started"; (Get-Item "$d\odt-setup.exe").Length
New-Item -ItemType Directory -Force "$d\log" | Out-Null
$r=Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine="$d\odt-setup.exe /configure $d\office.xml"}
"launched $($r.ReturnValue)"
