//! `powerlog --self-test FILE`: checks what works without administrator rights and without
//! a button press. It never simulates a press and says nothing about press detection.

use std::path::Path;
use std::sync::mpsc::channel;
use std::time::Duration;

use crate::win::js;
use crate::diagnose::{hid, syslog};
use crate::{etw, inventory};

pub fn run(path: &Path) -> i32 {
    let mut steps: Vec<(&str, bool, String)> = Vec::new();

    let found = inventory::buttons();
    steps.push(("devices", !found.is_empty(), format!("{} button devices found", found.len())));

    let ac = inventory::power_button_setting().ac;
    steps.push(("setting", ac.is_some(), format!("power button action: {}", inventory::action_name(ac))));

    steps.push(match etw::manifest() {
        Ok(m) => ("manifest", !m.is_empty(), format!("{} Kernel-Power event definitions read", m.len())),
        Err(e) => ("manifest", false, e),
    });

    let (tx, _rx) = channel();
    let devs = hid::devices();
    let l = hid::Listener::start(&devs, tx.clone());
    let open = l.open;
    std::thread::sleep(Duration::from_millis(300));
    let errors = l.stop();
    steps.push((
        "hid",
        open == devs.len() && errors.is_empty(),
        format!("{open} of {} System Control devices opened and closed {}", devs.len(), errors.join("; ")),
    ));

    steps.push(match syslog::Listener::start(tx).map(|l| l.stop()) {
        Ok(None) => ("system-log", true, "subscribed and unsubscribed".into()),
        Ok(Some(e)) | Err(e) => ("system-log", false, e),
    });

    // Not measured here, so not reported as passed.
    steps.push((
        "etw-session",
        false,
        "not checked: needs administrator rights, runs in `powerlog diagnose`".into(),
    ));
    steps.push((
        "press-detection",
        false,
        "not checked: only the person's test at the real button can show this".into(),
    ));
    for s in ["move", "act", "hud"] {
        steps.push((s, false, "not applicable: PowerLog is a console tool, not a game".into()));
    }

    let rows: Vec<String> = steps
        .iter()
        .map(|(s, ok, d)| format!("    {{\"step\": {}, \"passed\": {ok}, \"detail\": {}}}", js(s), js(d.trim())))
        .collect();
    let json = format!("{{\n  \"version\": 1,\n  \"steps\": [\n{}\n  ]\n}}\n", rows.join(",\n"));
    print!("{json}");
    match std::fs::write(path, json) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("Cannot save the report: {e}");
            1
        }
    }
}
