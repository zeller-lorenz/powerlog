//! `powerlog version`: this EXE and the installed one can differ, so both are shown.

use crate::service::journal::{lines, value};
use crate::service::INSTALLED;
use crate::win::data_dir;

/// `info` is the first line of installation.json, which `uninstall` removes.
fn text(info: Option<&str>) -> String {
    let installed = match info.and_then(|l| Some((value(l, "version")?, value(l, "time")?))) {
        Some((version, time)) => format!("{version} (since {time})"),
        None => "no".into(),
    };
    format!("PowerLog {}\nInstalled: {installed}", env!("CARGO_PKG_VERSION"))
}

pub fn run() -> i32 {
    match data_dir().and_then(|d| lines(&d.join(INSTALLED)).map_err(|e| e.to_string())) {
        Ok(l) => {
            println!("{}", text(l.first().map(String::as_str)));
            0
        }
        Err(e) => {
            eprintln!("ERROR: Installation data is not readable: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_own_and_installed_version() {
        let own = format!("PowerLog {}\n", env!("CARGO_PKG_VERSION"));
        let l = "{\"time\":\"2026-12-25T21:29:17.600+01:00\",\"version\":\"0.4.0\",\"windows_build\":\"1.2\"}";
        assert_eq!(text(Some(l)), own.clone() + "Installed: 0.4.0 (since 2026-12-25T21:29:17.600+01:00)");
        assert_eq!(text(None), own + "Installed: no");
    }
}
