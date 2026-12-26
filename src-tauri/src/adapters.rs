use std::net::Ipv4Addr;

#[derive(serde::Serialize)]
pub struct Adapter {
    name: String,
    ip: Ipv4Addr,
}

#[tauri::command]
pub fn network_adapters() -> Result<Vec<Adapter>, String> {
    if super::worker::IMAGE.is_empty() {
        return Ok(Vec::new());
    }
    available()
}

pub fn validate(selection: Option<Ipv4Addr>) -> Result<(), String> {
    if let Some(ip) = selection {
        if !network_adapters()?.iter().any(|entry| entry.ip == ip) {
            return Err("Network adapter unavailable. Refresh the list and select an active address.".into());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn available() -> Result<Vec<Adapter>, String> {
    Ok(Vec::new())
}

#[cfg(windows)]
fn available() -> Result<Vec<Adapter>, String> {
    use windows_sys::Win32::{
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::{AF_INET, SOCKADDR_IN, IpDadStatePreferred},
    };
    let mut bytes = 16384u32;
    for _ in 0..3 {
        // Use aligned storage and keep it alive while walking the Windows-owned layout.
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        let mut ptr = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        let mut result = Vec::new();
        // SAFETY: Windows populates the linked lists and UTF-16 names inside this
        // buffer. Only access them on success and copy values before returning.
        unsafe {
            let rc = GetAdaptersAddresses(AF_INET.into(), GAA_FLAG_SKIP_ANYCAST |
                GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER, std::ptr::null(), ptr, &mut bytes);
            if rc == 111 { continue; } // ERROR_BUFFER_OVERFLOW
            if rc == 232 { return Ok(result); } // ERROR_NO_DATA
            if rc != 0 { return Err(std::io::Error::from_raw_os_error(rc as i32).to_string()); }
            while let Some(adapter) = ptr.as_ref() {
                ptr = adapter.Next;
                if adapter.OperStatus != IfOperStatusUp || adapter.FriendlyName.is_null() { continue; }
                let mut len = 0;
                while *adapter.FriendlyName.add(len) != 0 { len += 1; }
                let name = String::from_utf16_lossy(std::slice::from_raw_parts(adapter.FriendlyName, len));
                let mut addr = adapter.FirstUnicastAddress;
                while let Some(item) = addr.as_ref() {
                    addr = item.Next;
                    if item.DadState != IpDadStatePreferred { continue; }
                    let Some(sock) = item.Address.lpSockaddr.cast::<SOCKADDR_IN>().as_ref() else { continue };
                    if sock.sin_family != AF_INET { continue; }
                    let ip = Ipv4Addr::from(sock.sin_addr.S_un.S_addr.to_ne_bytes());
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        result.push(Adapter { name: name.clone(), ip });
                    }
                }
            }
        }
        result.sort_by_key(|entry| (entry.name.clone(), entry.ip));
        return Ok(result);
    }
    Err("Network changed during detection. Refresh the list.".into())
}

#[test]
fn rejects_nonlocal_binding() {
    assert!(validate(None).is_ok());
    assert!(validate(Some(Ipv4Addr::UNSPECIFIED)).is_err());
}
