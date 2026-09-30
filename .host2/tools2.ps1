$ErrorActionPreference='Continue'
$log='D:\cc-workspace\_setup\tools.log'
function L($m){ "$(Get-Date -f HH:mm:ss) $m" | Add-Content $log }
New-Item -ItemType Directory -Force 'D:\Tools','D:\Program Files','D:\cc-workspace\_setup' | Out-Null
function DL($u,$o){ L "download $u"; Invoke-WebRequest $u -OutFile $o -UseBasicParsing }
$s='D:\cc-workspace\_setup'
$gh=Invoke-RestMethod https://api.github.com/repos/git-for-windows/git/releases/latest
$ga=($gh.assets | ?{$_.name -match '^Git-.*-64-bit\.exe$'} | select -First 1).browser_download_url
DL $ga "$s\git.exe"; Start-Process "$s\git.exe" -ArgumentList '/VERYSILENT','/NORESTART','/SUPPRESSMSGBOXES','/DIR=D:\Program Files\Git' -Wait; L 'git done'
DL 'https://www.python.org/ftp/python/3.12.10/python-3.12.10-amd64.exe' "$s\py.exe"; Start-Process "$s\py.exe" -ArgumentList '/quiet','InstallAllUsers=1','TargetDir=D:\Python312','PrependPath=1' -Wait; L 'python done'
$rv=Invoke-RestMethod https://api.github.com/repos/microsoft/vscode/releases/latest -EA 0
DL 'https://update.code.visualstudio.com/latest/win32-x64-archive/stable' "$s\vscode.zip"; Expand-Archive "$s\vscode.zip" D:\Tools\VSCode -Force; L 'vscode done'
$ra=(Invoke-RestMethod https://api.github.com/repos/BurntSushi/ripgrep/releases/latest).assets | ?{$_.name -match 'x86_64-pc-windows-msvc\.zip$'} | select -First 1
DL $ra.browser_download_url "$s\rg.zip"; Expand-Archive "$s\rg.zip" "$s\rg" -Force; New-Item -ItemType Directory -Force D:\Tools\ripgrep | Out-Null; Copy-Item (Get-ChildItem "$s\rg" -Recurse -Filter rg.exe)[0].FullName D:\Tools\ripgrep\rg.exe -Force; L 'rg done'
$ca=(Invoke-RestMethod https://api.github.com/repos/cli/cli/releases/latest).assets | ?{$_.name -match 'windows_amd64\.zip$'} | select -First 1
DL $ca.browser_download_url "$s\gh.zip"; Expand-Archive "$s\gh.zip" 'D:\Program Files\GitHub CLI' -Force; L 'gh done'
# Node portable + Claude Code
L 'node'
$nv=(Invoke-RestMethod https://nodejs.org/dist/index.json | ?{$_.lts} | select -First 1).version
Invoke-WebRequest "https://nodejs.org/dist/$nv/node-$nv-win-x64.zip" -OutFile D:\cc-workspace\_setup\node.zip -UseBasicParsing
Expand-Archive D:\cc-workspace\_setup\node.zip D:\Tools -Force
if(Test-Path D:\Tools\node){Remove-Item D:\Tools\node -Recurse -Force}; Rename-Item "D:\Tools\node-$nv-win-x64" node
New-Item -ItemType Directory -Force D:\Tools\npm-global,D:\Tools\npm-cache | Out-Null
& D:\Tools\node\npm.cmd config set prefix D:\Tools\npm-global --location=user
& D:\Tools\node\npm.cmd config set cache D:\Tools\npm-cache --location=user
$env:Path="D:\Tools\node;$env:Path"
L 'claude-code'; & D:\Tools\node\npm.cmd install -g '@anthropic-ai/claude-code' 2>&1 | Add-Content $log; L 'claude-code done'
# dotnet SDK
L 'dotnet'; Invoke-WebRequest https://dot.net/v1/dotnet-install.ps1 -OutFile D:\cc-workspace\_setup\dotnet-install.ps1 -UseBasicParsing
& D:\cc-workspace\_setup\dotnet-install.ps1 -Channel 9.0 -InstallDir D:\Tools\dotnet 2>&1 | Add-Content $log; L 'dotnet done'
# JDK
L 'jdk'; Invoke-WebRequest 'https://api.adoptium.net/v3/binary/latest/21/ga/windows/x64/jdk/hotspot/normal/eclipse' -OutFile D:\cc-workspace\_setup\jdk.zip -UseBasicParsing
Expand-Archive D:\cc-workspace\_setup\jdk.zip D:\Tools\jdk-tmp -Force; if(Test-Path D:\Tools\jdk){Remove-Item D:\Tools\jdk -Recurse -Force}; Move-Item (Get-ChildItem D:\Tools\jdk-tmp)[0].FullName D:\Tools\jdk; Remove-Item D:\Tools\jdk-tmp -Recurse -Force; L 'jdk done'
# Machine PATH
$add='D:\Tools\node','D:\Tools\npm-global','D:\Tools\dotnet','D:\Tools\jdk\bin','D:\Program Files\Git\cmd','D:\Program Files\GitHub CLI'
$mp=[Environment]::GetEnvironmentVariable('Path','Machine'); foreach($p in $add){ if($mp -notlike "*$p*"){ $mp="$mp;$p" } }
[Environment]::SetEnvironmentVariable('Path',$mp,'Machine'); [Environment]::SetEnvironmentVariable('DOTNET_ROOT','D:\Tools\dotnet','Machine'); [Environment]::SetEnvironmentVariable('JAVA_HOME','D:\Tools\jdk','Machine')
# VS Build Tools 2022 (MSVC + Windows SDK) -> D:\BuildTools
L 'vsbuildtools'; Invoke-WebRequest https://aka.ms/vs/17/release/vs_BuildTools.exe -OutFile D:\cc-workspace\_setup\vs_BuildTools.exe -UseBasicParsing
$p=Start-Process D:\cc-workspace\_setup\vs_BuildTools.exe -ArgumentList '--quiet','--wait','--norestart','--nocache','--installPath','D:\BuildTools','--add','Microsoft.VisualStudio.Workload.VCTools','--includeRecommended' -PassThru -Wait
L "vsbuildtools exit $($p.ExitCode)"
L 'ALL DONE'
