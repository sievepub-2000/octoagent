$ErrorActionPreference='Continue'
$log='D:\cc-workspace\_setup\tools.log'
function L($m){ "$(Get-Date -f HH:mm:ss) $m" | Add-Content $log }
New-Item -ItemType Directory -Force 'D:\Tools','D:\Program Files','D:\cc-workspace\_setup' | Out-Null
$common='--accept-package-agreements --accept-source-agreements --silent --disable-interactivity'
function W($id,$loc){ L "winget $id"; $a=@('install','-e','--id',$id)+$common.Split(' '); if($loc){$a+=@('--location',$loc)}; & winget @a 2>&1 | Add-Content $log; L "winget $id exit $LASTEXITCODE" }
W 'Git.Git' 'D:\Program Files\Git'
W 'Python.Python.3.12' 'D:\Python312'
W 'Microsoft.VisualStudioCode' 'D:\Tools\VSCode'
W 'BurntSushi.ripgrep.MSVC' $null
W 'GitHub.cli' 'D:\Program Files\GitHub CLI'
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
