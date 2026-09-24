# Dot-source before any build/test step: pins every tool cache and temp dir inside D:\cc-workspace\octoagent.
$W = 'D:\cc-workspace\octoagent'
$env:TEMP = "$W\.tmp"; $env:TMP = "$W\.tmp"
$env:UV_CACHE_DIR = "$W\.cache\uv"
$env:UV_PYTHON_INSTALL_DIR = "$W\.tools\python"
$env:UV_TOOL_DIR = "$W\.tools\uv-tools"
$env:UV_PYTHON_PREFERENCE = 'only-managed'
$env:PIP_CACHE_DIR = "$W\.cache\pip"
$env:NLTK_DATA = "$W\.cache\nltk_data"
$env:HF_HOME = "$W\.cache\huggingface"
$env:FASTEMBED_CACHE_PATH = "$W\.cache\fastembed"
$env:MEM0_DIR = "$W\.cache\mem0"
$env:XDG_CACHE_HOME = "$W\.cache\xdg"
$env:APP_DATA_DIRECTORY = "$W\.tmp\presenton-appdata"
$env:npm_config_cache = "$W\.cache\npm"
$env:NUGET_PACKAGES = "$W\.cache\nuget"
$env:DOTNET_CLI_HOME = "$W\.cache\dotnet-home"
$env:DOTNET_CLI_TELEMETRY_OPTOUT = '1'
$env:DOTNET_BUNDLE_EXTRACT_BASE_DIR = "$W\.tmp\dotnet-bundle"
$env:OFFICECLI_SKIP_UPDATE = '1'
$env:PYTHONUTF8 = '1'
$env:ELECTRON_SKIP_BINARY_DOWNLOAD = '1'   # engine tests need no Electron binary
$env:electron_config_cache = "$W\.cache\electron"
$env:PLAYWRIGHT_BROWSERS_PATH = "$W\.cache\ms-playwright"
$env:PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD = '1'
$env:npm_config_update_notifier = 'false'
$env:npm_config_fund = 'false'
$env:npm_config_audit = 'false'
$env:Path = "$W\.tools\node;$W\.tools\uv;$W\.tools\dotnet;" + $env:Path
New-Item -ItemType Directory -Force $env:TEMP, $env:UV_CACHE_DIR, $env:NLTK_DATA, $env:HF_HOME, $env:APP_DATA_DIRECTORY | Out-Null
