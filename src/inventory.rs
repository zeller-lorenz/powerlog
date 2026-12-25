//! Step 1: which button devices exist and what Windows does on a press. Read-only.

use std::ptr::{null, null_mut};

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW, DIGCF_ALLCLASSES,
    DIGCF_PRESENT, SPDRP_COMPATIBLEIDS, SPDRP_DEVICEDESC, SPDRP_FRIENDLYNAME, SPDRP_HARDWAREID,
    SP_DEVINFO_DATA,
};
use windows_sys::Win32::Foundation::{LocalFree, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
    SYSTEM_POWER_STATUS,
};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};

use crate::win::{from_wide, wide};

pub struct Button {
    pub kind: &'static str,
    pub name: String,
    pub instance: String,
}

fn classify(ids: &[String]) -> Option<&'static str> {
    let has = |needle: &str| ids.iter().any(|i| i.contains(needle));
    if has("PNP0C0C") {
        Some("ACPI-Netzschalter (PNP0C0C)")
    } else if has("FIXEDBUTTON") {
        Some("ACPI Fixed Button")
    } else if has("PNP0C0E") {
        Some("ACPI-Schlaftaste (PNP0C0E)")
    } else if has("PNP0C0D") {
        Some("ACPI-Deckelschalter (PNP0C0D)")
    } else if has("PNP0C40") || has("ACPI0011") || has("VEN_ACPI&DEV_0011") {
        Some("GPIO-/Tasten-Array")
    } else if has("BUTTONCONVERTER") || has("HIDINTERRUPT") {
        Some("GPIO-Button als HID")
    } else if has("HID_DEVICE_SYSTEM_CONTROL") || has("UP:0001_U:0080") {
        Some("HID System Control")
    } else {
        None
    }
}

pub fn buttons() -> Vec<Button> {
    let mut out = Vec::new();
    unsafe {
        let set = SetupDiGetClassDevsW(null(), null(), null_mut(), DIGCF_ALLCLASSES | DIGCF_PRESENT);
        if set == INVALID_HANDLE_VALUE as isize {
            return out;
        }
        let mut i = 0;
        loop {
            let mut d: SP_DEVINFO_DATA = std::mem::zeroed();
            d.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiEnumDeviceInfo(set, i, &mut d) == 0 {
                break;
            }
            i += 1;
            let prop = |p: u32| -> Vec<String> {
                let mut b = vec![0u16; 4096];
                let ok = SetupDiGetDeviceRegistryPropertyW(
                    set,
                    &d,
                    p,
                    null_mut(),
                    b.as_mut_ptr() as *mut u8,
                    (b.len() * 2) as u32,
                    null_mut(),
                );
                if ok == 0 {
                    return Vec::new();
                }
                b.split(|&c| c == 0)
                    .take_while(|s| !s.is_empty())
                    .map(String::from_utf16_lossy)
                    .collect()
            };
            let mut id = vec![0u16; 512];
            SetupDiGetDeviceInstanceIdW(set, &d, id.as_mut_ptr(), id.len() as u32, null_mut());
            let instance = from_wide(&id);
            let mut ids: Vec<String> = prop(SPDRP_HARDWAREID);
            ids.extend(prop(SPDRP_COMPATIBLEIDS));
            ids.push(instance.clone());
            for s in &mut ids {
                *s = s.to_uppercase();
            }
            if let Some(kind) = classify(&ids) {
                let name = prop(SPDRP_FRIENDLYNAME)
                    .into_iter()
                    .chain(prop(SPDRP_DEVICEDESC))
                    .next()
                    .unwrap_or_default();
                out.push(Button { kind, name, instance });
            }
        }
        SetupDiDestroyDeviceInfoList(set);
    }
    out.sort_by(|a, b| a.kind.cmp(b.kind));
    out
}

// GUID_POWER_BUTTON_ACTION and its subgroup
const SUB_BUTTONS: GUID = GUID::from_u128(0x4f971e89_eebd_4455_a8de_9e59040e7347);
const POWER_BUTTON: GUID = GUID::from_u128(0x7648efa3_dd9c_4e3e_b566_50f929386280);

pub struct Setting {
    pub ac: Option<u32>,
    pub dc: Option<u32>,
    pub policy: Option<u32>,
}

impl Setting {
    /// Whether the setting for battery operation can ever apply on this PC.
    pub fn has_battery() -> bool {
        let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        // 128 = no battery, 255 = unknown (then rather warn once too often)
        unsafe { GetSystemPowerStatus(&mut s) == 0 || s.BatteryFlag == 255 || s.BatteryFlag & 128 == 0 }
    }

    /// What a press does right now, on the power source in use; `None` if unknown.
    pub fn active(&self) -> Option<u32> {
        let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        unsafe { GetSystemPowerStatus(&mut s) };
        let on_battery = s.ACLineStatus == 0 && s.BatteryFlag & 128 == 0; // 128 = no battery
        if on_battery {
            self.dc
        } else {
            self.policy.or(self.ac)
        }
    }
}

pub fn action_name(v: Option<u32>) -> String {
    match v {
        Some(0) => "Nichts unternehmen".into(),
        Some(1) => "Energie sparen".into(),
        Some(2) => "Ruhezustand".into(),
        Some(3) => "Herunterfahren".into(),
        Some(4) => "Bildschirm ausschalten".into(),
        Some(n) => format!("unbekannter Wert {n}"),
        None => "nicht lesbar".into(),
    }
}

pub fn power_button_setting() -> Setting {
    let mut s = Setting { ac: None, dc: None, policy: None };
    unsafe {
        let mut scheme: *mut GUID = null_mut();
        if PowerGetActiveScheme(null_mut(), &mut scheme) == 0 && !scheme.is_null() {
            let mut v = 0u32;
            if PowerReadACValueIndex(null_mut(), scheme, &SUB_BUTTONS, &POWER_BUTTON, &mut v) == 0 {
                s.ac = Some(v);
            }
            if PowerReadDCValueIndex(null_mut(), scheme, &SUB_BUTTONS, &POWER_BUTTON, &mut v) == 0 {
                s.dc = Some(v);
            }
            LocalFree(scheme as *mut _);
        }
        // A group policy would override the plan.
        let key = wide(
            "SOFTWARE\\Policies\\Microsoft\\Power\\PowerSettings\\7648EFA3-DD9C-4E3E-B566-50F929386280",
        );
        let val = wide("ACSettingIndex");
        let (mut v, mut n) = (0u32, 4u32);
        if RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            &mut v as *mut u32 as *mut _,
            &mut n,
        ) == 0
        {
            s.policy = Some(v);
        }
    }
    s
}
