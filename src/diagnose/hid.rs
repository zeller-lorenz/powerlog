//! HID usage page 0x01, usage 0x80 (System Control), read directly from the device.
//! Direct reads keep working on the lock screen, unlike window-based raw input.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::JoinHandle;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::*;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_IO_PENDING, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::diagnose::record::Msg;
use crate::win::{err_text, from_pwstr, last_err, now, wide};

#[derive(Clone)]
pub struct Device {
    pub path: String,
    pub label: String,
    report_len: usize,
}

fn open(path: &str, access: u32, flags: u32) -> HANDLE {
    let w = wide(path);
    unsafe {
        CreateFileW(
            w.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            flags,
            null_mut(),
        )
    }
}

/// All connected HID collections with usage page 0x01, usage 0x80.
pub fn devices() -> Vec<Device> {
    let mut out = Vec::new();
    unsafe {
        let mut guid = std::mem::zeroed();
        HidD_GetHidGuid(&mut guid);
        let set =
            SetupDiGetClassDevsW(&guid, null(), null_mut(), DIGCF_DEVICEINTERFACE | DIGCF_PRESENT);
        if set == INVALID_HANDLE_VALUE as isize {
            return out;
        }
        for i in 0.. {
            let mut d: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
            d.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(set, null(), &guid, i, &mut d) == 0 {
                break;
            }
            let mut buf = vec![0u64; 512];
            let det = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*det).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &d, det, 4096, null_mut(), null_mut()) == 0 {
                continue;
            }
            let path = from_pwstr(std::ptr::addr_of!((*det).DevicePath) as *const u16);
            let h = open(&path, 0, 0);
            if h == INVALID_HANDLE_VALUE {
                continue;
            }
            let mut pre: PHIDP_PREPARSED_DATA = 0;
            if HidD_GetPreparsedData(h, &mut pre) {
                let mut caps: HIDP_CAPS = std::mem::zeroed();
                let ok = HidP_GetCaps(pre, &mut caps) == HIDP_STATUS_SUCCESS;
                HidD_FreePreparsedData(pre);
                if ok && caps.UsagePage == 0x01 && caps.Usage == 0x80 {
                    let mut a: HIDD_ATTRIBUTES = std::mem::zeroed();
                    a.Size = std::mem::size_of::<HIDD_ATTRIBUTES>() as u32;
                    HidD_GetAttributes(h, &mut a);
                    let mut s = [0u16; 128];
                    let product = if HidD_GetProductString(h, s.as_mut_ptr() as *mut _, 256) {
                        crate::win::from_wide(&s)
                    } else {
                        String::new()
                    };
                    let label = format!("{:04X}:{:04X} {product}", a.VendorID, a.ProductID);
                    out.push(Device {
                        path,
                        label: label.trim().to_string(),
                        report_len: caps.InputReportByteLength as usize,
                    });
                }
            }
            CloseHandle(h);
        }
        SetupDiDestroyDeviceInfoList(set);
    }
    out
}

pub fn usage_name(u: u16) -> &'static str {
    match u {
        0x81 => "System Power Down",
        0x82 => "System Sleep",
        0x83 => "System Wake Up",
        _ => "System Control",
    }
}

pub struct Listener {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<Result<(), String>>>,
    pub open: usize,
    pub errors: Vec<String>,
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

impl Listener {
    pub fn start(devs: &[Device], tx: Sender<Msg>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut l = Listener { stop: stop.clone(), threads: Vec::new(), open: 0, errors: Vec::new() };
        for d in devs {
            let h = open(&d.path, GENERIC_READ, FILE_FLAG_OVERLAPPED);
            if h == INVALID_HANDLE_VALUE {
                l.errors.push(format!("{}: {}", d.label, last_err()));
                continue;
            }
            unsafe { HidD_SetNumInputBuffers(h, 512) };
            l.open += 1;
            let (h, d, tx, stop) = (SendHandle(h), d.clone(), tx.clone(), stop.clone());
            l.threads.push(std::thread::spawn(move || {
                let h = h;
                let r = read_loop(h.0, &d, &tx, &stop);
                unsafe { CloseHandle(h.0) };
                r
            }));
        }
        l
    }

    /// Returns the read errors that happened while listening (e.g. device unplugged).
    pub fn stop(mut self) -> Vec<String> {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            if let Ok(Err(e)) = t.join() {
                self.errors.push(e);
            }
        }
        self.errors
    }
}

fn read_loop(h: HANDLE, d: &Device, tx: &Sender<Msg>, stop: &AtomicBool) -> Result<(), String> {
    unsafe {
        let mut pre: PHIDP_PREPARSED_DATA = 0;
        if !HidD_GetPreparsedData(h, &mut pre) {
            return Err(format!("{}: {}", d.label, last_err()));
        }
        let ev = CreateEventW(null(), 1, 0, null());
        let mut buf = vec![0u8; d.report_len.max(1)];
        let mut held: Vec<u16> = Vec::new();
        let result = loop {
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.hEvent = ev;
            ResetEvent(ev);
            let ok = ReadFile(h, buf.as_mut_ptr(), buf.len() as u32, null_mut(), &mut ov);
            if ok == 0 && GetLastError() != ERROR_IO_PENDING {
                break Err(format!("{}: {}", d.label, last_err()));
            }
            // The read stays pending until a report arrives or we stop.
            while WaitForSingleObject(ev, 100) != WAIT_OBJECT_0 {
                if stop.load(Ordering::SeqCst) {
                    CancelIoEx(h, &ov);
                    break;
                }
            }
            let mut n = 0;
            if GetOverlappedResult(h, &ov, &mut n, 1) == 0 {
                let e = GetLastError();
                break if stop.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(format!("{}: {}", d.label, err_text(e)))
                };
            }
            let time = now();
            let mut usages = [0u16; 64];
            let mut count = usages.len() as u32;
            let st = HidP_GetUsages(
                HidP_Input,
                0x01,
                0,
                usages.as_mut_ptr(),
                &mut count,
                pre,
                buf.as_mut_ptr(),
                n,
            );
            let down: Vec<u16> = if st == HIDP_STATUS_SUCCESS {
                usages[..count as usize].iter().copied().filter(|&u| u != 0).collect()
            } else {
                Vec::new()
            };
            // Only the moment a usage goes down counts, not every repeated report.
            let pressed = down.iter().copied().filter(|u| !held.contains(u)).collect();
            let _ = tx.send(Msg::Hid {
                time,
                device: d.label.clone(),
                report: buf[..n as usize].to_vec(),
                pressed,
            });
            held = down;
        };
        HidD_FreePreparsedData(pre);
        CloseHandle(ev);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Opens whatever is connected, listens briefly and stops again without hanging.
    #[test]
    fn listener_starts_and_stops() {
        let devs = devices();
        for d in &devs {
            println!("{} ({} bytes)", d.label, d.report_len);
        }
        let (tx, _rx) = std::sync::mpsc::channel();
        let l = Listener::start(&devs, tx);
        println!("open: {} of {}, {:?}", l.open, devs.len(), l.errors);
        assert_eq!(l.open, devs.len());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(l.stop().is_empty());
    }
}
