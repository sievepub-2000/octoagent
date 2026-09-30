@echo off
C:\Windows\System32\tar.exe -cf - -C D:\cc-workspace --exclude=octoagent/target --exclude=octoagent/.tmp octoagent | "C:\Program Files\OpenSSH\ssh.exe" -o BatchMode=yes -o ServerAliveInterval=30 fpp@192.168.10.2 "C:\Windows\System32\tar.exe -xf - -C D:\cc-workspace" > D:\cc-workspace\octoagent\.host2\xfer.log 2>&1
echo done %errorlevel% >> D:\cc-workspace\octoagent\.host2\xfer.log
