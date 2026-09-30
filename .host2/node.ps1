$s='D:\cc-workspace\_setup'
$idx=Invoke-RestMethod https://nodejs.org/dist/index.json
$nv=($idx | ?{$_.lts} | select -First 1).version; "node $nv"
Invoke-WebRequest "https://nodejs.org/dist/$nv/node-$nv-win-x64.zip" -OutFile "$s\node.zip" -UseBasicParsing
if(Test-Path D:\Tools\node){Remove-Item D:\Tools\node -Recurse -Force}
Expand-Archive "$s\node.zip" D:\Tools -Force; Rename-Item "D:\Tools\node-$nv-win-x64" node
New-Item -ItemType Directory -Force D:\Tools\npm-global,D:\Tools\npm-cache | Out-Null
$n='D:\Tools\node\npm.cmd'
& $n config set prefix D:\Tools\npm-global --location=user; & $n config set cache D:\Tools\npm-cache --location=user
$env:Path="D:\Tools\node;$env:Path"
& $n install -g '@anthropic-ai/claude-code' 2>&1 | select -Last 5
& D:\Tools\npm-global\claude.cmd --version
