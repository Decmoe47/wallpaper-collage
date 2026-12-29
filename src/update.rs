pub const DOWNLOAD_URL: &str = "https://github.com/Decmoe47/wallpaper-collage/releases/latest";
pub const REPOSITORY_URL: &str = "https://github.com/Decmoe47/wallpaper-collage";

const HOST: &str = "github.com";
const RELEASE_PATH: &str = "/Decmoe47/wallpaper-collage/releases/latest";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    major: u32,
    minor: u32,
    patch: u32,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let base: String = text
            .chars()
            .take_while(|unit| unit.is_ascii_digit() || *unit == '.')
            .collect();
        let mut parts = base.split('.');
        let version = Self {
            major: parts.next()?.parse().ok()?,
            minor: parts.next()?.parse().ok()?,
            patch: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(version)
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).unwrap_or_default()
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

pub fn check() -> Result<Option<Version>, String> {
    let Some(url) = final_url()? else {
        return Ok(None);
    };
    let Some(tag) = tag_of(&url) else {
        return Ok(None);
    };
    Version::parse(&tag).map(Some).ok_or_else(|| {
        tr_format!(
            "无法识别发布版本 {tag}",
            "Unrecognized release version {tag}",
            "バージョン {tag} を認識できません"
        )
    })
}

fn tag_of(location: &str) -> Option<String> {
    let tag: String = location
        .split("/releases/tag/")
        .nth(1)?
        .chars()
        .take_while(|unit| *unit != '?' && *unit != '#')
        .take(32)
        .collect();
    (!tag.is_empty()).then_some(tag)
}

#[cfg(windows)]
fn final_url() -> Result<Option<String>, String> {
    winhttp::final_url()
}

#[cfg(not(windows))]
fn final_url() -> Result<Option<String>, String> {
    Err(tr!(
        "检查更新仅支持 Windows",
        "Update checks require Windows",
        "更新確認は Windows 専用です"
    )
    .to_owned())
}

#[cfg(windows)]
mod winhttp {
    use std::{ffi::c_void, ptr, slice};

    use super::{HOST, RELEASE_PATH};
    use windows_sys::Win32::{
        Foundation::{GetLastError, GlobalFree},
        Networking::WinHttp::{
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY,
            WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_URL,
            WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle,
            WinHttpConnect, WinHttpGetIEProxyConfigForCurrentUser, WinHttpOpen, WinHttpOpenRequest,
            WinHttpQueryHeaders, WinHttpQueryOption, WinHttpReceiveResponse, WinHttpSendRequest,
            WinHttpSetTimeouts,
        },
    };

