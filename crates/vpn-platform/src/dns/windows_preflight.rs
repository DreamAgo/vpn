//! Read-only fast paths plus a native interface DNS reset.
//! Only a conclusive result may skip the PowerShell cleanup; any error falls back to it.
//! Never cache these snapshots: a previous connection can leave new state behind.
use super::{CleanupCheck, OWNER};
use std::io;
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::NO_ERROR,
        NetworkManagement::{
            IpHelper::{
                ConvertInterfaceIndexToLuid, ConvertInterfaceLuidToGuid, DNS_INTERFACE_SETTINGS,
                DNS_INTERFACE_SETTINGS_VERSION1, DNS_SETTING_IPV6, DNS_SETTING_NAMESERVER,
            },
            Ndis::NET_LUID_LH,
        },
        System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
    },
};
use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};

const POLICY_PATH: &str = r"SYSTEM\CurrentControlSet\Services\Dnscache\Parameters\DnsPolicyConfig";
/// Static (user/product configured) DNS servers persist here, keyed by interface GUID.
const TCPIP_INTERFACES: [(&str, bool); 2] = [
    (
        r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces",
        false,
    ),
    (
        r"SYSTEM\CurrentControlSet\Services\Tcpip6\Parameters\Interfaces",
        true,
    ),
];

type SetInterfaceDnsSettingsFn =
    unsafe extern "system" fn(GUID, *const DNS_INTERFACE_SETTINGS) -> u32;

/// `Ok(false)` means nothing is left to do (absent, or already reset natively).
pub(super) fn needed(check: CleanupCheck) -> io::Result<bool> {
    match check {
        CleanupCheck::MacosDynamicStore => Ok(true),
        CleanupCheck::Policy => {
            owned_policy_present(&RegKey::predef(HKEY_LOCAL_MACHINE), POLICY_PATH)
        }
        CleanupCheck::Interface(index) => reset_interface_dns(index),
    }
}

