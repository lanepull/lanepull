//! Cutting-edge Windows & cross-platform defense-in-depth security primitives:
//! - Windows Kernel Process Mitigation Policies (DEP, High-Entropy ASLR, Extension Point Disable, Remote Image Block)
//! - Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`) encryption-at-rest for Cookies & Auth headers in SQLite
//! - Automatic NTFS Mark-of-the-Web (`Zone.Identifier`) Alternate Data Stream stamping for Windows SmartScreen
//! - Browser capture SSRF / loopback / metadata IP guard
//! - Safe Windows working-set memory trimming for ultra-low idle footprint

use crate::error::{EngineError, EngineResult};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use url::{Host, Url};
use zeroize::Zeroize;

const DPAPI_PREFIX: &str = "dpapi:v1:";

/// Enables strict Windows kernel exploit mitigations at process startup.
/// Best-effort: policies already locked by OS or unsupported on older builds are safely ignored.
#[cfg(windows)]
pub fn apply_process_mitigations() {
    #[repr(C)]
    struct DepPolicy {
        flags: u32,
        permanent: i32,
    }

    #[repr(C)]
    struct AslrPolicy {
        flags: u32,
    }

    #[repr(C)]
    struct ExtensionPointDisablePolicy {
        flags: u32,
    }

    #[repr(C)]
    struct ImageLoadPolicy {
        flags: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn SetProcessMitigationPolicy(
            mitigation_policy: u32,
            lp_buffer: *const core::ffi::c_void,
            dw_length: usize,
        ) -> i32;
        fn SetDefaultDllDirectories(directory_flags: u32) -> i32;
    }

    unsafe {
        // Restrict DLL search path strictly to System32 to block CWD/app-dir DLL hijacking
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);

        // 0 = ProcessDEPPolicy: Enable (bit 0) + DisableAtlThunkEmulation (bit 1), Permanent = 1
        let dep = DepPolicy {
            flags: 0x03,
            permanent: 1,
        };
        let _ = SetProcessMitigationPolicy(
            0,
            (&dep as *const DepPolicy).cast(),
            core::mem::size_of::<DepPolicy>(),
        );

        // 1 = ProcessASLRPolicy: BottomUp (bit 0) | ForceRelocate (bit 1) | HighEntropy (bit 2)
        let aslr = AslrPolicy { flags: 0x07 };
        let _ = SetProcessMitigationPolicy(
            1,
            (&aslr as *const AslrPolicy).cast(),
            core::mem::size_of::<AslrPolicy>(),
        );

        // 6 = ProcessExtensionPointDisablePolicy: DisableExtensionPoints (bit 0)
        // Blocks legacy AppInit_DLLs & global Windows injection hooks
        let ext = ExtensionPointDisablePolicy { flags: 0x01 };
        let _ = SetProcessMitigationPolicy(
            6,
            (&ext as *const ExtensionPointDisablePolicy).cast(),
            core::mem::size_of::<ExtensionPointDisablePolicy>(),
        );

        // 10 = ProcessImageLoadPolicy: NoRemoteImages (0x1) | NoLowMandatoryLabelImages (0x2) | PreferSystem32Images (0x4)
        let img = ImageLoadPolicy { flags: 0x07 };
        let _ = SetProcessMitigationPolicy(
            10,
            (&img as *const ImageLoadPolicy).cast(),
            core::mem::size_of::<ImageLoadPolicy>(),
        );
    }
}

#[cfg(not(windows))]
pub fn apply_process_mitigations() {}

/// Requests Windows to trim unused pages from the process working set (e.g. when hidden to tray).
#[cfg(windows)]
pub fn trim_process_working_set() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn SetProcessWorkingSetSizeEx(
            h_process: *mut core::ffi::c_void,
            min_size: usize,
            max_size: usize,
            flags: u32,
        ) -> i32;
    }

    unsafe {
        // Passing (-1, -1) asks Windows Memory Manager to flush unused resident pages cleanly
        let _ = SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
    }
}

#[cfg(not(windows))]
pub fn trim_process_working_set() {}

/// Encrypts a UTF-8 headers JSON map using Windows DPAPI (user-scoped LSA master key).
/// On non-Windows targets or empty maps, stores plain `{}`.
pub fn protect_headers_map(headers: &HashMap<String, String>) -> String {
    if headers.is_empty() {
        return "{}".to_string();
    }
    let mut json = match serde_json::to_string(headers) {
        Ok(s) => s,
        Err(_) => return "{}".to_string(),
    };

    #[cfg(windows)]
    {
        let out = dpapi_protect(json.as_bytes()).map(|cipher| format!("{}{}", DPAPI_PREFIX, hex::encode(cipher)));
        json.zeroize();
        // Fail closed on Windows: never persist unencrypted session cookies/auth headers to SQLite
        return out.unwrap_or_else(|| "{}".to_string());
    }

    #[cfg(not(windows))]
    json
}

/// Decrypts DPAPI-protected headers from SQLite (backward-compatible with legacy plaintext JSON).
pub fn unprotect_headers_map(stored: &str) -> HashMap<String, String> {
    let trimmed = stored.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return HashMap::new();
    }

    #[cfg(windows)]
    if let Some(hex_body) = trimmed.strip_prefix(DPAPI_PREFIX) {
        if let Ok(cipher) = hex::decode(hex_body) {
            if let Some(mut plain) = dpapi_unprotect(&cipher) {
                let parsed = match std::str::from_utf8(&plain) {
                    Ok(s) => serde_json::from_str(s).unwrap_or_default(),
                    Err(_) => HashMap::new(),
                };
                plain.zeroize();
                return parsed;
            }
        }
        return HashMap::new();
    }

    serde_json::from_str(trimmed).unwrap_or_default()
}

