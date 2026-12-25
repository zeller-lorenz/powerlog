//! The Windows service: running under the service manager, `run`, `install` and `uninstall`.

pub mod engine;
pub mod journal;
pub mod press;

use std::ffi::c_void;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1,
    SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, ACL, DACL_SECURITY_INFORMATION,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
};
use windows_sys::Win32::System::Services::*;

use crate::commands::status;
use crate::etw;
use crate::win::*;
use engine::{In, Writer};

pub const NAME: &str = "PowerLog";
/// Argument with which the service manager starts the EXE.
pub const ARG: &str = "service";
pub const INSTALLED: &str = "installation.json";
const EXE: &str = "powerlog.exe";
/// Standard right DELETE; windows-sys files it under the file system constants.
const DELETE: u32 = 0x0001_0000;

// ---------------------------------------------------------------- under the service manager

static STOP: OnceLock<Sender<In>> = OnceLock::new();
static HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

fn report(state: u32, wait_ms: u32, error: u32) {
    let accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let s = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: error,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_ms,
    };
    unsafe { SetServiceStatus(HANDLE.load(Ordering::SeqCst), &s) };
}

unsafe extern "system" fn on_control(
    control: u32,
    _: u32,
    _: *mut c_void,
    _: *mut c_void,
) -> u32 {
    let reason = match control {
        SERVICE_CONTROL_STOP => "stop_requested",
        SERVICE_CONTROL_SHUTDOWN => "windows_shutdown",
        SERVICE_CONTROL_INTERROGATE => return NO_ERROR,
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    };
    report(SERVICE_STOP_PENDING, 15_000, 0);
    if let Some(tx) = STOP.get() {
        let _ = tx.send(In::Stop(reason));
    }
    NO_ERROR
}

unsafe extern "system" fn service_main(_: u32, _: *mut *mut u16) {
    let name = wide(NAME);
    let (tx, rx) = channel();
    let _ = STOP.set(tx.clone());
    let h = RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(on_control), null());
    if h.is_null() {
        return;
    }
    HANDLE.store(h, Ordering::SeqCst);
    // A dead thread in a living process would go unnoticed. Ending the process makes the
    // service manager start it again.
    std::panic::set_hook(Box::new(|_| std::process::abort()));
    report(SERVICE_START_PENDING, 10_000, 0);
    let opened = data_dir()
        .map_err(|_| ERROR_PATH_NOT_FOUND)
        .and_then(|d| match Writer::open(&d, false) {
            Ok(w) => Ok((d, w)),
            Err(e) => Err(e.raw_os_error().map_or(ERROR_WRITE_FAULT, |c| c as u32)),
        });
    match opened {
        Ok((dir, mut w)) => {
            report(SERVICE_RUNNING, 0, 0);
            engine::run(&dir, "service", &tx, &rx, &mut w);
            drop(w);
            report(SERVICE_STOPPED, 0, 0);
        }
        // With an error code, the service manager applies the restart rule.
        Err(code) => report(SERVICE_STOPPED, 0, code),
    }
}

pub fn run_as_service() -> i32 {
    let mut name = wide(NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW { lpServiceName: null_mut(), lpServiceProc: None },
    ];
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        eprintln!("\"{ARG}\" is only called by the Windows service manager. For testing: powerlog run");
        return 1;
    }
    0
}

// ---------------------------------------------------------------- run

fn need_admin(command: &str) -> bool {
    if is_elevated() {
        return false;
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| EXE.into());
    eprintln!("This needs administrator rights. In a terminal as administrator:");
    eprintln!("  & \"{}\" {command}", exe.display());
    true
}

fn fail(what: &str, e: impl std::fmt::Display) -> i32 {
    eprintln!("ERROR: {what}: {e}");
    1
}

pub fn run_console() -> i32 {
    if need_admin("run") {
        return 1;
    }
    let dir = match secure_data_dir() {
        Ok(d) => d,
        Err(e) => return fail("Data folder", e),
    };
    let mut w = match Writer::open(&dir, true) {
        Ok(w) => w,
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
            eprintln!("Another PowerLog is writing to {}, probably the service.", dir.display());
            eprintln!("To test in the console, first run: Stop-Service {NAME}");
            return 1;
        }
        Err(e) => return fail("Opening the logs", e),
    };
    catch_ctrl_c();
    let _quick = NoQuickEdit::new();
    println!("PowerLog is running in the console. It writes to the same files as the service:");
    println!("  {}", dir.display());
    println!("Stop with Ctrl+C.\n");
    let (tx, rx) = channel();
    let t = tx.clone();
    std::thread::spawn(move || {
        while !aborted() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = t.send(In::Stop("console_closed"));
    });
    engine::run(&dir, "console", &tx, &rx, &mut w);
    mark_clean();
    0
}

