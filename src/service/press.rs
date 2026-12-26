//! Decides whether an event is a press of the power button.
//!
//! The pattern comes from tests at the real button on 2026-12-25 with the power button set to
//! "do nothing" and to "shut down". The two differ in PowerAction. Other settings are untested;
//! their events are kept as unknown. A shutdown from the start menu comes from winlogon.exe.
//!
//! Windows 10 sends version 0 of the event, without RequesterName and with other flags. That
//! pattern comes from a virtual machine (build 19045.3803) on 2026-12-26, not from a real button.

use windows_sys::Win32::System::Diagnostics::Etw::EVENT_HEADER;

use crate::etw::{Decoded, KERNEL_POWER};
use crate::win::guid_eq;

pub const EVENT_ID: u16 = 555;
const KEYWORD: u64 = 0x4;
const LEVEL: u8 = 4;
const NUMBERS: [(&str, &[u64]); 5] = [
    ("Reason", &[0]),
    ("TriggerFlags", &[0x83]),
    // 0 = do nothing, 6 = shut down and power off
    ("PowerAction", &[0, 6]),
    ("PowerActionFlags", &[0]),
    ("MinState", &[4]),
];
/// Version 0 of the event (Windows 10).
const NUMBERS_V0: [(&str, &[u64]); 5] = [
    ("Reason", &[0]),
    // 0x80 was seen; 0x83 is what version 1 carries for the same press.
    ("TriggerFlags", &[0x80, 0x83]),
    // 0 = do nothing, 2 = sleep, 6 = shut down and power off, 8 = turn off the display
    ("PowerAction", &[0, 2, 6, 8]),
    // Going to sleep causes a second event with 0x80000000, which is not a press.
    ("PowerActionFlags", &[0]),
    // A sleep state (S1 to S4); assumed to depend on which ones the PC supports.
    ("MinState", &[2, 3, 4, 5]),
];
/// Version 0 does not name the requester; the kernel itself has this process ID.
const SYSTEM_PID: u32 = 4;
/// Whether a press was seen and counted with this value of the Windows setting for the power
/// button: 0 = do nothing, 1 = sleep, 3 = shut down, 4 = turn off the display.
pub fn tested(setting: u32, windows_build: Option<&str>) -> bool {
    let build = windows_build.and_then(|b| b.split('.').next()?.parse::<u32>().ok());
    match build {
        Some(b) if b < 22000 => [0, 1, 3, 4].contains(&setting), // Windows 10
        _ => [0, 3].contains(&setting),
    }
}
const REQUESTER: (&str, &str) = ("RequesterName", "System");

fn number(s: &str) -> Option<u64> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => s.parse().ok(),
    }
}

/// What does not fit the pattern. Empty means: this is a press.
pub fn mismatches(h: &EVENT_HEADER, d: &Decoded) -> Vec<String> {
    let mut out = Vec::new();
    let e = &h.EventDescriptor;
    if !guid_eq(&h.ProviderId, &KERNEL_POWER) {
        out.push("Provider".into());
    }
    if e.Id != EVENT_ID {
        out.push("ID".into());
    }
    if e.Level != LEVEL {
        out.push("Level".into());
    }
    if e.Keyword & KEYWORD == 0 {
        out.push("Keyword".into());
    }
    if !d.complete {
        out.push("not fully decoded".into());
    }
    let field = |name: &str| d.fields.iter().find(|f| f.name == name).map(|f| f.value.as_str());
    let v0 = e.Version == 0;
    for (name, want) in if v0 { NUMBERS_V0 } else { NUMBERS } {
        if !field(name).and_then(number).is_some_and(|v| want.contains(&v)) {
            out.push(name.into());
        }
    }
    if v0 {
        if h.ProcessId != SYSTEM_PID {
            out.push("ProcessId".into());
        }
    } else if field(REQUESTER.0) != Some(REQUESTER.1) {
        out.push(REQUESTER.0.into());
    }
    out
}
