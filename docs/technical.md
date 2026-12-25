# PowerLog: technical details

Windows 11 x64 service that logs every press of this PC's physical power button.

User guide (German): [README](../README.md)

**Status:** the pattern below was found with `diagnose` on 2026-12-25 on one PC (Windows 11 build 26300.10251). The installed service then logged 16 of 16 real presses there: single, fast and on the lock screen.

## Commands

| Command | Rights | What it does |
|---|---|---|
| `powerlog install` | administrator | Copies the release EXE to `%ProgramFiles%\PowerLog`, sets up the service and starts it. Also updates an existing one. |
| `powerlog uninstall` | administrator | Removes service and EXE, keeps the logs |
| `powerlog status` | none | State and warnings; exit code 1 if there are warnings |
| `powerlog run` | administrator | Same work in the console, same files. The service must be stopped. |
| `powerlog diagnose` | administrator | The guided test of phase 1 |

The service runs as LocalSystem, starts automatically (not delayed) and is restarted after errors. PowerLog changes no power settings, installs no driver and does not touch Secure Boot or bcdedit.

## What counts as a press

ETW provider Microsoft-Windows-Kernel-Power, event 555 `ExecutePowerAction`, level 4, keyword 0x4, with Reason=0, TriggerFlags=0x83, PowerAction=0, PowerActionFlags=0, MinState=4, RequesterName=System. Tested only with the power button set to "Do nothing". Nothing is debounced.

The session asks Windows for event 555 only. If other IDs arrive anyway, PowerLog drops them and logs `FILTER_INEFFECTIVE`.

## Logs in `%ProgramData%\PowerLog`

Each line is flushed with FlushFileBuffers before the next one is handled. ETW hands over events in batches, about once a second, so a line can appear up to about a second after the press. Its time is that of the event.

- `events.jsonl`: presses only, `{"nr":1,"time":"2026-12-25T12:32:02.794+01:00","event":"POWER_BUTTON_PRESSED"}`. `nr` continues across restarts.
- `unbekannt.jsonl`: every other event 555 with all fields, raw bytes and what did not match
- `dienst.jsonl`: SERVICE_STARTED (`previous_end` is `unexpected` after a crash or power cut), SERVICE_STOPPED, SESSION_STARTED, SESSION_ENDED, SESSION_FAILED, SESSION_REBUILT (with the gap in which presses could not be seen), ORPHAN_SESSION_REMOVED, EVENTS_LOST, FILTER_INEFFECTIVE, WRITE_ERROR, WRITE_RECOVERED
- `installation.json`: Windows build at installation, compared by `status`

`install` restricts this folder: SYSTEM and administrators write, users read. The files are locked against a second writer while PowerLog runs.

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

No event ID is assumed to be the button. Each source's events are grouped by ID and field values and compared with the test windows. The table shows the best pattern per source. Anything outside the expected presses counts as a false alarm. HID offers no loss counter, so its lost events read "nicht messbar" (not measurable).

### Results

Saved in `%ProgramData%\PowerLog\diagnose-<date>\` (change with `--out FOLDER`):

- `bericht.txt`: table and verdict
- `rohdaten.jsonl`: every event received, including raw bytes
- `manifest.txt`: this PC's Kernel-Power event definitions

## Build

Needs Rust (MSVC toolchain) and the Visual Studio C++ Build Tools. Run `cargo build --release` inside the repository root; elsewhere cargo ignores `.cargo/config.toml` and the EXE would need `vcruntime140.dll`. The result is a single file, `target\release\powerlog.exe`.
