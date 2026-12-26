# PowerLog

A Windows service that logs every short press of your PC's power button with date and time. It runs in the background, even while the screen is locked, and needs no driver of its own.

```text
   No.  Date        Time          UTC offset
     1  2026-12-25  12:56:32.730  +01:00
     2  2026-12-25  12:56:34.502  +01:00
     3  2026-12-25  12:56:36.227  +01:00
```

> **Tested on one PC with Windows 11** (build 26300.10251) **and in one virtual machine with Windows 10** (22H2, build 19045.3803), not yet with a real button on Windows 10. PowerLog relies on an internal Windows event that Microsoft makes no promises about. Check it with your own power button after installing and after Windows updates.

## Requirements

- Windows 10 or 11 (x64)
- Administrator rights to install and uninstall
- The power button set to **"Do nothing"** or **"Shut down"**: Control Panel → Power Options → "Choose what the power buttons do". On laptops, set it for battery operation too.

PowerLog never changes this setting. On Windows 10, "Sleep" and "Turn off the display" were counted in the virtual machine too. Hibernate is untested everywhere, the other two on Windows 11; `status` warns about untested settings.

## Install

1. Download `powerlog.exe` from the [release page](https://github.com/zeller-lorenz/powerlog/releases/latest) or [build it yourself](#build-it-yourself). The EXE is not signed, so Windows may show a warning.
2. Open PowerShell **as administrator** and go to the folder with the file, for example:

   ```powershell
   cd "$HOME\Downloads"
   .\powerlog.exe install
   ```

3. Press the power button briefly, wait 5 seconds and check. If it is set to "Shut down", the PC shuts down, so save your work first and check after starting it again.

   ```powershell
   & "C:\Program Files\PowerLog\powerlog.exe" status
   ```

   "Last press" must show the time of your press.

From now on the service starts with Windows. You no longer need the downloaded file. To update, install the new version the same way.

**Only tap the button.** Holding it for about 4 seconds cuts the power.

## Commands

Run them with the full path, for example `& "C:\Program Files\PowerLog\powerlog.exe" list`.

| Command | Administrator | What it does |
|---|---|---|
| `list` | no | Lists all presses |
| `list 10` | no | Lists the last 10 presses |
| `status` | no | Shows whether the service works, the last press and any warnings |
| `version` | no | Shows the version of this EXE and of the installed service |
| `install` | yes | Installs or updates the service |
| `uninstall` | yes | Removes the service and keeps the logs |
| `run` | yes | Does the same as the service, visibly in the console. Stop the service first. |
| `diagnose` | yes | Guided test that shows how this PC reports the power button |

**Export as CSV:**

```powershell
Get-Content "C:\ProgramData\PowerLog\events.jsonl" | ForEach-Object {
  if ($_ -match '"nr":(\d+),"time":"([\d-]+)T([\d:.]+)') {
    [pscustomobject]@{ Nr = [int]$Matches[1]; Date = $Matches[2]; Time = $Matches[3] }
  }
} | Export-Csv "$HOME\Desktop\powerlog.csv" -Delimiter ";" -Encoding utf8 -NoTypeInformation
```

**Follow live** (stop with Ctrl+C):

```powershell
Get-Content "C:\ProgramData\PowerLog\events.jsonl" -Tail 10 -Wait
```

A press shows up after about a second at most. The logged time is still that of the event itself.

## Log files

All logs are in `C:\ProgramData\PowerLog`:

| File | Content |
|---|---|
| `events.jsonl` | Button presses, one line each |
| `service.jsonl` | Service starts and stops, errors, lost events |
| `unknown.jsonl` | Similar events that were not counted as a press |

Before version 0.6.0 the last two were called `dienst.jsonl` and `unbekannt.jsonl`. `install` renames them.

## Uninstall

In PowerShell **as administrator**:

```powershell
& "C:\Program Files\PowerLog\powerlog.exe" uninstall
Remove-Item -Recurse "C:\Program Files\PowerLog"
```

The logs stay. To delete them too (this cannot be undone):

```powershell
Remove-Item -Recurse "C:\ProgramData\PowerLog"
```

## No presses detected?

1. Run `status` and read the warnings.
2. Check that the power button is set to "Do nothing" or "Shut down".
3. Set it to "Do nothing" and start the guided test (as administrator, about 6 minutes):

   ```powershell
   & "C:\Program Files\PowerLog\powerlog.exe" diagnose
   ```

   It shows whether and how this PC reports the button. Some devices report it differently, and PowerLog does not work there.

## Limits

- Presses while the PC is off, asleep or crashed are not logged. That includes the press that turns it on.
- If the power fails right after a press, its entry may be missing.
- The event does not name the button. Another key or Windows function that causes the same pattern would be counted too.

## Build it yourself

You need [Rust](https://rustup.rs) (MSVC) and the Visual Studio C++ Build Tools:

```powershell
git clone https://github.com/zeller-lorenz/powerlog
cd powerlog
cargo build --release
```

The result is `target\release\powerlog.exe`.

Technical details: [docs/technical.md](docs/technical.md)

## License

[MIT](LICENSE)
