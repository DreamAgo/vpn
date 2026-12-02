//! Native Windows DNS takeover and cleanup without PowerShell/WMI.
//!
//! The DNS Client CIM provider behind `*-DnsClientNrptRule` and
//! `Set-DnsClientServerAddress` can take 30+ seconds on some machines, which made
//! DNS takeover time out repeatedly. Everything here uses the registry and
//! IP Helper/DNS APIs directly; PowerShell remains only as a fallback.
//!
//! Never cache snapshots: a previous connection can leave new state behind.
use super::{CleanupCheck, OWNER};
use std::{
    io::{self, Write as _},
    net::Ipv4Addr,
    os::windows::process::CommandExt as _,
    process::{Child, ChildStdin, Command, Stdio},
};
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, NO_ERROR, STILL_ACTIVE},
        NetworkManagement::{
            IpHelper::{
                ConvertInterfaceIndexToLuid, ConvertInterfaceLuidToGuid, DNS_INTERFACE_SETTINGS,
                DNS_INTERFACE_SETTINGS_VERSION1, DNS_SETTING_IPV6, DNS_SETTING_NAMESERVER,
            },
            Ndis::NET_LUID_LH,
        },
        System::{
            LibraryLoader::{
                GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
            },
            SystemInformation::GetSystemDirectoryW,
            Threading::{
                GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes,
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    },
};
use winreg::{
    enums::{HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, REG_OPTION_VOLATILE},
    RegKey,
};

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
const LEASE_PREFIX: &str = "yilian-dns-lease:";
/// NRPT "use these generic DNS servers" flag, as written by Add-DnsClientNrptRule.
const NRPT_GENERIC_DNS: u32 = 0x8;
/// .NET DateTime ticks between 0001-01-01 and the FILETIME epoch (1601-01-01).
const FILETIME_TO_DOTNET_TICKS: u64 = 504_911_232_000_000_000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

type SetInterfaceDnsSettingsFn =
    unsafe extern "system" fn(GUID, *const DNS_INTERFACE_SETTINGS) -> u32;

/// `Ok(false)` means nothing is left to do (absent, or already handled natively).
pub(super) fn needed(check: CleanupCheck) -> io::Result<bool> {
    match check {
        CleanupCheck::MacosDynamicStore => Ok(true),
        CleanupCheck::Policy => {
            if remove_stale_rules(&RegKey::predef(HKEY_LOCAL_MACHINE), POLICY_PATH)? {
                flush_resolver_cache();
            }
            Ok(false)
        }
        CleanupCheck::Interface(index) => reset_interface_dns(index),
    }
}

// ---------------------------------------------------------------------------
// Lease: NRPT "." rule + VPN adapter DNS, owned by this process.
// ---------------------------------------------------------------------------

/// An active DNS takeover. The rule key is volatile (gone after reboot) and
/// carries this process identity, so a crash is recovered by the guardian or by
/// the next stale cleanup.
pub(super) struct NativeLease {
    rule: String,
    ifindex: u32,
    guardian: Option<Guardian>,
    released: bool,
}

