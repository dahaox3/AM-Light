//! ASIO registration metadata for the output picker. Reading the 64-bit machine
//! registry never instantiates a COM object or loads a vendor driver.

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Driver {
    pub endpoint: String,
    pub name: String,
}

fn endpoint_for_clsid(value: &str) -> Option<String> {
    // Keep the picker and the endpoint's registry recheck in agreement.
    let guid = value.strip_prefix('{')?.strip_suffix('}')?;
    if guid.len() != 36 || guid == "00000000-0000-0000-0000-000000000000" || !guid.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    }) {
        return None;
    }
    Some(format!("asio:{{{}}}", guid.to_ascii_uppercase()))
}

fn registration(key: &str, description: &str, clsid: &str) -> Option<Driver> {
    let name = if description.trim().is_empty() { key } else { description };
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(128).collect();
    if name.is_empty() {
        return None;
    }
    Some(Driver { name, endpoint: endpoint_for_clsid(clsid)? })
}

fn sorted_drivers(mut entries: Vec<Driver>) -> Vec<Driver> {
    entries.sort_by(|a, b| (&a.endpoint, &a.name).cmp(&(&b.endpoint, &b.name)));
    entries.dedup_by(|a, b| a.endpoint == b.endpoint);
    entries.sort_by_cached_key(|driver| driver.name.to_lowercase());
    entries
}

pub(crate) fn enumerate() -> Vec<Driver> {
    if !super::ASIO_AVAILABLE {
        return Vec::new();
    }
    #[cfg(windows)]
    return sorted_drivers(registry::read());
    #[cfg(not(windows))]
    Vec::new()
}

/// Only accept a canonical endpoint belonging to a registered ASIO driver.
/// The empty WASAPI default is handled independently by the caller.
pub fn is_registered(endpoint: &str) -> bool {
    if !super::ASIO_AVAILABLE {
        return false;
    }
    let Some(guid) = endpoint.strip_prefix("asio:") else { return false };
    if endpoint_for_clsid(guid).as_deref() != Some(endpoint) {
        return false;
    }
    enumerate().into_iter().any(|d| d.endpoint == endpoint)
}

#[cfg(windows)]
mod registry {
    use super::{registration, Driver};
    use std::ptr::{null, null_mut};

    const HKLM: isize = 0x8000_0002u32 as i32 as isize;
    const KEY_ENUMERATE_SUB_KEYS: u32 = 0x0008;
    const KEY_QUERY_VALUE: u32 = 0x0001;
    const KEY_WOW64_64KEY: u32 = 0x0100;
    const RRF_RT_REG_SZ: u32 = 0x0002;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(key: isize, path: *const u16, options: u32, access: u32, out: *mut isize) -> i32;
        fn RegEnumKeyExW(
            key: isize, index: u32, name: *mut u16, len: *mut u32, reserved: *mut u32,
            class: *mut u16, class_len: *mut u32, last_write: *mut std::ffi::c_void,
        ) -> i32;
        fn RegGetValueW(
            key: isize, subkey: *const u16, name: *const u16, flags: u32,
            kind: *mut u32, data: *mut u8, bytes: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }

    struct Key(isize);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0); }
        }
    }

    impl Key {
        fn open(parent: isize, path: &str, access: u32) -> Option<Self> {
            let path: Vec<_> = path.encode_utf16().chain(Some(0)).collect();
            let mut key = 0;
            let rc = unsafe {
                RegOpenKeyExW(parent, path.as_ptr(), 0, access | KEY_WOW64_64KEY, &mut key)
            };
            if rc != 0 || key == 0 { return None; }
            Some(Self(key))
        }

        fn text(&self, name: &str) -> Option<String> {
            let name: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
            let mut buf = [0u16; 512];
            let mut bytes = std::mem::size_of_val(&buf) as u32;
            let rc = unsafe {
                RegGetValueW(self.0, null(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(),
                    buf.as_mut_ptr().cast(), &mut bytes)
            };
            if rc != 0 || bytes % 2 != 0 { return None; }
            let text = buf.get(..bytes as usize / 2)?.strip_suffix(&[0])?;
            if text.contains(&0) { return None; }
            String::from_utf16(text).ok()
        }
    }

    pub(super) fn read() -> Vec<Driver> {
        let mut drivers = Vec::new();
        let Some(root) = Key::open(HKLM, r"SOFTWARE\ASIO", KEY_ENUMERATE_SUB_KEYS) else {
            return drivers;
        };
        for index in 0u32.. {
            // A registry subkey name fits in 255 UTF-16 units plus the terminator.
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let rc = unsafe {
                RegEnumKeyExW(root.0, index, name.as_mut_ptr(), &mut len, null_mut(),
                    null_mut(), null_mut(), null_mut())
            };
            if rc != 0 { break; }
            let Ok(name) = String::from_utf16(&name[..len as usize]) else { continue };
            let Some(driver) = Key::open(root.0, &name, KEY_QUERY_VALUE) else { continue };
            let Some(clsid) = driver.text("CLSID") else { continue };
            let description = driver.text("Description").unwrap_or_default();
            if let Some(item) = registration(&name, &description, &clsid) {
                drivers.push(item);
            }
        }
        drivers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_endpoint_only_keeps_canonical_registered_identifiers() {
        let id = "12345678-abcd-1234-abcd-0123456789ab";
        let first = registration("fallback", " Driver A\n", &format!("{{{id}}}")).unwrap();
        assert_eq!(first.name, "Driver A");
        assert_eq!(first.endpoint, "asio:{12345678-ABCD-1234-ABCD-0123456789AB}");
        let alias = registration("Driver Z", "", &format!("{{{id}}}")).unwrap();
        let second = registration("Driver B", "", "{11111111-2222-3333-4444-555555555555}").unwrap();
        assert_eq!(sorted_drivers(vec![second.clone(), alias, first.clone()]), [first, second]);
        for bad in ["", "x", id, "{00000000-0000-0000-0000-000000000000}",
            " {12345678-ABCD-1234-ABCD-0123456789AB}", "{12345678-ABCD-1234-ABCD-0123456789AB} ",
            "12345678_abcd-1234-abcd-0123456789ab", "12345678-ABCD-1234-ABCD-0123456789Az",
            "{12345678-ABCD-1234-ABCD-0123456789AB", r"C:\test.dll"] {
            assert!(registration("Mock", "", bad).is_none());
        }
        for bad in ["", "ASIO:{12345678-ABCD-1234-ABCD-0123456789AB}", "asio:12345678-ABCD-1234-ABCD-0123456789AB",
            "asio:{12345678-abcd-1234-abcd-0123456789ab}", "asio: {12345678-ABCD-1234-ABCD-0123456789AB}"] {
            // Invalid identifiers are rejected before querying the registry.
            assert!(!is_registered(bad));
        }
    }
}
