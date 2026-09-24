# Dot-source to point the coding sub-agent at 4号机 omlx (2号机 192.168.10.2 offline since 2026-09-25).
$env:OA_SUB_API = 'http://2.2.2.2:8000/v1'
$env:OA_SUB_MODEL = 'qwen38-flash-next'
$env:OA_SUB_KEY = '0529e3b5564234766f5feafea96c17ef'
$env:OA_SUB_NO_THINK = '1'
$env:NO_PROXY += ',2.2.2.2'
