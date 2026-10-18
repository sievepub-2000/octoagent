//! The proxy set in Windows' Internet Options (`HKCU\…\Internet Settings`), for the agent's
//! browser, which goes through its own fencing proxy and has to be told where to go on from there.
//! A proxy script (PAC) is not read: then the browser connects directly.

/// Turns a `ProxyServer` value into `http://host:port`: either one proxy for everything
/// (`127.0.0.1:7890`) or one per scheme (`http=…;https=…;socks=…`), where the HTTPS one is
/// preferred. SOCKS-only settings give `None`.
pub fn parse_proxy_server(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let pick = if value.contains('=') {
        let entry = |scheme: &str| {
            value.split(';').find_map(|part| {
                let (k, v) = part.split_once('=')?;
                (k.trim().eq_ignore_ascii_case(scheme) && !v.trim().is_empty()).then(|| v.trim())
            })
        };
        entry("https").or_else(|| entry("http"))?
    } else {
        value.split(';').next()?.trim()
    };
    let pick = pick.strip_prefix("http://").unwrap_or(pick);
    (!pick.contains("://")).then(|| format!("http://{pick}"))
}

/// The user's proxy when Internet Options has one switched on.
#[cfg(windows)]
pub fn system_proxy() -> Option<String> {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows::core::HSTRING;
    let key = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut enabled = 0u32;
    let mut size = 4u32;
    // SAFETY: reads one DWORD into our local; `size` holds the buffer's length in bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &HSTRING::from("ProxyEnable"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut enabled).cast()),
            Some(&raw mut size),
        )
    };
    if status.is_err() || enabled == 0 {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    let mut size = u32::try_from(buf.len() * 2).ok()?;
    // SAFETY: reads a REG_SZ into `buf`; `size` holds its length in bytes, and is updated to the
    // bytes written (including the terminating null).
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &HSTRING::from("ProxyServer"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&raw mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = (size as usize / 2).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]);
    parse_proxy_server(text.trim_end_matches('\0'))
}

#[cfg(test)]
mod tests {
    use super::parse_proxy_server;

    #[test]
    fn proxy_settings_are_read() {
        assert_eq!(
            parse_proxy_server("127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            parse_proxy_server("http=127.0.0.1:8080;https=127.0.0.1:8443;socks=127.0.0.1:1080").as_deref(),
            Some("http://127.0.0.1:8443")
        );
        assert_eq!(
            parse_proxy_server("http=proxy:3128").as_deref(),
            Some("http://proxy:3128")
        );
        assert_eq!(parse_proxy_server("socks=127.0.0.1:1080"), None);
        assert_eq!(parse_proxy_server("socks5://127.0.0.1:1080"), None);
        assert_eq!(parse_proxy_server(" "), None);
    }
}