    const TIMEOUT_MS: i32 = 5_000;

    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    pub(super) fn final_url() -> Result<Option<String>, String> {
        let agent = wide(&format!("wallpaper-collage/{}", crate::version::DISPLAY));
        let host = wide(HOST);
        let method = wide("GET");
        let path = wide(RELEASE_PATH);

        // WinHTTP ignores the system proxy unless it is told to use it, and GitHub is
        // unreachable from a direct connection in some networks.
        let proxy = ie_proxy();
        let session = Handle(unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                if proxy.is_some() {
                    WINHTTP_ACCESS_TYPE_NAMED_PROXY
                } else {
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
                },
                proxy.as_ref().map_or(ptr::null(), |server| server.as_ptr()),
                ptr::null(),
                0,
            )
        });
        if session.0.is_null() {
            return Err(failed(tr!(
                "无法初始化网络会话",
                "Cannot initialize network session",
                "ネットワークセッションを初期化できません"
            )));
        }
        unsafe {
            WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS);
        }
        let connect = Handle(unsafe { WinHttpConnect(session.0, host.as_ptr(), 443, 0) });
        if connect.0.is_null() {
            return Err(failed(tr!(
                "无法连接 GitHub",
                "Cannot connect to GitHub",
                "GitHub に接続できません"
            )));
        }
        let request = Handle(unsafe {
            WinHttpOpenRequest(
                connect.0,
                method.as_ptr(),
                path.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        });
        if request.0.is_null() {
            return Err(failed(tr!(
                "无法创建更新请求",
                "Cannot create update request",
                "更新リクエストを作成できません"
            )));
        }
        if unsafe { WinHttpSendRequest(request.0, ptr::null(), 0, ptr::null(), 0, 0, 0) } == 0 {
            return Err(failed(tr!(
                "无法发送更新请求",
                "Cannot send update request",
                "更新リクエストを送信できません"
            )));
        }
        if unsafe { WinHttpReceiveResponse(request.0, ptr::null_mut()) } == 0 {
            return Err(failed(tr!(
                "未能收到 GitHub 的响应",
                "No response from GitHub",
                "GitHub から応答がありません"
            )));
        }
        let status = status_of(request.0)?;
        if !(200..300).contains(&status) {
            return Err(tr_format!(
                "GitHub 返回了 HTTP {status}",
                "GitHub returned HTTP {status}",
                "GitHub が HTTP {status} を返しました"
            ));
        }
        // `/releases/latest` 会跳到 `/releases/tag/<tag>`，跳转后的地址才是最终版本。
        url_of(request.0).map(Some).ok_or_else(|| {
            tr!(
                "无法读取更新请求的最终地址",
                "Cannot read final update URL",
                "更新先の最終 URL を取得できません"
            )
            .to_owned()
        })
    }

    fn status_of(request: *mut c_void) -> Result<u32, String> {
        let mut status = 0u32;
        let mut length = size_of::<u32>() as u32;
        let sent = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                ptr::null(),
                ptr::from_mut(&mut status).cast(),
                &mut length,
                ptr::null_mut(),
            )
        };
        if sent == 0 {
            return Err(failed(tr!(
                "无法读取响应状态",
                "Cannot read response status",
                "応答ステータスを取得できません"
            )));
        }
        Ok(status)
    }

    fn url_of(request: *mut c_void) -> Option<String> {
        let mut buffer = [0u16; 1024];
        let mut length = size_of_val(&buffer) as u32;
        let sent = unsafe {
            WinHttpQueryOption(
                request,
                WINHTTP_OPTION_URL,
                buffer.as_mut_ptr().cast(),
                &mut length,
            )
        };
        if sent == 0 {
            return None;
        }
        let written = (length as usize / size_of::<u16>()).min(buffer.len());
        let end = buffer[..written]
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(written);
        Some(String::from_utf16_lossy(&buffer[..end]))
    }

    fn ie_proxy() -> Option<Vec<u16>> {
        let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
        let read = unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut config) } != 0;
        let server = if read {
            read_wide(config.lpszProxy)
                .and_then(|raw| pick_proxy(&raw))
                .map(|proxy| wide(&proxy))
        } else {
            None
        };
        unsafe {
            for pointer in [
                config.lpszAutoConfigUrl,
                config.lpszProxy,
                config.lpszProxyBypass,
            ] {
                if !pointer.is_null() {
                    GlobalFree(pointer.cast());
                }
            }
        }
        server
    }

    fn pick_proxy(raw: &str) -> Option<String> {
        let mut plain_http = None;
        for entry in raw.split(';') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            match entry.split_once('=') {
                Some((scheme, address)) => {
                    let address = address.trim();
                    if address.is_empty() {
                        continue;
                    }
                    if scheme.trim().eq_ignore_ascii_case("https") {
                        return Some(address.to_owned());
                    }
                    if scheme.trim().eq_ignore_ascii_case("http") {
                        plain_http.get_or_insert_with(|| address.to_owned());
                    }
                }
                None => return Some(entry.to_owned()),
            }
        }
        plain_http
    }

    fn read_wide(text: *const u16) -> Option<String> {
        if text.is_null() {
            return None;
        }
        let mut length = 0;
        while unsafe { *text.add(length) } != 0 {
            length += 1;
        }
        Some(String::from_utf16_lossy(unsafe {
            slice::from_raw_parts(text, length)
        }))
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain([0]).collect()
    }

    fn failed(action: &str) -> String {
        let code = unsafe { GetLastError() };
        tr_format!(
            "{action}（错误 {code}）",
            "{action} (error {code})",
            "{action}（エラー {code}）"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Version, tag_of};

    #[test]
    fn parses_release_tags() {
        assert_eq!(
            Version::parse("v1.2.3"),
            Some(Version::parse("1.2.3").unwrap())
        );
        assert_eq!(
            Version::parse(" V10.0.9 "),
            Some(Version::parse("10.0.9").unwrap())
        );
        assert_eq!(Version::parse("0.1"), None);
        assert_eq!(Version::parse("0.1.0.4"), None);
    }

    #[test]
    fn ignores_build_suffixes() {
        let version = Version::parse("0.1.1-dev+g1234abcd.dirty").unwrap();
        assert_eq!(version, Version::parse("0.1.1").unwrap());
    }

    #[test]
    fn orders_versions() {
        assert!(Version::parse("0.1.10").unwrap() > Version::parse("0.1.9").unwrap());
        assert!(Version::parse("0.2.0").unwrap() > Version::parse("0.1.99").unwrap());
        assert!(Version::parse("v0.1.0").unwrap() < Version::current());
    }

    #[test]
    fn reads_tag_from_location() {
        assert_eq!(
            tag_of("https://github.com/Decmoe47/wallpaper-collage/releases/tag/v0.1.1"),
            Some("v0.1.1".to_owned())
        );
        assert_eq!(
            tag_of("https://github.com/Decmoe47/wallpaper-collage/releases/tag/v0.1.0?x=1"),
            Some("v0.1.0".to_owned())
        );
        assert_eq!(
            tag_of("https://github.com/Decmoe47/wallpaper-collage/releases"),
            None
        );
    }
}
