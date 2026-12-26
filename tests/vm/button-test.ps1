<#
Presses the virtual power button of a VirtualBox VM and shows what PowerLog logs.

Every setting of the power button is tested in its own linked clone of a clean snapshot, several
at the same time. The VM itself is never changed; the clones are deleted afterwards.

Needs PowerShell 7 and a VM with guest additions, an administrator account without UAC prompts
and a snapshot taken while the VM was shut down.

  .\button-test.ps1 -Exe ..\..\target\release\powerlog.exe
#>
param(
    [Parameter(Mandatory)][string]$Exe,
    [string]$Vm = 'PowerLog-Win10',
    [string]$Snapshot = 'clean',
    # 0 = do nothing, 1 = sleep, 2 = hibernate, 3 = shut down, 4 = turn off the display
    [ValidateRange(0, 4)][int[]]$Settings = @(0, 1, 2, 3, 4),
    [string]$User = 'tester',
    [string]$Password = 'powerlog',
    [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) "powerlog-vm-$(Get-Date -Format yyyyMMdd-HHmmss)"),
    [int]$Parallel = 3
)
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
$null = New-Item -ItemType Directory -Force $Out

$results = $Settings | ForEach-Object -ThrottleLimit $Parallel -Parallel {
    $setting = $_
    $vb = 'C:\Program Files\Oracle\VirtualBox\VBoxManage.exe'
    $name = "$using:Vm-test-$setting-$([guid]::NewGuid().ToString('N').Substring(0, 6))"
    $dir = Join-Path $using:Out "setting-$setting"
    $null = New-Item -ItemType Directory -Force $dir
    $login = '--username', $using:User, '--password', $using:Password

    function Invoke-Vb {
        $o = & $vb @args 2>&1 | Out-String
        if ($LASTEXITCODE) { throw "VBoxManage $($args[0..1] -join ' '): $o" }
        $o
    }
    function Get-VmState {
        # Fails for a moment while the VM is closing; the callers ask again.
        $o = & $vb showvminfo $name --machinereadable 2>&1 | Out-String
        if ($o -match 'VMState="(\w+)"') { $Matches[1] } else { 'unknown' }
    }
    function Invoke-Guest([string]$Command) {
        $o = & $vb guestcontrol $name @login run --exe 'C:\Windows\System32\cmd.exe' --timeout 20000 `
            --wait-stdout --wait-stderr -- /c $Command 2>&1 | Out-String
        [pscustomobject]@{ Code = $LASTEXITCODE; Text = $o.Trim() }
    }
    function Wait-Until([int]$Seconds, [string]$What, [scriptblock]$Test) {
        $end = (Get-Date).AddSeconds($Seconds)
        while (-not (& $Test)) {
            if ((Get-Date) -gt $end) { throw "Timeout: $What" }
            Start-Sleep -Milliseconds 1000
        }
    }

    # Keeps the last readable copy, because a resumed VM may not come back from hibernation.
    function Save-Logs {
        foreach ($f in 'events', 'unknown', 'service') {
            $g = Invoke-Guest "type C:\ProgramData\PowerLog\$f.jsonl"
            if (-not $g.Code -and $g.Text -notlike '*VBoxManage*') { $g.Text | Set-Content "$dir\$f.jsonl" }
        }
    }
    function Get-Count([string]$File) {
        @(Get-Content "$dir\$File.jsonl" -ErrorAction Ignore | Where-Object { $_ -like '{*' }).Count
    }
    function Restart-Guest {
        Wait-Until 120 'VM powers off' { (Get-VmState) -eq 'poweroff' }
        Start-Sleep 2 # the session lock is released a moment later
        $null = Invoke-Vb startvm $name --type headless
        Wait-Until 180 'guest is back' { (Get-VmState) -eq 'running' -and (Invoke-Guest 'echo up').Text -eq 'up' }
    }

    $r = [ordered]@{ Setting = $setting; Presses = $null; Unknown = $null; After = $null; Error = $null }
    $created = $false
    try {
        $null = Invoke-Vb clonevm $using:Vm --snapshot $using:Snapshot --options link --name $name --register
        $created = $true
        $null = Invoke-Vb startvm $name --type headless
        Wait-Until 240 'guest is up' { (Get-VmState) -eq 'running' -and (Invoke-Guest 'echo up').Text -eq 'up' }

        $null = Invoke-Vb guestcontrol $name @login copyto $using:Exe 'C:\Users\Public\powerlog.exe'
        $i = Invoke-Guest 'C:\Users\Public\powerlog.exe install'
        $i.Text | Set-Content "$dir\install.txt"
        if ($i.Code) { throw "install failed: $($i.Text)" }
        # Fast startup would resume the VM from a hibernation image, which breaks its display driver.
        $hibernate = $setting -eq 2 ? 'on' : 'off'
        $p = Invoke-Guest ("powercfg /hibernate $hibernate & powercfg /setacvalueindex scheme_current sub_buttons pbuttonaction $setting" +
            " && powercfg /setdcvalueindex scheme_current sub_buttons pbuttonaction $setting && powercfg /setactive scheme_current")
        if ($p.Code) { throw "powercfg failed: $($p.Text)" }
        Start-Sleep 3

        $null = Invoke-Vb controlvm $name acpipowerbutton
        # ETW hands over events about once a second.
        $end = (Get-Date).AddSeconds(12)
        while ((Get-Date) -lt $end -and (Get-VmState) -eq 'running') { Save-Logs; Start-Sleep -Milliseconds 300 }
        if ($setting -in 2, 3) { Wait-Until 120 'VM powers off' { (Get-VmState) -eq 'poweroff' } }
        $r.After = Get-VmState
        if ($r.After -eq 'paused') {
            $null = Invoke-Vb controlvm $name resume
            $null = Invoke-Vb controlvm $name keyboardputscancode 39 b9
            Wait-Until 60 'guest is back' { (Get-VmState) -eq 'running' -and (Invoke-Guest 'echo up').Text -eq 'up' }
        } elseif ($setting -eq 3) {
            Restart-Guest
        } elseif ($setting -eq 0) {
            # Counter-check: a shutdown without the button must not be counted.
            $null = Invoke-Guest 'shutdown /s /t 0'
            Restart-Guest
        }
        if ($setting -ne 2) {
            Save-Logs
            (Invoke-Guest 'C:\PROGRA~1\PowerLog\powerlog.exe status').Text | Set-Content "$dir\status.txt"
        }
        $r.Presses = Get-Count events
        $r.Unknown = Get-Count unknown
    } catch {
        $r.Error = "$_".Trim()
    } finally {
        if ($created) {
            if ((Get-VmState) -ne 'poweroff') { & $vb controlvm $name poweroff 2>&1 | Out-Null; Start-Sleep 3 }
            & $vb unregistervm $name --delete 2>&1 | Out-Null
            if ($LASTEXITCODE) { Write-Warning "Clone $name could not be deleted" }
        }
    }
    [pscustomobject]$r
}
$results = $results | Sort-Object Setting
$results | Format-Table -AutoSize -Wrap | Out-String | Write-Host
Write-Host "Logs: $Out"
# Exactly one press must have been counted for each setting.
exit [int][bool]($results | Where-Object { $_.Error -or $_.Presses -ne 1 })
