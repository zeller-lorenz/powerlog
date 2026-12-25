//! Small Windows helpers: strings, time, JSON, console, session state.

use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows_sys::core::{BOOL, GUID};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, SYSTEMTIME};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Console::{
    FlushConsoleInputBuffer, GetConsoleMode, GetStdHandle, SetConsoleCtrlHandler, SetConsoleMode,
    CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_EXTENDED_FLAGS, ENABLE_QUICK_EDIT_MODE,
    STD_INPUT_HANDLE,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
};
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows_sys::Win32::Globalization::{SetProcessPreferredUILanguages, MUI_LANGUAGE_NAME};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTimeEx};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles, SHGetKnownFolderPath};

/// One second in FILETIME units (100 ns).
pub const SEC: i64 = 10_000_000;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

/// # Safety
/// `p` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe fn from_pwstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

pub fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

pub fn guid_str(g: &GUID) -> String {
    let d = g.data4;
    format!(
        "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        g.data1, g.data2, g.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
    )
}

pub fn err_text(code: u32) -> String {
    std::io::Error::from_raw_os_error(code as i32).to_string()
}

pub fn last_err() -> String {
    std::io::Error::last_os_error().to_string()
}

// ---------------------------------------------------------------- time

pub fn now() -> i64 {
    let mut ft = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    unsafe { GetSystemTimePreciseAsFileTime(&mut ft) };
    ((ft.dwHighDateTime as i64) << 32) | ft.dwLowDateTime as i64
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn minutes(s: &SYSTEMTIME) -> i64 {
    days_from_civil(s.wYear as i64, s.wMonth as i64, s.wDay as i64) * 1440
        + s.wHour as i64 * 60
        + s.wMinute as i64
}

fn local_parts(t: i64) -> (SYSTEMTIME, i64) {
    unsafe {
        let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        let mut utc: SYSTEMTIME = std::mem::zeroed();
        let mut loc: SYSTEMTIME = std::mem::zeroed();
        FileTimeToSystemTime(&ft, &mut utc);
        if SystemTimeToTzSpecificLocalTimeEx(null(), &utc, &mut loc) == 0 {
            return (utc, 0);
        }
        let off = minutes(&loc) - minutes(&utc);
        (loc, off)
    }
}

/// Local time with milliseconds and UTC offset, e.g. `2026-12-25T12:34:56.789+01:00`.
pub fn fmt_time(t: i64) -> String {
    let (s, off) = local_parts(t);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}{:02}:{:02}",
        s.wYear, s.wMonth, s.wDay, s.wHour, s.wMinute, s.wSecond, s.wMilliseconds,
        if off < 0 { '-' } else { '+' },
        off.abs() / 60,
        off.abs() % 60
    )
}

pub fn stamp_for_name(t: i64) -> String {
    let (s, _) = local_parts(t);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        s.wYear, s.wMonth, s.wDay, s.wHour, s.wMinute, s.wSecond
    )
}

/// Parses `2026-12-25T10:51:56.1234567Z` (event log format) into FILETIME units.
pub fn parse_utc(s: &str) -> Option<i64> {
    let s = s.trim_end_matches('Z');
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let days = days_from_civil(d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut h = hms.split(':').map(|x| x.parse::<i64>().ok());
    let secs = h.next()?? * 3600 + h.next()?? * 60 + h.next()??;
    let digits: String = frac.chars().chain("0000000".chars()).take(7).collect();
    Some((days * 86_400 + secs + 11_644_473_600) * SEC + digits.parse::<i64>().ok()?)
}

// ---------------------------------------------------------------- JSON

pub fn js(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ---------------------------------------------------------------- process, session

pub fn is_elevated() -> bool {
    unsafe {
        let mut tok: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut n = 0;
        let ok = GetTokenInformation(
            tok,
            TokenElevation,
            &mut e as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut n,
        );
        CloseHandle(tok);
        ok != 0 && e.TokenIsElevated != 0
    }
}

/// Whether the screen of the current session is locked; `None` if Windows doesn't say.
pub fn session_locked() -> Option<bool> {
    unsafe {
        let mut p: *mut u16 = null_mut();
        let mut n = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut p,
            &mut n,
        ) == 0
            || p.is_null()
        {
            return None;
        }
        let r = if n as usize >= std::mem::size_of::<WTSINFOEXW>() {
            let info = std::ptr::read_unaligned(p as *const WTSINFOEXW);
            // 0 = WTS_SESSIONSTATE_LOCK, 1 = WTS_SESSIONSTATE_UNLOCK
            match (info.Level, info.Data.WTSInfoExLevel1.SessionFlags) {
                (1, 0) => Some(true),
                (1, 1) => Some(false),
                _ => None,
            }
        } else {
            None
        };
        WTSFreeMemory(p as *mut _);
        r
    }
}

// ---------------------------------------------------------------- console, Ctrl+C

static ABORT: AtomicBool = AtomicBool::new(false);
static CLEAN: AtomicBool = AtomicBool::new(false);

pub fn aborted() -> bool {
    ABORT.load(Ordering::SeqCst)
}

/// Tells a waiting close handler that the trace session is stopped and files are written.
pub fn mark_clean() {
    CLEAN.store(true, Ordering::SeqCst);
}

unsafe extern "system" fn on_ctrl(kind: u32) -> BOOL {
    ABORT.store(true, Ordering::SeqCst);
    if kind != CTRL_C_EVENT && kind != CTRL_BREAK_EVENT {
        // Window closed, sign-out or shutdown: Windows ends us when this returns.
        let t = Instant::now();
        while !CLEAN.load(Ordering::SeqCst) && t.elapsed() < Duration::from_millis(4500) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    1
}

pub fn catch_ctrl_c() {
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
}

/// Sleeps, but returns `false` right away when the person aborts.
pub fn pause(d: Duration) -> bool {
    let end = Instant::now() + d;
    while Instant::now() < end {
        if aborted() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20).min(end - Instant::now().min(end)));
    }
    !aborted()
}

