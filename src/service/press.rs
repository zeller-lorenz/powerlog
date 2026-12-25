//! Decides whether an event is a press of the power button.
//!
//! The pattern comes from tests at the real button on 2026-12-25 with the power button set to
//! "do nothing" and to "shut down". The two differ in PowerAction. Other settings are untested;
//! their events are kept as unknown. A shutdown from the start menu comes from winlogon.exe.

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
/// Values of the Windows setting for the power button with which this pattern was seen:
/// 0 = do nothing, 3 = shut down.
pub const TESTED_SETTINGS: [u32; 2] = [0, 3];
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
    for (name, want) in NUMBERS {
        if !field(name).and_then(number).is_some_and(|v| want.contains(&v)) {
            out.push(name.into());
        }
    }
    if field(REQUESTER.0) != Some(REQUESTER.1) {
        out.push(REQUESTER.0.into());
    }
    out
}