impl NativeLease {
    /// `Ok(None)`: the native interface DNS API is unavailable (pre Windows 10 2004).
    pub(super) fn start(ifindex: u32, server: Ipv4Addr) -> io::Result<Option<Self>> {
        let Some(set) = set_interface_dns_settings() else {
            return Ok(None);
        };
        let root = RegKey::predef(HKEY_LOCAL_MACHINE);
        // Stale rules of dead processes go first; anything owned that remains is live.
        if remove_stale_rules(&root, POLICY_PATH)? {
            flush_resolver_cache();
        }
        if owned_rule_present(&root, POLICY_PATH)? {
            // PowerShell would refuse too, only slower: callers must not fall back.
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "另一个 VPN DNS 接管仍在运行",
            ));
        }
        let rule = new_rule_key_name();
        // Spawn the guardian before the rule exists, so a crash at any point after
        // the rule is written still removes it.
        let guardian = match Guardian::spawn(&format!(r"HKLM\{POLICY_PATH}\{rule}")) {
            Ok(guardian) => Some(guardian),
            Err(error) => {
                tracing::warn!(%error, "无法启动 DNS 守护进程，客户端异常退出时将依赖下次启动清理");
                None
            }
        };
        let mut lease = Self {
            rule,
            ifindex,
            guardian,
            released: false,
        };
        let applied = (|| {
            let guid = interface_guid(ifindex)?;
            set_name_servers(set, guid, false, &server.to_string())?;
            let (base, _) = root.create_subkey_with_flags(POLICY_PATH, KEY_ALL_ACCESS)?;
            let (pid, ticks) = current_process_identity()?;
            write_rule(
                &base,
                &lease.rule,
                ".",
                &server.to_string(),
                &format!("{LEASE_PREFIX}{pid}:{ticks}"),
            )?;
            flush_resolver_cache();
            Ok::<_, io::Error>(())
        })();
        match applied {
            Ok(()) => Ok(Some(lease)),
            Err(error) => {
                if let Err(rollback) = lease.release_in_place() {
                    tracing::warn!(%rollback, "原生 DNS 接管回滚失败");
                }
                Err(error)
            }
        }
    }

    /// The takeover is effective only while our rule exists. A dead guardian means
    /// crash recovery is gone; report it so the caller re-establishes the lease.
    pub(super) fn alive(&mut self) -> bool {
        if let Some(guardian) = self.guardian.as_mut() {
            if !matches!(guardian.child.try_wait(), Ok(None)) {
                return false;
            }
        }
        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey(format!(r"{POLICY_PATH}\{}", self.rule))
            .is_ok()
    }

    /// Idempotent: on failure the caller keeps the lease and retries.
    pub(super) fn release(&mut self) -> io::Result<()> {
        self.release_in_place()
    }

    fn release_in_place(&mut self) -> io::Result<()> {
        self.released = true;
        // Stop the guardian first: it must never act after this lease is gone.
        if let Some(mut guardian) = self.guardian.take() {
            let _ = guardian.child.kill();
            let _ = guardian.child.wait();
        }
        let result = match RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(POLICY_PATH, KEY_ALL_ACCESS)
        {
            Ok(base) => match base.delete_subkey(&self.rule) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
        // The adapter may already be gone with the TUN; its DNS then needs no reset.
        // Static DNS on our own adapter only points into the tunnel: not fatal.
        if interface_guid(self.ifindex).is_ok() {
            if let Err(error) = reset_interface_dns(self.ifindex) {
                tracing::warn!(%error, "释放 DNS 接管时重置 VPN 网卡 DNS 失败");
            }
        }
        flush_resolver_cache();
        result
    }
}

impl Drop for NativeLease {
    fn drop(&mut self) {
        // Normal paths call release(); this only covers unexpected drops.
        if !self.released {
            let _ = self.release_in_place();
        }
    }
}

/// A tiny cmd.exe process that removes the rule when our pipe closes, including
/// on crash or forced termination. It uses only reg.exe/ipconfig.exe, never WMI.
struct Guardian {
    child: Child,
    // Held open for the lease lifetime; EOF is the release signal.
    _stdin: ChildStdin,
}

impl Guardian {
    fn spawn(key: &str) -> io::Result<Self> {
        let system = system_directory()?;
        let mut child = Command::new(format!(r"{system}\cmd.exe"))
            .raw_arg(guardian_command(&system, key))
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin.flush()?;
        Ok(Self {
            child,
            _stdin: stdin,
        })
    }
}

/// `/s` strips only the outer quotes, keeping the quoted program paths. findstr
/// blocks until the pipe reaches EOF (owner exit or crash), then the rule is deleted.
fn guardian_command(system: &str, key: &str) -> String {
    format!(
        r#"/d /q /s /c ""{system}\findstr.exe" /l yilian >nul 2>&1 & "{system}\reg.exe" delete "{key}" /f >nul 2>&1 & "{system}\ipconfig.exe" /flushdns >nul 2>&1""#
    )
}