#[cfg(windows)]
#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[cfg(windows)]
#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        p_data_in: *const DataBlob,
        sz_data_descr: *const u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut core::ffi::c_void,
        p_prompt_struct: *const core::ffi::c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;

    fn CryptUnprotectData(
        p_data_in: *const DataBlob,
        ppsz_data_descr: *mut *mut u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut core::ffi::c_void,
        p_prompt_struct: *const core::ffi::c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(h_mem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
}

#[cfg(windows)]
fn dpapi_protect(plaintext: &[u8]) -> Option<Vec<u8>> {
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    let mut input_copy = plaintext.to_vec();
    let in_blob = DataBlob {
        cb_data: u32::try_from(input_copy.len()).ok()?,
        pb_data: input_copy.as_mut_ptr(),
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: core::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptProtectData(
            &in_blob,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null_mut(),
            core::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    // Zeroize stack copy of plaintext immediately
    for b in &mut input_copy {
        unsafe { core::ptr::write_volatile(b, 0) };
    }

    if ok == 0 || out_blob.pb_data.is_null() {
        return None;
    }

    let result =
        unsafe { core::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec() };
    unsafe {
        LocalFree(out_blob.pb_data.cast());
    }
    Some(result)
}

#[cfg(windows)]
fn dpapi_unprotect(ciphertext: &[u8]) -> Option<Vec<u8>> {
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    let mut input_copy = ciphertext.to_vec();
    let in_blob = DataBlob {
        cb_data: u32::try_from(input_copy.len()).ok()?,
        pb_data: input_copy.as_mut_ptr(),
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: core::ptr::null_mut(),
    };

    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            core::ptr::null_mut(),
            core::ptr::null(),
            core::ptr::null_mut(),
            core::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };

    if ok == 0 || out_blob.pb_data.is_null() {
        return None;
    }

    let slice = unsafe { core::slice::from_raw_parts_mut(out_blob.pb_data, out_blob.cb_data as usize) };
    let result = slice.to_vec();
    for b in slice.iter_mut() {
        unsafe { core::ptr::write_volatile(b, 0) };
    }
    unsafe {
        LocalFree(out_blob.pb_data.cast());
    }
    Some(result)
}

/// Stamps the standard Windows NTFS Mark-of-the-Web (`Zone.Identifier`) Alternate Data Stream
/// (`ZoneId=3` = Internet Zone) so Windows Defender SmartScreen and Office Protected View
/// continue protecting the user on every file downloaded through DManager.
/// Query parameters & userinfo are stripped from URLs to prevent leaking signed tokens into ADS.
#[cfg(windows)]
pub fn apply_mark_of_the_web(file_path: &Path, source_url: &str, referer: Option<&str>) {
    // Canonicalize to preserve \\?\ extended-length prefix so >260 char paths also get MOTW
    let resolved = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
    let ads_path = format!("{}:Zone.Identifier", resolved.to_string_lossy());
    let mut content = String::from("[ZoneTransfer]\r\nZoneId=3\r\n");

    if let Some(clean_host) = strip_url_secrets(source_url) {
        content.push_str(&format!("HostUrl={}\r\n", clean_host));
    }
    if let Some(r) = referer {
        if let Some(clean_ref) = strip_url_secrets(r) {
            content.push_str(&format!("ReferrerUrl={}\r\n", clean_ref));
        }
    }

    // Best-effort: FAT32/exFAT drives do not support NTFS ADS, so ignore errors cleanly.
    let _ = std::fs::write(ads_path, content);
}

#[cfg(not(windows))]
pub fn apply_mark_of_the_web(_file_path: &Path, _source_url: &str, _referer: Option<&str>) {}

fn strip_url_secrets(raw: &str) -> Option<String> {
    let mut parsed = Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || oct[0] == 0
        // CGNAT 100.64.0.0/10
        || (oct[0] == 100 && (oct[1] & 0xC0) == 64)
        // Reserved 240.0.0.0/4
        || oct[0] >= 240
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4);
    }
    let seg = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique Local Addresses fc00::/7 (includes AWS IPv6 IMDS fd00:ec2::254)
        || (seg[0] & 0xFE00) == 0xFC00
        // Link-local fe80::/10
        || (seg[0] & 0xFFC0) == 0xFE80
}

pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6),
    }
}

pub fn is_non_public_url(parsed: &Url) -> bool {
    match parsed.host() {
        Some(Host::Ipv4(v4)) => is_forbidden_ipv4(v4),
        Some(Host::Ipv6(v6)) => is_forbidden_ipv6(v6),
        Some(Host::Domain(dom)) => {
            let clean = dom.trim_end_matches('.').to_ascii_lowercase();
            clean == "localhost"
                || clean.ends_with(".localhost")
                || clean == "metadata.google.internal"
                || clean.parse::<IpAddr>().map(is_forbidden_ip).unwrap_or(false)
        }
        None => true,
    }
}

pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str().map(|s| s.to_ascii_lowercase())
            == b.host_str().map(|s| s.to_ascii_lowercase())
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Guards browser extension `/api/capture` against SSRF to loopback, RFC1918, IPv6-mapped IPv4,
/// CGNAT, link-local, or cloud metadata endpoints.
pub fn validate_capture_url(raw_url: &str) -> EngineResult<()> {
    let parsed = Url::parse(raw_url.trim())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(EngineError::InvalidUrl(
            "Only http:// and https:// URLs can be captured".to_string(),
        ));
    }
    if is_non_public_url(&parsed) {
        return Err(EngineError::InvalidUrl(
            "Capturing loopback, private, or metadata endpoints is blocked by security policy"
                .to_string(),
        ));
    }
    Ok(())
}