/// Turns off "click to select", which would freeze the output in the middle of the test.
pub struct NoQuickEdit(Option<u32>);

impl NoQuickEdit {
    pub fn new() -> Self {
        unsafe {
            let h = GetStdHandle(STD_INPUT_HANDLE);
            let mut m = 0;
            if GetConsoleMode(h, &mut m) == 0 {
                return Self(None);
            }
            SetConsoleMode(h, (m & !ENABLE_QUICK_EDIT_MODE) | ENABLE_EXTENDED_FLAGS);
            Self(Some(m))
        }
    }
}

impl Drop for NoQuickEdit {
    fn drop(&mut self) {
        if let Some(m) = self.0 {
            unsafe { SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), m | ENABLE_EXTENDED_FLAGS) };
        }
    }
}

/// Asks for a line; keys typed before the question are discarded. `None` = aborted or no input.
pub fn ask(prompt: &str) -> Option<String> {
    use std::io::Write;
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    unsafe { FlushConsoleInputBuffer(GetStdHandle(STD_INPUT_HANDLE)) };
    let mut s = String::new();
    let n = std::io::stdin().read_line(&mut s).unwrap_or(0);
    // Ctrl+C ends the read slightly before the handler has run.
    std::thread::sleep(Duration::from_millis(60));
    if n == 0 || aborted() {
        return None;
    }
    Some(s.trim().to_string())
}

// ---------------------------------------------------------------- Windows version, folders

/// Error texts from Windows in English, if this Windows has them; otherwise in its own language.
pub fn english_messages() {
    let list: Vec<u16> = "en-US\0\0".encode_utf16().collect();
    unsafe { SetProcessPreferredUILanguages(MUI_LANGUAGE_NAME, list.as_ptr(), null_mut()) };
}

/// Must run first in main(): covers the delay-loaded DLLs from .cargo/config.toml and everything
/// they load in turn.
pub fn only_system_dlls() {
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
}

fn reg_read(name: &str, kind: u32, out: *mut core::ffi::c_void, size: u32) -> bool {
    let key = wide("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let (val, mut n) = (wide(name), size);
    unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), val.as_ptr(), kind, null_mut(), out, &mut n) == 0
    }
}

/// Build with update revision as `winver` shows it, e.g. `26100.4349`.
pub fn windows_build() -> Option<String> {
    let mut b = [0u16; 32];
    let mut ubr = 0u32;
    (reg_read("CurrentBuildNumber", RRF_RT_REG_SZ, b.as_mut_ptr() as *mut _, 64)
        && reg_read("UBR", RRF_RT_REG_DWORD, &mut ubr as *mut u32 as *mut _, 4))
    .then(|| format!("{}.{ubr}", from_wide(&b)))
}

/// Asks Windows, not the environment: variables can be changed by whoever starts the program.
fn known_folder(id: &GUID) -> Result<PathBuf, String> {
    unsafe {
        let mut p: *mut u16 = null_mut();
        let r = SHGetKnownFolderPath(id, 0, null_mut(), &mut p);
        let s = from_pwstr(p);
        CoTaskMemFree(p as *const _);
        if r < 0 || s.is_empty() {
            return Err(format!("System folder not found (0x{r:08X})"));
        }
        Ok(PathBuf::from(s))
    }
}

/// %ProgramData%\PowerLog
pub fn data_dir() -> Result<PathBuf, String> {
    Ok(known_folder(&FOLDERID_ProgramData)?.join("PowerLog"))
}

/// %ProgramFiles%\PowerLog
pub fn program_dir() -> Result<PathBuf, String> {
    Ok(known_folder(&FOLDERID_ProgramFiles)?.join("PowerLog"))
}