fn write_rule(
    base: &RegKey,
    name: &str,
    namespace: &str,
    servers: &str,
    display_name: &str,
) -> io::Result<()> {
    let (key, _) =
        base.create_subkey_with_options_flags(name, REG_OPTION_VOLATILE, KEY_ALL_ACCESS)?;
    // Same value layout as Add-DnsClientNrptRule (schema version 2).
    key.set_value("Version", &2u32)?;
    key.set_value("Name", &vec![namespace.to_string()])?;
    key.set_value("GenericDNSServers", &servers)?;
    key.set_value("ConfigOptions", &NRPT_GENERIC_DNS)?;
    key.set_value("IPSECCARestriction", &"")?;
    key.set_value("Comment", &OWNER)?;
    key.set_value("DisplayName", &display_name)?;
    Ok(())
}

fn new_rule_key_name() -> String {
    let bytes: [u8; 16] = rand::random();
    let mut tail: [u8; 8] = bytes[8..].try_into().expect("8 bytes");
    // RFC 4122 variant bits.
    tail[0] = (tail[0] & 0x3f) | 0x80;
    guid_key_name(&GUID {
        data1: u32::from_le_bytes(bytes[..4].try_into().expect("4 bytes")),
        data2: u16::from_le_bytes([bytes[4], bytes[5]]),
        // Version 4 (random).
        data3: (u16::from_le_bytes([bytes[6], bytes[7]]) & 0x0fff) | 0x4000,
        data4: tail,
    })
}

// ---------------------------------------------------------------------------
// Stale rule cleanup
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum Liveness {
    Live,
    Dead,
}

/// Removes product rules whose owner process is gone. Returns whether any were removed.
/// Rules of other software, and rules of live owners, are left alone.
fn remove_stale_rules(root: &RegKey, path: &str) -> io::Result<bool> {
    remove_stale_rules_with(root, path, process_liveness)
}

fn remove_stale_rules_with(
    root: &RegKey,
    path: &str,
    liveness: impl Fn(u32, u64) -> Liveness,
) -> io::Result<bool> {
    let base = match root.open_subkey_with_flags(path, KEY_ALL_ACCESS) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    // Snapshot names first; deleting while enumerating would skip entries.
    let names = base.enum_keys().collect::<io::Result<Vec<_>>>()?;
    let mut removed = false;
    for name in names {
        let rule = match base.open_subkey(&name) {
            Ok(rule) => rule,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let display = text_value(&rule, "DisplayName")?;
        if !owned(&rule, display.as_deref())? {
            continue;
        }
        let live = display
            .as_deref()
            .and_then(parse_lease_owner)
            .is_some_and(|(pid, ticks)| liveness(pid, ticks) == Liveness::Live);
        drop(rule);
        if !live {
            match base.delete_subkey(&name) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => removed = true,
            }
        }
    }
    Ok(removed)
}