// ---------------------------------------------------------------- service manager access

pub struct Sc(SC_HANDLE);

impl Drop for Sc {
    fn drop(&mut self) {
        unsafe { CloseServiceHandle(self.0) };
    }
}

fn checked(h: SC_HANDLE) -> Result<Sc, u32> {
    if h.is_null() {
        Err(unsafe { GetLastError() })
    } else {
        Ok(Sc(h))
    }
}

fn ok(r: i32) -> Result<(), u32> {
    if r == 0 {
        Err(unsafe { GetLastError() })
    } else {
        Ok(())
    }
}

fn manager(access: u32) -> Result<Sc, u32> {
    checked(unsafe { OpenSCManagerW(null(), null(), access) })
}

/// `None` if the service is not installed.
fn open(access: u32) -> Result<Option<Sc>, u32> {
    let m = manager(SC_MANAGER_CONNECT)?;
    match checked(unsafe { OpenServiceW(m.0, wide(NAME).as_ptr(), access) }) {
        Ok(s) => Ok(Some(s)),
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Sc {
    fn query(&self) -> Result<SERVICE_STATUS_PROCESS, u32> {
        unsafe {
            let mut s: SERVICE_STATUS_PROCESS = std::mem::zeroed();
            let mut n = 0;
            let size = std::mem::size_of_val(&s) as u32;
            ok(QueryServiceStatusEx(self.0, SC_STATUS_PROCESS_INFO, &mut s as *mut _ as *mut u8, size, &mut n))?;
            Ok(s)
        }
    }

    fn wait_for(&self, state: u32, limit: Duration) -> Result<(), String> {
        let t = Instant::now();
        loop {
            let s = self.query().map_err(err_text)?;
            if s.dwCurrentState == state {
                return Ok(());
            }
            if state == SERVICE_RUNNING && s.dwCurrentState == SERVICE_STOPPED {
                return Err(format!("stopped with error {}: {}", s.dwWin32ExitCode, err_text(s.dwWin32ExitCode)));
            }
            if t.elapsed() > limit {
                return Err("timed out".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn stop(&self) -> Result<(), String> {
        let mut s: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        match ok(unsafe { ControlService(self.0, SERVICE_CONTROL_STOP, &mut s) }) {
            Ok(()) | Err(ERROR_SERVICE_CANNOT_ACCEPT_CTRL) => {}
            Err(ERROR_SERVICE_NOT_ACTIVE) => return Ok(()),
            Err(e) => return Err(err_text(e)),
        }
        self.wait_for(SERVICE_STOPPED, Duration::from_secs(30))
    }

    fn start(&self) -> Result<(), String> {
        match ok(unsafe { StartServiceW(self.0, 0, null()) }) {
            Ok(()) | Err(ERROR_SERVICE_ALREADY_RUNNING) => {}
            Err(e) => return Err(err_text(e)),
        }
        self.wait_for(SERVICE_RUNNING, Duration::from_secs(20))
    }

    fn set(&self, what: u32, info: *const c_void) -> Result<(), u32> {
        ok(unsafe { ChangeServiceConfig2W(self.0, what, info) })
    }

    /// Description, no delayed start, restart after errors.
    fn configure(&self) -> Result<(), u32> {
        let mut text = wide("Logs every press of this PC's power button.");
        let d = SERVICE_DESCRIPTIONW { lpDescription: text.as_mut_ptr() };
        self.set(SERVICE_CONFIG_DESCRIPTION, &d as *const _ as *const c_void)?;
        let d = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: 0 };
        self.set(SERVICE_CONFIG_DELAYED_AUTO_START_INFO, &d as *const _ as *const c_void)?;
        let restart = |ms| SC_ACTION { Type: SC_ACTION_RESTART, Delay: ms };
        // Windows repeats the last entry for all further errors.
        let mut actions = [restart(1_000), restart(5_000), restart(60_000)];
        let f = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: null_mut(),
            lpCommand: null_mut(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        self.set(SERVICE_CONFIG_FAILURE_ACTIONS, &f as *const _ as *const c_void)?;
        // Also when the service ends itself with an error code, not only after a crash.
        let f = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
        self.set(SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, &f as *const _ as *const c_void)
    }
}

pub enum State {
    Missing,
    Running(u32),
    Other(&'static str),
}

pub fn state() -> Result<State, String> {
    let Some(s) = open(SERVICE_QUERY_STATUS).map_err(err_text)? else {
        return Ok(State::Missing);
    };
    let q = s.query().map_err(err_text)?;
    Ok(match q.dwCurrentState {
        SERVICE_RUNNING => State::Running(q.dwProcessId),
        SERVICE_STOPPED => State::Other("stopped"),
        SERVICE_START_PENDING => State::Other("starting"),
        SERVICE_STOP_PENDING => State::Other("stopping"),
        _ => State::Other("paused"),
    })
}

// ---------------------------------------------------------------- install, uninstall

/// Creates %ProgramData%\PowerLog if needed and makes it safe to write to with high rights.
///
/// By default every user may create files in ProgramData. So before the folder is locked, someone
/// could have put links there that lead to other files, or own a log file and change it later.
pub fn secure_data_dir() -> Result<PathBuf, String> {
    let dir = data_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Creating the data folder: {e}"))?;
    // Before: changing rights must not reach other files through a link.
    refuse_links(&dir)?;
    protect(&dir)?;
    // After: from here on no ordinary user can add one, so this result stays true.
    refuse_links(&dir)?;
    let old = OLD_LOGS.map(|(old, _)| old);
    for f in [engine::PRESSES, engine::UNKNOWN, engine::SERVICE, INSTALLED].into_iter().chain(old) {
        let p = dir.join(f);
        if p.exists() {
            protect(&p)?;
        }
    }
    Ok(dir)
}

/// Fails if the folder itself or anything in it is a symbolic link, junction or hard link.
fn refuse_links(path: &Path) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let refused = || {
        Err(format!("{} is a link. Stopped for security reasons, please check and remove it.", path.display()))
    };
    let meta = std::fs::symlink_metadata(path).map_err(err)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return refused();
    }
    if meta.is_dir() {
        for e in std::fs::read_dir(path).map_err(err)? {
            refuse_links(&e.map_err(err)?.path())?;
        }
        return Ok(());
    }
    let f = std::fs::File::open(path).map_err(err)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    if info.nNumberOfLinks != 1 {
        return refused();
    }
    Ok(())
}

/// Only SYSTEM and administrators may write, users may read; the owner is the administrators.
fn protect(path: &Path) -> Result<(), String> {
    let failed = |e: String| format!("Securing {}: {e}", path.display());
    let sddl = wide("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)");
    unsafe {
        let mut sd: *mut c_void = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut()) == 0 {
            return Err(failed(last_err()));
        }
        let (mut dacl, mut owner): (*mut ACL, _) = (null_mut(), null_mut());
        let (mut present, mut defaulted) = (0, 0);
        GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted);
        GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted);
        let r = if present == 0 || dacl.is_null() || owner.is_null() {
            ERROR_INVALID_SECURITY_DESCR
        } else {
            SetNamedSecurityInfoW(
                wide(&path.to_string_lossy()).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                owner,
                null_mut(),
                dacl,
                null(),
            )
        };
        LocalFree(sd);
        if r != 0 {
            return Err(failed(err_text(r)));
        }
    }
    Ok(())
}

/// Log names before version 0.6.0 and what they are called now.
const OLD_LOGS: [(&str, &str); 2] =
    [("dienst.jsonl", engine::SERVICE), ("unbekannt.jsonl", engine::UNKNOWN)];

/// Never overwrites a log: if both names exist, the old file stays as it is.
fn rename_old_logs(dir: &Path) {
    for (old, new) in OLD_LOGS {
        let (from, to) = (dir.join(old), dir.join(new));
        if !from.exists() {
            continue;
        }
        if to.exists() {
            println!("Kept {old}, because {new} already exists");
            continue;
        }
        match patiently(|| std::fs::rename(&from, &to)) {
            Ok(()) => println!("Renamed {old} to {new}"),
            Err(e) => println!("WARNING: Cannot rename {old} to {new}: {e}"),
        }
    }
}

/// The process may live on for a moment after the service has reported "stopped".
fn patiently<T>(f: impl Fn() -> std::io::Result<T>) -> std::io::Result<T> {
    let t = Instant::now();
    loop {
        match f() {
            Err(e) if t.elapsed() < Duration::from_secs(10)
                && matches!(e.raw_os_error().map(|c| c as u32), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)) =>
            {
                std::thread::sleep(Duration::from_millis(200))
            }
            r => return r,
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

pub fn install() -> i32 {
    if cfg!(debug_assertions) {
        eprintln!("This is a debug build. Please use the release EXE from target\\release.");
        return 1;
    }
    if need_admin("install") {
        return 1;
    }
    match try_install() {
        Ok(()) => {
            println!("\nNow press the power button to check that the service detects it.\n");
            // The session starts right after the service reports "running".
            std::thread::sleep(Duration::from_secs(2));
            status::run();
            0
        }
        Err(e) => {
            eprintln!("ERROR: {e}");
            1
        }
    }
}

fn try_install() -> Result<(), String> {
    let step = |what: &'static str| move |e: String| format!("{what}: {e}");
    let io = |what: &'static str| move |e: std::io::Error| format!("{what}: {e}");
    let sc = |what: &'static str| move |e: u32| format!("{what}: {} (error {e})", err_text(e));

    let data = secure_data_dir()?;
    println!("Data folder secured: {}", data.display());

    let dir = program_dir()?;
    let target: PathBuf = dir.join(EXE);
    let source = std::env::current_exe().map_err(io("Finding this EXE"))?;
    let in_place = same_file(&source, &target);
    let fresh = dir.join("powerlog.exe.new");
    if !in_place {
        std::fs::create_dir_all(&dir).map_err(io("Creating the program folder"))?;
        std::fs::copy(&source, &fresh).map_err(io("Copying the EXE"))?;
    }

    let access = SERVICE_QUERY_STATUS | SERVICE_CHANGE_CONFIG | SERVICE_START | SERVICE_STOP;
    let old = open(access).map_err(sc("Opening the service"))?;
    if let Some(s) = &old {
        s.stop().map_err(step("Stopping the running service"))?;
        println!("Existing service stopped, updating it");
    }
    if !in_place {
        if let Err(e) = patiently(|| std::fs::rename(&fresh, &target)) {
            let _ = std::fs::remove_file(&fresh);
            if let Some(s) = &old {
                let _ = s.start(); // better the old version than none
            }
            return Err(format!("Replacing the EXE: {e}"));
        }
        println!("Copied to {}", target.display());
    }
    etw::stop_by_name(&etw::SERVICE_BEFORE_0_6); // only there if that version had crashed
    rename_old_logs(&data);

    let (name, title) = (wide(NAME), wide("PowerLog"));
    let command = wide(&format!("\"{}\" {ARG}", target.display()));
    let service = match old {
        Some(s) => {
            ok(unsafe {
                ChangeServiceConfigW(
                    s.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    command.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    wide("LocalSystem").as_ptr(),
                    null(),
                    title.as_ptr(),
                )
            })
            .map_err(sc("Changing the service"))?;
            s
        }
        None => {
            let m = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE).map_err(sc("Service manager"))?;
            checked(unsafe {
                CreateServiceW(
                    m.0,
                    name.as_ptr(),
                    title.as_ptr(),
                    access,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    command.as_ptr(),
                    null(),
                    null_mut(),
                    null(),
                    null(), // LocalSystem
                    null(),
                )
            })
            .map_err(sc("Creating the service"))?
        }
    };
    service.configure().map_err(sc("Configuring the service"))?;
    println!("Service \"{NAME}\" set up: LocalSystem, automatic start, restart after errors");

    let build = windows_build().ok_or("The Windows build is not readable")?;
    let info = format!(
        "{{\"time\":{},\"version\":\"{}\",\"windows_build\":{}}}\n",
        js(&fmt_time(now())),
        env!("CARGO_PKG_VERSION"),
        js(&build)
    );
    std::fs::write(data.join(INSTALLED), info).map_err(io("Saving the installation data"))?;
    println!("Saved Windows build {build} for comparison");

    service.start().map_err(step("Starting the service"))?;
    println!("Service started");
    Ok(())
}

pub fn uninstall() -> i32 {
    if need_admin("uninstall") {
        return 1;
    }
    let mut code = 0;
    match open(SERVICE_QUERY_STATUS | SERVICE_STOP | DELETE) {
        Ok(Some(s)) => {
            if let Err(e) = s.stop() {
                return fail("Stopping the service", e);
            }
            if let Err(e) = ok(unsafe { DeleteService(s.0) }) {
                return fail("Removing the service", err_text(e));
            }
            println!("Service stopped and removed");
        }
        Ok(None) => println!("The service was not installed"),
        Err(e) => return fail("Opening the service", err_text(e)),
    }
    // Only left over if the service had crashed. `run` uses the same name and holds the log open.
    if etw::exists(&etw::SERVICE) == Ok(true) {
        let in_use = data_dir().is_ok_and(|d| {
            d.join(engine::PRESSES).exists()
                && std::fs::OpenOptions::new().write(true).open(d.join(engine::PRESSES)).is_err()
        });
        if in_use {
            println!("ETW session kept: PowerLog is still running in a console");
        } else if etw::stop_by_name(&etw::SERVICE) == 0 {
            println!("Stopped a leftover ETW session");
        }
    }
    if let Ok(dir) = program_dir() {
        let exe = dir.join(EXE);
        if std::env::current_exe().is_ok_and(|me| same_file(&me, &exe)) {
            println!("The running EXE cannot delete itself. Afterwards please run:");
            println!("  Remove-Item -Recurse -LiteralPath \"{}\"", dir.display());
        } else if exe.exists() {
            match patiently(|| std::fs::remove_file(&exe)) {
                Ok(()) => {
                    let _ = std::fs::remove_dir(&dir); // only if nothing else is in it
                    println!("Deleted: {}", exe.display());
                }
                Err(e) => code = fail("Deleting the EXE", e),
            }
        }
    }
    if let Ok(d) = data_dir() {
        let _ = std::fs::remove_file(d.join(INSTALLED));
        println!("The logs stay in {}", d.display());
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_logs_are_renamed_but_never_overwrite() {
        let d = std::env::temp_dir().join(format!("powerlog-rename-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for (f, text) in [("dienst.jsonl", "a"), ("unbekannt.jsonl", "old"), ("unknown.jsonl", "new")] {
            std::fs::write(d.join(f), text).unwrap();
        }
        rename_old_logs(&d);
        rename_old_logs(&d); // a second update changes nothing
        let read = |f: &str| std::fs::read_to_string(d.join(f)).ok();
        assert_eq!((read("service.jsonl").as_deref(), read("dienst.jsonl")), (Some("a"), None));
        assert_eq!(read("unbekannt.jsonl").as_deref(), Some("old"));
        assert_eq!(read("unknown.jsonl").as_deref(), Some("new"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn planted_links_are_refused() {
        let base = std::env::temp_dir().join(format!("powerlog-links-{}", std::process::id()));
        let (data, other) = (base.join("data"), base.join("other"));
        std::fs::create_dir_all(data.join("diagnose-x")).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(data.join("events.jsonl"), "x").unwrap();
        std::fs::write(data.join("diagnose-x/report.txt"), "x").unwrap();
        std::fs::write(other.join("victim"), "x").unwrap();
        assert_eq!(refuse_links(&data), Ok(()));

        let hard = data.join("unknown.jsonl");
        std::fs::hard_link(other.join("victim"), &hard).unwrap();
        assert!(refuse_links(&data).unwrap_err().contains("unknown.jsonl is a link"));
        std::fs::remove_file(&hard).unwrap();

        // A junction, which any user may create, one level down.
        let junction = data.join("diagnose-x").join("j");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&junction, &other])
            .output()
            .unwrap();
        assert!(made.status.success());
        assert!(refuse_links(&data).unwrap_err().contains("is a link"));
        assert!(refuse_links(&junction).is_err());
        std::fs::remove_dir(&junction).unwrap();

        assert_eq!(refuse_links(&data), Ok(()));
        std::fs::remove_dir_all(&base).unwrap();
    }
}
