use super::ProxyError;
use crate::http::Target;
use rc_core::network::ProxyEndpoint;

/// None denotes a platform without a system route. Some(None) is a system bypass.
#[cfg(not(windows))]
pub(super) fn route(_: &Target) -> Result<Option<Option<ProxyEndpoint>>, ProxyError> {
    Ok(None)
}

#[cfg(windows)]
pub(super) fn route(target: &Target) -> Result<Option<Option<ProxyEndpoint>>, ProxyError> {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    #[repr(C)]
    struct Machine {
        access_type: u32,
        proxy: *mut u16,
        bypass: *mut u16,
    }

    #[repr(C)]
    struct User {
        auto_detect: i32,
        pac: *mut u16,
        proxy: *mut u16,
        bypass: *mut u16,
    }

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpGetDefaultProxyConfiguration(config: *mut Machine) -> i32;
        fn WinHttpGetIEProxyConfigForCurrentUser(config: *mut User) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalFree(value: *mut c_void) -> *mut c_void;
    }

    fn take(value: *mut u16) -> Option<String> {
        if value.is_null() {
            return None;
        }
        // WinHTTP returns an allocated, nul-terminated buffer. Copy just its
        // contents and release the original with the documented allocator.
        unsafe {
            let mut length = 0;
            while *value.add(length) != 0 {
                length += 1;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(value, length));
            let _ = GlobalFree(value.cast());
            Some(text)
        }
    }

    let mut machine = Machine {
        access_type: 0,
        proxy: null_mut(),
        bypass: null_mut(),
    };
    let read = unsafe { WinHttpGetDefaultProxyConfiguration(&mut machine) };
    let proxy = take(machine.proxy);
    let bypass = take(machine.bypass);
    if read == 0 {
        return Err(ProxyError::SystemUnavailable);
    }
    match machine.access_type {
        1 => {} // WINHTTP_ACCESS_TYPE_NO_PROXY
        3 => {
            // WINHTTP_ACCESS_TYPE_NAMED_PROXY
            let proxy = proxy.ok_or(ProxyError::SystemUnavailable)?;
            return parse_named(&proxy, bypass.as_deref(), target).map(Some);
        }
        _ => return Err(ProxyError::SystemUnavailable),
    }

    let mut user = User {
        auto_detect: 0,
        pac: null_mut(),
        proxy: null_mut(),
        bypass: null_mut(),
    };
    let read = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut user) };
    let reason = std::io::Error::last_os_error().raw_os_error();
    let pac = take(user.pac);
    let proxy = take(user.proxy);
    let bypass = take(user.bypass);
    if read == 0 {
        return if reason == Some(2) {
            Ok(None)
        } else {
            Err(ProxyError::SystemUnavailable)
        };
    }
    if pac.is_some_and(|url| !url.trim().is_empty()) {
        return Err(ProxyError::SystemAutoProxyUnsupported);
    }
    if let Some(proxy) = proxy.filter(|proxy| !proxy.trim().is_empty()) {
        return parse_named(&proxy, bypass.as_deref(), target).map(Some);
    }
    if user.auto_detect != 0 && !target.is_loopback() {
        return Err(ProxyError::SystemAutoProxyUnsupported);
    }
    Ok(None)
}

#[cfg(any(windows, test))]
fn parse_named(
    raw: &str,
    bypass: Option<&str>,
    target: &Target,
) -> Result<Option<ProxyEndpoint>, ProxyError> {
    if super::matches_bypass(target, &bypass.unwrap_or_default().replace(';', ","))? {
        return Ok(None);
    }
    let scheme = if target.is_tls() { "https" } else { "http" };
    let mut selected = None;
    let mut generic = None;
    for entry in raw
        .split(';')
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some((protocol, endpoint)) = entry.split_once('=') {
            if protocol.trim().eq_ignore_ascii_case(scheme)
                && selected.replace(endpoint.trim()).is_some()
            {
                return Err(ProxyError::InvalidEndpoint);
            }
        } else if generic.replace(entry).is_some() {
            return Err(ProxyError::InvalidEndpoint);
        }
    }
    let endpoint = selected.or(generic).ok_or(ProxyError::SystemUnavailable)?;
    super::parse_endpoint(endpoint).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_named_proxy_is_scheme_specific_and_has_label_bypass() {
        let target = Target::parse("https://internal.example").unwrap();
        let value = "http=web-proxy.example:8080;https=tunnel.example:81";
        assert!(
            parse_named(value, Some("*.example"), &target)
                .unwrap()
                .is_none()
        );
        let proxy = parse_named(value, Some("*.other"), &target)
            .unwrap()
            .unwrap();
        assert_eq!(proxy.host(), "tunnel.example");
        assert_eq!(proxy.port(), 81);
    }
}