fn owned_rule_present(root: &RegKey, path: &str) -> io::Result<bool> {
    let base = match root.open_subkey(path) {
        Ok(key) => key,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for name in base.enum_keys() {
        let rule = match base.open_subkey(name?) {
            Ok(rule) => rule,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if owned(&rule, text_value(&rule, "DisplayName")?.as_deref())? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn owned(rule: &RegKey, display: Option<&str>) -> io::Result<bool> {
    Ok(text_value(rule, "Comment")?.as_deref() == Some(OWNER)
        || display.is_some_and(|name| name.starts_with(LEASE_PREFIX)))
}

fn parse_lease_owner(display: &str) -> Option<(u32, u64)> {
    let (pid, ticks) = display.strip_prefix(LEASE_PREFIX)?.split_once(':')?;
    Some((pid.parse().ok()?, ticks.parse().ok()?))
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

/// Same identity as PowerShell's `(Get-Process).StartTime.ToUniversalTime().Ticks`,
/// so rules written by the legacy PowerShell lease are recognised too.
fn process_liveness(pid: u32, ticks: u64) -> Liveness {
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return if io::Error::last_os_error().raw_os_error()
                == Some(ERROR_INVALID_PARAMETER as i32)
            {
                Liveness::Dead
            } else {
                // Exists but inaccessible: never delete what we cannot prove dead.
                Liveness::Live
            };
        }
        // An exited process stays openable while someone holds a handle to it.
        // GetExitCodeProcess only needs the limited query right that was granted
        // (WaitForSingleObject would need SYNCHRONIZE and fail, reading every
        // owner as exited). A failed query counts as running: never delete what
        // we cannot prove dead.
        let mut code = 0u32;
        let running = GetExitCodeProcess(handle, &mut code) == 0 || code == STILL_ACTIVE as u32;
        let started = creation_ticks(handle);
        CloseHandle(handle);
        if running && started == Some(ticks) {
            Liveness::Live
        } else {
            Liveness::Dead
        }
    }
}

fn current_process_identity() -> io::Result<(u32, u64)> {
    // SAFETY: the pseudo handle is always valid and needs no closing.
    let ticks =
        unsafe { creation_ticks(GetCurrentProcess()) }.ok_or_else(io::Error::last_os_error)?;
    // SAFETY: no preconditions.
    Ok((unsafe { GetCurrentProcessId() }, ticks))
}

/// # Safety
/// `handle` must be a valid process handle with query rights.
unsafe fn creation_ticks(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    let empty = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (empty, empty, empty, empty);
    // SAFETY: all out-parameters are valid FILETIME locals.
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let filetime = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some(filetime + FILETIME_TO_DOTNET_TICKS)
}

// ---------------------------------------------------------------------------
// Interface DNS
// ---------------------------------------------------------------------------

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
    let mut dirty = Vec::new();
    for (base, ipv6) in TCPIP_INTERFACES {
        if static_name_servers_present(&root, &format!(r"{base}\{name}"))? {
            dirty.push(ipv6);
        }
    }
    if dirty.is_empty() {
        return Ok(false);
    }
    // Windows 10 2004+; older systems keep the PowerShell path.
    let Some(set) = set_interface_dns_settings() else {
        return Ok(true);
    };
    for ipv6 in dirty {
        set_name_servers(set, guid, ipv6, "")?;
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

fn set_name_servers(
    set: SetInterfaceDnsSettingsFn,
    guid: GUID,
    ipv6: bool,
    servers: &str,
) -> io::Result<()> {
    let mut wide: Vec<u16> = servers.encode_utf16().chain(Some(0)).collect();
    // SAFETY: an all-zero DNS_INTERFACE_SETTINGS is a valid "no fields" value.
    let mut settings: DNS_INTERFACE_SETTINGS = unsafe { std::mem::zeroed() };
    settings.Version = DNS_INTERFACE_SETTINGS_VERSION1;
    settings.Flags =
        u64::from(DNS_SETTING_NAMESERVER) | if ipv6 { u64::from(DNS_SETTING_IPV6) } else { 0 };
    settings.NameServer = wide.as_mut_ptr();
    // SAFETY: settings and the string outlive the synchronous call.
    let status = unsafe { set(guid, &settings) };
    if status != NO_ERROR {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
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

// ---------------------------------------------------------------------------
// System helpers
// ---------------------------------------------------------------------------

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

/// `DnsFlushResolverCache` is what `ipconfig /flushdns` calls; no WMI involved.
pub(super) fn flush_resolver_cache() {
    type FlushFn = unsafe extern "system" fn() -> i32;
    let module: Vec<u16> = "dnsapi.dll\0".encode_utf16().collect();
    // SAFETY: NUL-terminated names; the module stays loaded for the process lifetime.
    let flushed = unsafe {
        let handle = LoadLibraryExW(
            module.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        !handle.is_null()
            && GetProcAddress(handle, c"DnsFlushResolverCache".as_ptr().cast()).is_some_and(
                |proc| {
                    let flush =
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, FlushFn>(proc);
                    flush() != 0
                },
            )
    };
    if !flushed {
        if let Ok(system) = system_directory() {
            let _ = Command::new(format!(r"{system}\ipconfig.exe"))
                .arg("/flushdns")
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }
}

fn system_directory() -> io::Result<String> {
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer length is passed and the result is bounded by it.
    let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if len == 0 || len >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(String::from_utf16_lossy(&buffer[..len]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use winreg::enums::HKEY_CURRENT_USER;

    fn fixture(name: &str) -> (RegKey, String) {
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let path = format!(r"Software\Yilian{name}Test{}", std::process::id());
        root.delete_subkey_all(&path).ok();
        (root, path)
    }

    #[test]
    fn stale_cleanup_removes_only_dead_owned_rules() {
        let (root, path) = fixture("NrptStale");
        let (base, _) = root.create_subkey(&path).unwrap();
        write_rule(&base, "{live}", ".", "10.9.0.1", "yilian-dns-lease:10:20").unwrap();
        write_rule(&base, "{dead}", ".", "10.9.0.1", "yilian-dns-lease:11:21").unwrap();
        // Owned by marker but without a parseable owner: cannot be live.
        let (legacy, _) = base.create_subkey("{legacy}").unwrap();
        legacy.set_value("Comment", &OWNER).unwrap();
        let (foreign, _) = base.create_subkey("{foreign}").unwrap();
        foreign.set_value("Comment", &"corp-vpn").unwrap();
        base.create_subkey("{bare}").unwrap();
        drop((legacy, foreign));

        let liveness = |pid, ticks| {
            if (pid, ticks) == (10, 20) {
                Liveness::Live
            } else {
                Liveness::Dead
            }
        };
        assert!(remove_stale_rules_with(&root, &path, liveness).unwrap());
        let mut left: Vec<_> = base.enum_keys().map(Result::unwrap).collect();
        left.sort();
        assert_eq!(left, ["{bare}", "{foreign}", "{live}"]);
        assert!(owned_rule_present(&root, &path).unwrap());
        assert!(!remove_stale_rules_with(&root, &path, liveness).unwrap());
        drop(base);
        root.delete_subkey_all(&path).unwrap();
        assert!(!remove_stale_rules_with(&root, &path, liveness).unwrap());
    }

    #[test]
    fn rule_matches_nrpt_cmdlet_layout() {
        let (root, path) = fixture("NrptLayout");
        let (base, _) = root.create_subkey(&path).unwrap();
        write_rule(&base, "{rule}", ".", "10.9.0.1", "yilian-dns-lease:1:2").unwrap();
        let rule = base.open_subkey("{rule}").unwrap();
        assert_eq!(rule.get_value::<u32, _>("Version").unwrap(), 2);
        assert_eq!(rule.get_value::<Vec<String>, _>("Name").unwrap(), ["."]);
        assert_eq!(
            rule.get_value::<String, _>("GenericDNSServers").unwrap(),
            "10.9.0.1"
        );
        assert_eq!(rule.get_value::<u32, _>("ConfigOptions").unwrap(), 8);
        assert_eq!(rule.get_value::<String, _>("Comment").unwrap(), OWNER);
        drop((rule, base));
        root.delete_subkey_all(&path).unwrap();
    }

    #[test]
    fn current_process_is_live_and_unknown_or_reused_pid_is_dead() {
        let (pid, ticks) = current_process_identity().unwrap();
        assert_eq!(process_liveness(pid, ticks), Liveness::Live);
        // Same PID with a different start time is a reused PID, not the owner.
        assert_eq!(process_liveness(pid, ticks + 1), Liveness::Dead);
        assert_eq!(process_liveness(u32::MAX - 3, ticks), Liveness::Dead);
        assert_eq!(parse_lease_owner("yilian-dns-lease:42:7"), Some((42, 7)));
        assert_eq!(parse_lease_owner("yilian-dns-lease:x:7"), None);
        assert_eq!(parse_lease_owner("other:42:7"), None);
    }

    #[test]
    fn guardian_removes_key_only_after_owner_pipe_closes() {
        let (root, path) = fixture("Guardian");
        let (base, _) = root.create_subkey(&path).unwrap();
        base.create_subkey("{rule}").unwrap();
        let Guardian {
            mut child,
            _stdin: stdin,
        } = Guardian::spawn(&format!(r"HKCU\{path}\{{rule}}")).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            child.try_wait().unwrap().is_none(),
            "must wait for pipe EOF"
        );
        assert!(base.open_subkey("{rule}").is_ok());
        drop(stdin); // Same as the owner process dying.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(child.try_wait().unwrap().is_some(), "guardian must exit");
        assert!(
            base.open_subkey("{rule}").is_err(),
            "guardian must delete the rule"
        );
        drop(base);
        root.delete_subkey_all(&path).unwrap();
    }

    #[test]
    fn rule_key_names_are_unique_guids() {
        let first = new_rule_key_name();
        assert_ne!(first, new_rule_key_name());
        assert_eq!(first.len(), 38);
        assert!(first.starts_with('{') && first.ends_with('}'));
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
    fn only_configured_static_name_servers_need_reset() {
        let (root, path) = fixture("DnsInterface");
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
    fn unknown_interface_does_not_skip_cleanup() {
        assert!(!matches!(reset_interface_dns(u32::MAX), Ok(false)));
    }

    /// End to end against the real DNS Client service: a registry-only NRPT rule
    /// must take effect and stop applying once deleted. Uses a private namespace and
    /// a local responder, so the machine's normal resolution is never redirected.
    /// Needs elevation (GitHub Windows runners have it); skipped otherwise.
    #[tokio::test]
    async fn registry_nrpt_rule_takes_effect_and_is_released() {
        use hickory_proto::{
            op::Message,
            rr::{rdata::A, RData, Record, RecordType},
        };
        let root = RegKey::predef(HKEY_LOCAL_MACHINE);
        // CI runners are elevated with port 53 free: a skip there would hide a
        // broken takeover, so fail instead.
        let in_ci = std::env::var_os("CI").is_some();
        let Ok((base, _)) = root.create_subkey_with_flags(POLICY_PATH, KEY_ALL_ACCESS) else {
            assert!(!in_ci, "NRPT registry needs elevation");
            eprintln!("skipped: NRPT registry needs elevation");
            return;
        };
        let socket = match tokio::net::UdpSocket::bind("127.0.0.1:53").await {
            Ok(socket) => socket,
            Err(error) => {
                assert!(!in_ci, "cannot bind local DNS responder: {error}");
                eprintln!("skipped: cannot bind local DNS responder: {error}");
                return;
            }
        };
        let answer = Ipv4Addr::new(10, 123, 45, 67);
        let responder = tokio::spawn(async move {
            let mut buffer = [0u8; 512];
            loop {
                let Ok((len, peer)) = socket.recv_from(&mut buffer).await else {
                    return;
                };
                let Ok(query) = Message::from_vec(&buffer[..len]) else {
                    continue;
                };
                let mut reply = Message::response(query.id, query.op_code);
                reply.metadata.recursion_desired = query.metadata.recursion_desired;
                reply.metadata.recursion_available = true;
                reply.add_queries(query.queries.clone());
                if let Some(question) = query.queries.first() {
                    if question.query_type() == RecordType::A {
                        reply.add_answer(Record::from_rdata(
                            question.name().clone(),
                            5,
                            RData::A(A(answer)),
                        ));
                    }
                }
                if let Ok(bytes) = reply.to_vec() {
                    let _ = socket.send_to(&bytes, peer).await;
                }
            }
        });
        let host = "probe.yilian-nrpt-test.example";
        let resolve = || async {
            tokio::time::timeout(Duration::from_secs(8), tokio::net::lookup_host((host, 0)))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|addresses| addresses.map(|a| a.ip()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let rule = new_rule_key_name();
        write_rule(
            &base,
            &rule,
            ".yilian-nrpt-test.example",
            "127.0.0.1",
            "yilian-nrpt-ci-test",
        )
        .unwrap();
        flush_resolver_cache();
        let mut applied = Vec::new();
        for _ in 0..10 {
            applied = resolve().await;
            if applied.contains(&answer.into()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        base.delete_subkey(&rule).unwrap();
        flush_resolver_cache();
        let mut released = resolve().await;
        for _ in 0..10 {
            if !released.contains(&answer.into()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            released = resolve().await;
        }
        responder.abort();
        assert!(
            applied.contains(&answer.into()),
            "registry NRPT rule was not applied: {applied:?}"
        );
        assert!(
            !released.contains(&answer.into()),
            "deleted NRPT rule still applied: {released:?}"
        );
    }
}
