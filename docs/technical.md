# PowerLog: technical details

Windows 10 and 11 x64 service that logs every press of this PC's physical power button.

User guide: [README](../README.md)

**Status:** the pattern below was found with `diagnose` on 2026-12-25 on one PC (Windows 11 build 26300.10251). The installed service then logged 16 of 16 real presses there: single, fast and on the lock screen. The pattern for the setting "Shut down" was added in 0.4.0 after a real press and confirmed with a second one.

The pattern for Windows 10 was added in 0.6.1. It comes from a VirtualBox VM (Windows 10 22H2, build 19045.3803) with a simulated ACPI button and is not yet confirmed at a real one.

## Commands

| Command | Rights | What it does |
|---|---|---|
| `powerlog install` | administrator | Copies the release EXE to `%ProgramFiles%\PowerLog`, sets up the service and starts it. Also updates an existing one. |
| `powerlog uninstall` | administrator | Removes service and EXE, keeps the logs |
| `powerlog status` | none | State and warnings; exit code 1 if there are warnings |
| `powerlog list [N]` | none | All presses as a table, or the last N |
| `powerlog version` | none | Version of this EXE and of the installed service |
| `powerlog run` | administrator | Same work in the console, same files. The service must be stopped. |
| `powerlog diagnose` | administrator | The guided test of phase 1 |

The service runs as LocalSystem, starts automatically (not delayed) and is restarted after errors. PowerLog changes no power settings, installs no driver and does not touch Secure Boot or bcdedit.

## What counts as a press

### Windows 11 (event version 1)

ETW provider Microsoft-Windows-Kernel-Power, event 555 `ExecutePowerAction`, level 4, keyword 0x4, with Reason=0, TriggerFlags=0x83, PowerActionFlags=0, MinState=4, RequesterName=System. PowerAction depends on what the power button is set to do:

| Setting | PowerAction | Counted |
|---|---|---|
| Do nothing | 0 | yes |
| Shut down | 6 | yes |
| Sleep, Hibernate, Turn off the display | untested | no, any other value goes to `unknown.jsonl` |

A shutdown from the start menu is requested by winlogon.exe with other values and is not counted. After a press that shuts the PC down, Windows sends that second event as well. Nothing is debounced.

### Windows 10 (event version 0)

The same event without RequesterName: Reason=0, TriggerFlags=0x80 (0x83 is accepted too), PowerActionFlags=0, MinState=2 to 5, sent by process 4 (System). Only MinState=2 was recorded; the range assumes that it depends on the sleep states the PC supports.

| Setting | PowerAction | Counted |
|---|---|---|
| Do nothing | 0 | yes |
| Sleep | 2 | yes |
| Shut down | 6 | yes |
| Turn off the display | 8 | yes |
| Hibernate | not recorded | no |

About 4 seconds after a press that starts sleep, Windows sends a second event with PowerActionFlags=0x80000000. It is not counted.

### Filter

The session asks Windows for event 555 only. If other IDs arrive anyway, PowerLog drops them and logs `FILTER_INEFFECTIVE`.

## Logs in `%ProgramData%\PowerLog`

Each line is flushed with FlushFileBuffers before the next one is handled. ETW hands over events in batches, about once a second, so a line can appear up to about a second after the press. Its time is that of the event.

- `events.jsonl`: presses only, `{"nr":1,"time":"2026-12-25T12:32:02.794+01:00","event":"POWER_BUTTON_PRESSED"}`. `nr` continues across restarts.
- `unknown.jsonl`: every other event 555 with all fields, raw bytes and what did not match
- `service.jsonl`: SERVICE_STARTED (`previous_end` is `unexpected` after a crash or power cut), SERVICE_STOPPED, SESSION_STARTED, SESSION_ENDED, SESSION_FAILED, SESSION_REBUILT (with the gap in which presses could not be seen), ORPHAN_SESSION_REMOVED, EVENTS_LOST, FILTER_INEFFECTIVE, WRITE_ERROR, WRITE_RECOVERED
- `installation.json`: Windows build at installation, compared by `status`

`install`, `run` and `diagnose` restrict this folder: SYSTEM and administrators write, users read. They refuse to continue if they find a symbolic link, junction or hard link in it, because an ordinary user could have planted it before the folder was locked. The files are locked against a second writer while PowerLog runs.

## Diagnose (phase 1)

### Run the test

1. Set the power button to "Do nothing" yourself (`control powercfg.cpl`). The test refuses to start otherwise. PowerLog never changes settings.
2. Open Terminal as administrator and run `powerlog.exe diagnose`.
3. Follow the instructions (about 6 minutes): 10 single presses, 3 fast presses, 3 presses on the lock screen, 2 minutes without a press.

Tap the button briefly. Holding it for about 4 seconds cuts the power.

`powerlog diagnose --list` shows button devices, the current setting and the event manifest. It needs no administrator rights. `powerlog --screenshot FILE.png` saves the same text as a picture for automated build checks. No window opens. `powerlog --self-test FILE.json` checks the parts that work without administrator rights. It never simulates a press and does not test press detection.

### What it listens to

- ETW real-time session on Microsoft-Windows-Kernel-Power, all keywords, highest level
- HID System Control (usage page 0x01, usage 0x80)
- Windows event log "System"

No event ID is assumed to be the button. Each source's events are grouped by ID and field values and compared with the test windows. The table shows the best pattern per source. Anything outside the expected presses counts as a false alarm. HID offers no loss counter, so its lost events read "not measurable".

### Results

Saved in `%ProgramData%\PowerLog\diagnose-<date>\` (change with `--out FOLDER`):

- `report.txt`: table and verdict
- `raw.jsonl`: every event received, including raw bytes
- `manifest.txt`: this PC's Kernel-Power event definitions

## Test in a virtual machine

`tests/vm/button-test.ps1` presses the virtual power button of a VirtualBox VM once for each setting, in throwaway clones, and shows what was logged. Hibernate currently always fails there: the VM powers off before the log can be read. Fast startup is turned off in the clones because the VM does not resume from it.

If Hyper-V is active on the host, give the VM one CPU. Windows setup froze with four.

## Build

Needs Rust (MSVC toolchain) and the Visual Studio C++ Build Tools. Run `cargo build --release` inside the repository root; elsewhere cargo ignores `.cargo/config.toml`. The EXE would then need `vcruntime140.dll` and could load DLLs planted next to it; the config restricts DLL loading to System32. The result is a single file, `target\release\powerlog.exe`.
