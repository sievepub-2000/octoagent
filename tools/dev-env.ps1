# Dot-source before any octoagent build/test step. Keeps every toolchain, cache and temp dir inside the project.
$OA = 'D:\cc-workspace\octoagent'
$env:TEMP = "$OA\.tmp"; $env:TMP = "$OA\.tmp"
$env:RUSTUP_HOME = "$OA\.tools\rustup"
$env:CARGO_HOME = "$OA\.tools\cargo"
$env:CARGO_TARGET_DIR = "$OA\target"            # one shared target dir for spikes and the workspace
$env:RUSTUP_INIT_SKIP_PATH_CHECK = 'yes'
$env:UV_CACHE_DIR = "$OA\.cache\uv"
$env:UV_PYTHON_INSTALL_DIR = "$OA\.tools\python"
$env:UV_PYTHON_PREFERENCE = 'only-managed'
$env:PYTHONUTF8 = '1'
# rustup/cargo use their own HTTP stack and fail TLS through the TUN path; route them via the local mihomo proxy.
$env:HTTPS_PROXY = 'http://127.0.0.1:7897'; $env:HTTP_PROXY = 'http://127.0.0.1:7897'
$env:NO_PROXY = 'localhost,127.0.0.1,192.168.10.2,2.2.2.2'   # LAN model hosts (2号机 vLLM, 4号机 omlx on the wired link)
$env:Path = "$OA\.tools\cargo\bin;$OA\.tools\uv;$OA\.tools\node;" + $env:Path
New-Item -ItemType Directory -Force $env:TEMP, $env:RUSTUP_HOME, $env:CARGO_HOME | Out-Null