/// Only rules carrying our owner marker need the (CIM-backed) PowerShell cleanup.
/// Other VPN clients and enterprise software keep their own NRPT rules here; counting
/// those made every connection on such machines pay for a WMI call that can hang.
/// The lease refuses to run unless the marker is readable from this exact location.
fn owned_policy_present(root: &RegKey, path: &str) -> io::Result<bool> {
    let base = match root.open_subkey(path) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for name in base.enum_keys() {
        let rule = match base.open_subkey(name?) {
            Ok(rule) => rule,
            // Removed between enumeration and open.
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let owned = text_value(&rule, "Comment")?.as_deref() == Some(OWNER)
            || text_value(&rule, "DisplayName")?
                .is_some_and(|name| name.starts_with("yilian-dns-lease:"));
        if owned {
            return Ok(true);
        }
    }
    Ok(false)
}

fn text_value(key: &RegKey, name: &str) -> io::Result<Option<String>> {
    match key.get_value::<String, _>(name) {
        Ok(value) => Ok(Some(value)),
        // Missing, or a non-string value that cannot be our marker.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Resets only statically configured DNS servers, which is what
/// `Set-DnsClientServerAddress -ResetServerAddresses` clears.
///
/// Effective-DNS APIs (GetAdaptersAddresses, .NET DnsAddresses) also report the IPv6
/// `fec0:0:0:ffff::1-3` defaults on every IPv6-enabled adapter, so a fresh TUN always
/// looked dirty and every connection paid for a WMI call that can hang for 30+ seconds.
fn reset_interface_dns(index: u32) -> io::Result<bool> {
    let guid = interface_guid(index)?;
    let name = guid_key_name(&guid);
    let root = RegKey::predef(HKEY_LOCAL_MACHINE);
    let dirty: Vec<bool> = TCPIP_INTERFACES
        .iter()
        .map(|(base, ipv6)| {
            Ok((
                static_name_servers_present(&root, &format!(r"{base}\{name}"))?,
                *ipv6,
            ))
        })
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .filter_map(|(present, ipv6)| present.then_some(ipv6))
        .collect();
    if dirty.is_empty() {
        return Ok(false);
    }
    // Windows 10 2004+; older systems keep the PowerShell path.
    let Some(set) = set_interface_dns_settings() else {
        return Ok(true);
    };
    for ipv6 in dirty {
        let mut empty = [0u16; 1];
        // SAFETY: an all-zero DNS_INTERFACE_SETTINGS is a valid "no fields" value.
        let mut settings: DNS_INTERFACE_SETTINGS = unsafe { std::mem::zeroed() };
        settings.Version = DNS_INTERFACE_SETTINGS_VERSION1;
        settings.Flags =
            u64::from(DNS_SETTING_NAMESERVER) | if ipv6 { u64::from(DNS_SETTING_IPV6) } else { 0 };
        settings.NameServer = empty.as_mut_ptr();
        // SAFETY: settings and the empty string outlive the synchronous call.
        let status = unsafe { set(guid, &settings) };
        if status != NO_ERROR {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
    }
    // Verify instead of trusting the API, so a silent no-op still falls back to PowerShell.
    for (base, _) in TCPIP_INTERFACES {
        if static_name_servers_present(&root, &format!(r"{base}\{name}"))? {
            return Err(io::Error::other("原生重置后网卡仍有静态 DNS"));
        }
    }
    tracing::info!(
        stage = "dns_command",
        ifindex = index,
        "已原生重置 VPN 网卡 DNS"
    );
    Ok(false)
}

fn static_name_servers_present(root: &RegKey, path: &str) -> io::Result<bool> {
    let key = match root.open_subkey(path) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match key.get_value::<String, _>("NameServer") {
        Ok(value) => Ok(!value.trim().is_empty()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn interface_guid(index: u32) -> io::Result<GUID> {
    // SAFETY: both out-parameters are valid, zero-initialized plain C structs.
    unsafe {
        let mut luid: NET_LUID_LH = std::mem::zeroed();
        let status = ConvertInterfaceIndexToLuid(index, &mut luid);
        if status != NO_ERROR {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let mut guid: GUID = std::mem::zeroed();
        let status = ConvertInterfaceLuidToGuid(&luid, &mut guid);
        if status != NO_ERROR {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(guid)
    }
}

fn guid_key_name(guid: &GUID) -> String {
    let d = guid.data4;
    format!(
        "{{{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}}}",
        guid.data1, guid.data2, guid.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
    )
}

/// Resolved at runtime: a static import would stop the client from loading on
/// Windows builds that predate the API.
fn set_interface_dns_settings() -> Option<SetInterfaceDnsSettingsFn> {
    let module: Vec<u16> = "iphlpapi.dll\0".encode_utf16().collect();
    // SAFETY: NUL-terminated names; iphlpapi stays loaded through our static imports.
    unsafe {
        let handle = GetModuleHandleW(module.as_ptr());
        if handle.is_null() {
            return None;
        }
        let proc = GetProcAddress(handle, c"SetInterfaceDnsSettings".as_ptr().cast())?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            SetInterfaceDnsSettingsFn,
        >(proc))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winreg::enums::HKEY_CURRENT_USER;

    #[test]
    fn registry_preflight_needs_cleanup_only_for_owned_rules() {
        // Isolated HKCU fixture: never writes real NRPT state or needs elevation.
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let path = format!(r"Software\YilianDnsPreflightTest{}", std::process::id());
        root.delete_subkey_all(&path).ok();
        assert!(!owned_policy_present(&root, &path).unwrap());
        let (key, _) = root.create_subkey(&path).unwrap();
        assert!(!owned_policy_present(&root, &path).unwrap());
        // Another product's rules (or ones without metadata) must not trigger WMI.
        let (foreign, _) = key.create_subkey("{foreign}").unwrap();
        foreign.set_value("Comment", &"corp-vpn").unwrap();
        foreign.set_value("ConfigOptions", &8u32).unwrap();
        key.create_subkey("{bare}").unwrap();
        assert!(!owned_policy_present(&root, &path).unwrap());
        let (ours, _) = key.create_subkey("{ours}").unwrap();
        ours.set_value("Comment", &OWNER).unwrap();
        assert!(owned_policy_present(&root, &path).unwrap());
        ours.delete_value("Comment").unwrap();
        assert!(!owned_policy_present(&root, &path).unwrap());
        ours.set_value("DisplayName", &"yilian-dns-lease:42:1")
            .unwrap();
        assert!(owned_policy_present(&root, &path).unwrap());
        drop((foreign, ours, key));
        root.delete_subkey_all(&path).unwrap();
    }

    #[test]
    fn only_configured_static_name_servers_need_reset() {
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let path = format!(r"Software\YilianDnsInterfaceTest{}", std::process::id());
        root.delete_subkey_all(&path).ok();
        assert!(!static_name_servers_present(&root, &path).unwrap());
        let (key, _) = root.create_subkey(&path).unwrap();
        assert!(!static_name_servers_present(&root, &path).unwrap());
        // Fresh adapters carry an empty value; that must not trigger WMI.
        key.set_value("NameServer", &"").unwrap();
        assert!(!static_name_servers_present(&root, &path).unwrap());
        key.set_value("NameServer", &"10.9.0.1").unwrap();
        assert!(static_name_servers_present(&root, &path).unwrap());
        drop(key);
        root.delete_subkey_all(&path).unwrap();
    }

    #[test]
    fn guid_matches_tcpip_registry_key_format() {
        let guid = GUID {
            data1: 0x0123_abcd,
            data2: 0x4567,
            data3: 0x89ab,
            data4: [0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab],
        };
        assert_eq!(
            guid_key_name(&guid),
            "{0123abcd-4567-89ab-cdef-0123456789ab}"
        );
    }

    #[test]
    fn unknown_interface_does_not_skip_cleanup() {
        assert!(!matches!(reset_interface_dns(u32::MAX), Ok(false)));
    }
}
