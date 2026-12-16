# Best-effort containment for the agent step on a Windows runner.
#   contain.ps1 -Mode snapshot -File <pids.txt>
#   contain.ps1 -Mode stop -File <pids.txt> [-Keep <pid>,<pid>]
# "stop" kills processes that started after the snapshot, in this session, owned by this
# user, except this process, its ancestors and -Keep. If owners cannot be read, it kills
# nothing (never risk killing system services).
param(
  [Parameter(Mandatory)][ValidateSet('snapshot', 'stop')][string]$Mode,
  [Parameter(Mandatory)][string]$File,
  [int[]]$Keep = @()
)
$ErrorActionPreference = 'Stop'

if ($Mode -eq 'snapshot') {
  (Get-Process).Id | Set-Content -Path $File -Encoding ascii
  exit 0
}

$before = @{}
Get-Content -Path $File | ForEach-Object { if ($_ -match '^\d+$') { $before[[int]$_] = $true } }

$procs = @(Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId, Name, SessionId)
$byId = @{}
foreach ($p in $procs) { $byId[[int]$p.ProcessId] = $p }

$protect = @{}
foreach ($k in $Keep) { $protect[$k] = $true }
$cur = $PID
while ($cur -and $byId.ContainsKey($cur) -and -not $protect.ContainsKey($cur)) {
  $protect[$cur] = $true
  $cur = [int]$byId[$cur].ParentProcessId
}

$mySession = $byId[$PID].SessionId
$me = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$owners = @{}
try { Get-Process -IncludeUserName | ForEach-Object { $owners[$_.Id] = $_.UserName } } catch { }
if ($owners.Count -eq 0) {
  Write-Output 'contain: process owners unavailable, nothing stopped'
  exit 0
}

$stopped = 0
foreach ($p in $procs) {
  $id = [int]$p.ProcessId
  if ($before.ContainsKey($id) -or $protect.ContainsKey($id)) { continue }
  if ($p.SessionId -ne $mySession) { continue }
  if ($owners[$id] -ne $me) { continue }
  if ($p.Name -eq 'conhost.exe') { continue }
  try { Stop-Process -Id $id -Force -ErrorAction Stop; $stopped++ } catch { }
}
Write-Output "contain: stopped $stopped stray process(es)"
