//! 自定义图片加载器：
//! - `HttpBytesLoader`：基于 `ureq` 的网络图片抓取，支持环境变量及 Windows 系统代理（WinINET 注册表）与 SOCKS 代理，
//!   并在代理失效时自动直连回退，避免在代理环境下网络图片无法加载；
//! - `SvgImageLoader`：基于 `resvg` 的后台线程 SVG/SVGZ 光栅化加载器，按 `Content-Type`（如 `image/svg+xml`）、
//!   去查询串扩展名或内容嗅探识别 SVG（修复 `img.shields.io` 等无 `.svg` 后缀或带 `?query` 的徽章无法显示），
//!   并懒加载系统字体以正确渲染 SVG `<text>` 与内嵌 `data:` 图标，启动零开销。

use eframe::egui::{
    self, ColorImage, Vec2,
    load::{
        Bytes, BytesLoadResult, BytesLoader, BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint,
    },
    mutex::Mutex,
};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex as StdMutex, OnceLock};
use std::task::Poll;
use std::time::Duration;

const MAX_HTTP_IMAGE_BYTES: u64 = 24 * 1024 * 1024;
const MAX_SVG_RASTER_DIM: f32 = 4096.0;
const HTTP_WORKER_COUNT: usize = 6;
const SVG_WORKER_COUNT: usize = 2;

/// 安装 ThunderMD 的全部图片加载器（幂等，可重复调用）。
pub fn install(ctx: &egui::Context) {
    egui_extras::install_image_loaders(ctx);

    if !ctx.is_loader_installed(HttpBytesLoader::ID) {
        ctx.add_bytes_loader(Arc::new(HttpBytesLoader::default()));
    }
    if !ctx.is_loader_installed(SvgImageLoader::ID) {
        ctx.add_image_loader(Arc::new(SvgImageLoader::default()));
    }
}

// ---------------------------------------------------------------- 轻量后台任务池

type PoolJob = Box<dyn FnOnce() + Send + 'static>;

struct WorkerPool {
    queue: Arc<(StdMutex<VecDeque<PoolJob>>, Condvar)>,
}

impl WorkerPool {
    fn new(name_prefix: &'static str, threads: usize) -> Self {
        let queue = Arc::new((StdMutex::new(VecDeque::<PoolJob>::new()), Condvar::new()));
        for i in 0..threads.max(1) {
            let q = Arc::clone(&queue);
            let _ = std::thread::Builder::new()
                .name(format!("{name_prefix}-{i}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, cv) = &*q;
                            let mut guard = match lock.lock() {
                                Ok(g) => g,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                            while guard.is_empty() {
                                guard = match cv.wait(guard) {
                                    Ok(g) => g,
                                    Err(poisoned) => poisoned.into_inner(),
                                };
                            }
                            guard.pop_front()
                        };
                        if let Some(job) = job {
                            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                        }
                    }
                });
        }
        Self { queue }
    }

    fn spawn(&self, job: impl FnOnce() + Send + 'static) {
        let (lock, cv) = &*self.queue;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.push_back(Box::new(job));
        cv.notify_one();
    }
}

fn http_pool() -> &'static WorkerPool {
    static POOL: OnceLock<WorkerPool> = OnceLock::new();
    POOL.get_or_init(|| WorkerPool::new("thundermd-http-img", HTTP_WORKER_COUNT))
}

fn svg_pool() -> &'static WorkerPool {
    static POOL: OnceLock<WorkerPool> = OnceLock::new();
    POOL.get_or_init(|| WorkerPool::new("thundermd-svg-decode", SVG_WORKER_COUNT))
}

// ---------------------------------------------------------------- 网络抓取加载器（支持系统代理）

#[derive(Clone)]
struct HttpFile {
    bytes: Arc<[u8]>,
    mime: Option<String>,
}

type HttpEntry = Poll<Result<HttpFile, String>>;

#[derive(Default)]
struct HttpBytesLoader {
    cache: Arc<Mutex<HashMap<String, HttpEntry>>>,
}

impl HttpBytesLoader {
    const ID: &'static str = egui::generate_loader_id!(HttpBytesLoader);
}

fn is_http_uri(uri: &str) -> bool {
    uri.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || uri.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn cached_agent_for(proxy: Option<ureq::Proxy>, timeout: Duration) -> ureq::Agent {
    #[derive(Clone, PartialEq, Eq)]
    struct AgentKey {
        proxy: Option<ureq::Proxy>,
        timeout_secs: u64,
    }

    static AGENT_CACHE: OnceLock<StdMutex<Option<(AgentKey, ureq::Agent)>>> = OnceLock::new();
    let key = AgentKey {
        proxy: proxy.clone(),
        timeout_secs: timeout.as_secs(),
    };
    let mutex = AGENT_CACHE.get_or_init(|| StdMutex::new(None));
    if let Ok(guard) = mutex.lock()
        && let Some((cached_key, agent)) = guard.as_ref()
        && *cached_key == key
    {
        return agent.clone();
    }

    let ua = format!(
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) ThunderMD/{}",
        env!("CARGO_PKG_VERSION")
    );
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(8).min(timeout)))
        .http_status_as_error(false)
        .user_agent(ua)
        .proxy(proxy)
        .build()
        .new_agent();

    if let Ok(mut guard) = mutex.lock() {
        *guard = Some((key, agent.clone()));
    }
    agent
}

fn execute_http_get(url: &str, proxy: Option<ureq::Proxy>, timeout: Duration) -> Result<HttpFile, ureq::Error> {
    let agent = cached_agent_for(proxy, timeout);
    let mut resp = agent
        .get(url)
        .header(
            "Accept",
            "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        )
        .call()?;

    let status = resp.status();
    if !status.is_success() {
        return Err(ureq::Error::StatusCode(status.as_u16()));
    }

    let mime = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_HTTP_IMAGE_BYTES)
        .read_to_vec()?;

    Ok(HttpFile {
        bytes: bytes.into(),
        mime,
    })
}

fn is_proxy_transport_error(err: &ureq::Error) -> bool {
    matches!(
        err,
        ureq::Error::Io(_)
            | ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed
            | ureq::Error::Timeout(_)
            | ureq::Error::ConnectProxyFailed(_)
    )
}

fn fetch_http_image(url: &str) -> Result<HttpFile, String> {
    let proxy = resolve_proxy_for_url(url);
    match execute_http_get(url, proxy.clone(), Duration::from_secs(15)) {
        Ok(file) => Ok(file),
        Err(err) if proxy.is_some() && is_proxy_transport_error(&err) => {
            // 系统代理未启动或残留配置导致连接代理失败时，尝试直连回退一次
            match execute_http_get(url, None, Duration::from_secs(8)) {
                Ok(file) => Ok(file),
                Err(_) => Err(format_ureq_error(err)),
            }
        }
        Err(err) => Err(format_ureq_error(err)),
    }
}

fn format_ureq_error(err: ureq::Error) -> String {
    match err {
        ureq::Error::StatusCode(code) => format!("HTTP {code}"),
        other => format!("网络请求失败：{other}"),
    }
}

impl BytesLoader for HttpBytesLoader {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        if !is_http_uri(uri) {
            return Err(LoadError::NotSupported);
        }

        let mut cache = self.cache.lock();
        if let Some(entry) = cache.get(uri).cloned() {
            return match entry {
                Poll::Ready(Ok(file)) => Ok(BytesPoll::Ready {
                    size: None,
                    bytes: Bytes::Shared(file.bytes),
                    mime: file.mime,
                }),
                Poll::Ready(Err(err)) => Err(LoadError::Loading(err)),
                Poll::Pending => Ok(BytesPoll::Pending { size: None }),
            };
        }

        let uri_owned = uri.to_owned();
        cache.insert(uri_owned.clone(), Poll::Pending);
        drop(cache);

        let ctx = ctx.clone();
        let cache = Arc::clone(&self.cache);
        http_pool().spawn(move || {
            // 如果任务排队期间已被 forget，则直接跳过网络请求
            if !cache.lock().contains_key(&uri_owned) {
                return;
            }
            let result = fetch_http_image(&uri_owned);
            let repaint = {
                let mut guard = cache.lock();
                if let Some(slot) = guard.get_mut(&uri_owned) {
                    *slot = Poll::Ready(result);
                    true
                } else {
                    false
                }
            };
            // 先释放 cache 锁再触发 repaint，防止与 Context::has_pending_images 死锁
            if repaint {
                ctx.request_repaint();
            }
        });

        Ok(BytesPoll::Pending { size: None })
    }

    fn forget(&self, uri: &str) {
        let _ = self.cache.lock().remove(uri);
    }

    fn forget_all(&self) {
        self.cache.lock().clear();
    }

    fn byte_size(&self) -> usize {
        self.cache
            .lock()
            .values()
            .map(|entry| match entry {
                Poll::Ready(Ok(file)) => file.bytes.len() + file.mime.as_ref().map_or(0, String::len),
                Poll::Ready(Err(err)) => err.len(),
                Poll::Pending => 0,
            })
            .sum()
    }

    fn has_pending(&self) -> bool {
        self.cache.lock().values().any(Poll::is_pending)
    }
}

// ---------------------------------------------------------------- Windows 系统代理探测

fn split_scheme_and_host(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(ipv6) = host_port.strip_prefix('[') {
        ipv6.split(']').next()?
    } else {
        host_port.split(':').next()?
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host))
}

/// 解析 Windows 注册表 `Internet Settings\ProxyServer` 字符串。
/// 支持：
/// - `127.0.0.1:7890`
/// - `http://127.0.0.1:7890` / `socks5://127.0.0.1:7891`
/// - `http=127.0.0.1:7890;https=127.0.0.1:7890;socks=127.0.0.1:7891`
fn parse_windows_proxy_server(raw: &str, url_scheme: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let normalize_http = |v: &str| -> Option<String> {
        let v = v.trim();
        if v.is_empty() {
            return None;
        }
        if v.contains("://") {
            Some(v.to_string())
        } else {
            Some(format!("http://{v}"))
        }
    };

    let normalize_socks = |v: &str| -> Option<String> {
        let v = v.trim();
        if v.is_empty() {
            return None;
        }
        if v.contains("://") {
            Some(v.to_string())
        } else {
            Some(format!("socks5h://{v}"))
        }
    };

    if trimmed.contains('=') {
        let mut http_val: Option<&str> = None;
        let mut https_val: Option<&str> = None;
        let mut socks_val: Option<&str> = None;
        for part in trimmed.split(';') {
            let Some((k, v)) = part.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match key.as_str() {
                "http" => http_val = Some(val),
                "https" => https_val = Some(val),
                "socks" | "socks5" | "socks4" => socks_val = Some(val),
                _ => {}
            }
        }
        if url_scheme.eq_ignore_ascii_case("https") {
            // WinINET 中 `https=host:port` 表示对 HTTPS 目标走 HTTP CONNECT 代理，本身仍为明文 http:// 代理地址
            https_val
                .and_then(normalize_http)
                .or_else(|| http_val.and_then(normalize_http))
                .or_else(|| socks_val.and_then(normalize_socks))
        } else {
            http_val
                .and_then(normalize_http)
                .or_else(|| socks_val.and_then(normalize_socks))
        }
    } else {
        normalize_http(trimmed)
    }
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_matches(['[', ']']);
    h.eq_ignore_ascii_case("localhost") || h == "127.0.0.1" || h == "::1" || h.starts_with("127.")
}

/// 判断目标主机名是否命中 Windows `ProxyOverride` 绕过规则。
fn matches_proxy_override(host: &str, override_list: &str) -> bool {
    let host_lc = host.trim().trim_matches(['[', ']']).to_ascii_lowercase();
    if host_lc.is_empty() {
        return false;
    }

    for raw_entry in override_list.split([';', ',']) {
        let pat = raw_entry.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if pat == "<local>" {
            if !host_lc.contains('.') || host_lc == "localhost" || host_lc == "127.0.0.1" || host_lc == "::1" {
                return true;
            }
            continue;
        }
        // 去掉可能带有的协议前缀与端口
        let pat = pat.split_once("://").map_or(pat.as_str(), |(_, r)| r);
        let pat = pat.split(':').next().unwrap_or(pat);
        if wildcard_match(pat, &host_lc) {
            return true;
        }
    }
    false
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if !pattern.contains('*') {
        return pattern == text || (pattern.starts_with('.') && text.ends_with(pattern));
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = text;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            let Some(after) = rest.strip_prefix(part) else {
                return false;
            };
            rest = after;
        } else if idx + 1 == parts.len() {
            return rest.ends_with(part);
        } else if let Some(pos) = rest.find(part) {
            rest = &rest[pos + part.len()..];
        } else {
            return false;
        }
    }
    true
}

#[cfg(windows)]
fn read_windows_system_proxy(url: &str) -> Option<ureq::Proxy> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn query_dword(hkey: HKEY, name: &str) -> Option<u32> {
        let wname = to_wide_nul(name);
        let mut kind: REG_VALUE_TYPE = 0;
        let mut val: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wname.as_ptr(),
                std::ptr::null_mut(),
                &raw mut kind,
                (&raw mut val).cast::<u8>(),
                &raw mut size,
            )
        };
        (rc == ERROR_SUCCESS && kind == REG_DWORD).then_some(val)
    }

    fn query_string(hkey: HKEY, name: &str) -> Option<String> {
        let wname = to_wide_nul(name);
        let mut kind: REG_VALUE_TYPE = 0;
        let mut size: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wname.as_ptr(),
                std::ptr::null_mut(),
                &raw mut kind,
                std::ptr::null_mut(),
                &raw mut size,
            )
        };
        if rc != ERROR_SUCCESS || kind != REG_SZ || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let mut actual = size;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wname.as_ptr(),
                std::ptr::null_mut(),
                &raw mut kind,
                buf.as_mut_ptr().cast::<u8>(),
                &raw mut actual,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let len = (actual as usize / 2).min(buf.len());
        let slice = &buf[..len];
        let trimmed = match slice.iter().position(|&c| c == 0) {
            Some(nul) => &slice[..nul],
            None => slice,
        };
        Some(String::from_utf16_lossy(trimmed))
    }

    let (scheme, host) = split_scheme_and_host(url)?;
    if is_loopback_host(host) {
        return None;
    }
    let subkey = to_wide_nul(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey: HKEY = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_QUERY_VALUE, &raw mut hkey) };
    if rc != ERROR_SUCCESS || hkey.is_null() {
        return None;
    }
    let _guard = RegKeyGuard(hkey);

    if query_dword(hkey, "ProxyEnable") != Some(1) {
        return None;
    }
    if let Some(override_list) = query_string(hkey, "ProxyOverride")
        && matches_proxy_override(host, &override_list)
    {
        return None;
    }
    let proxy_server = query_string(hkey, "ProxyServer")?;
    let proxy_uri = parse_windows_proxy_server(&proxy_server, scheme)?;
    ureq::Proxy::new(&proxy_uri).ok()
}

fn resolve_proxy_for_url(url: &str) -> Option<ureq::Proxy> {
    if let Some(proxy) = ureq::Proxy::try_from_env() {
        return Some(proxy);
    }
    #[cfg(windows)]
    {
        read_windows_system_proxy(url)
    }
    #[cfg(not(windows))]
    {
        let _ = url;
        None
    }
}

// ---------------------------------------------------------------- SVG 矢量图加载器

fn shared_svg_fontdb() -> &'static Arc<resvg::usvg::fontdb::Database> {
    static FONTDB: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();
    FONTDB.get_or_init(|| {
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    })
}

/// 提取 URI 路径部分的扩展名（先剥离 `#fragment` 与 `?query`，再取最后路径段的扩展名并小写）。
fn uri_path_extension(uri: &str) -> Option<String> {
    let no_frag = uri.split('#').next().unwrap_or(uri);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    let file_name = no_query.rsplit(['/', '\\']).next()?;
    let (_stem, ext) = file_name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 12 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn is_known_raster_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "avif" | "tif" | "tiff"
    )
}

fn looks_like_raster_magic(bytes: &[u8]) -> bool {
    // PNG / JPEG / GIF / WebP / BMP
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
        || bytes.starts_with(b"BM")
}

fn contains_svg_open_tag(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return false;
    }
    for i in 0..=bytes.len() - 4 {
        if bytes[i] == b'<'
            && bytes[i + 1].eq_ignore_ascii_case(&b's')
            && bytes[i + 2].eq_ignore_ascii_case(&b'v')
            && bytes[i + 3].eq_ignore_ascii_case(&b'g')
        {
            let next = bytes.get(i + 4).copied();
            if next.is_none_or(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
                return true;
            }
        }
    }
    false
}

/// 嗅探字节流是否为 SVG（或带 `.svgz` 扩展名的 gzip 压缩 SVG）。
fn looks_like_svg(bytes: &[u8], ext: Option<&str>) -> bool {
    if bytes.is_empty() || looks_like_raster_magic(bytes) {
        return false;
    }
    // gzip 压缩的 .svgz
    if bytes.starts_with(&[0x1F, 0x8B]) && ext == Some("svgz") {
        return true;
    }
    let slice = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let head = &slice[..slice.len().min(4096)];
    let text = String::from_utf8_lossy(head);
    let trimmed = text.trim_start();
    if trimmed.is_empty() || !trimmed.starts_with('<') {
        return false;
    }
    if contains_svg_open_tag(&trimmed[..trimmed.len().min(8)]) {
        return true;
    }
    let prefix_lc = trimmed[..trimmed.len().min(16)].to_ascii_lowercase();
    if prefix_lc.starts_with("<?xml") || prefix_lc.starts_with("<!--") || prefix_lc.starts_with("<!doctype") {
        return contains_svg_open_tag(trimmed);
    }
    false
}

fn is_svg_content(uri: &str, mime: Option<&str>, bytes: &[u8]) -> bool {
    let ext = uri_path_extension(uri);
    if let Some(m) = mime {
        let media_type = m.split(';').next().unwrap_or(m).trim().to_ascii_lowercase();
        if media_type == "image/svg+xml" || media_type.contains("svg") {
            return true;
        }
        if media_type.starts_with("image/") {
            return false;
        }
    }
    if matches!(ext.as_deref(), Some("svg" | "svgz")) && !looks_like_raster_magic(bytes) {
        return true;
    }
    looks_like_svg(bytes, ext.as_deref())
}

fn local_svg_parent_dir(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .get(..7)
        .filter(|p| p.eq_ignore_ascii_case("file://"))
        .map(|_| &uri[7..])?;
    let no_frag = rest.split('#').next().unwrap_or(rest);
    let no_query = no_frag.split('?').next().unwrap_or(no_frag);
    let local_raw = if let Some(after_slash) = no_query.strip_prefix('/') {
        let b = after_slash.as_bytes();
        if b.first().is_some_and(u8::is_ascii_alphabetic) && b.get(1) == Some(&b':') {
            after_slash
        } else {
            no_query
        }
    } else {
        no_query
    };
    let decoded = crate::markdown::percent_decode(local_raw);
    Path::new(&decoded).parent().map(Path::to_path_buf)
}

fn rasterize_svg_bytes(uri: &str, svg_bytes: &[u8], size_hint: SizeHint) -> Result<Arc<ColorImage>, String> {
    let mut options = resvg::usvg::Options {
        fontdb: Arc::clone(shared_svg_fontdb()),
        languages: vec!["zh".to_string(), "zh-CN".to_string(), "en".to_string()],
        ..Default::default()
    };
    if let Some(dir) = local_svg_parent_dir(uri) {
        options.resources_dir = Some(dir);
    } else {
        // 远程或内存 SVG 禁止通过 <image href="本地路径"> 读取本机文件，但保留 data: URI（如 shields.io 徽标图标）
        options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    }

    let tree = resvg::usvg::Tree::from_data(svg_bytes, &options).map_err(|err| format!("SVG 解析失败：{err}"))?;
    let src_w = tree.size().width();
    let src_h = tree.size().height();
    if !src_w.is_finite() || !src_h.is_finite() || src_w <= 0.0 || src_h <= 0.0 {
        return Err("SVG 尺寸无效".to_string());
    }
    let source_size = Vec2::new(src_w, src_h);

    let mut scaled = match size_hint {
        SizeHint::Size {
            width,
            height,
            maintain_aspect_ratio,
        } => {
            if maintain_aspect_ratio {
                let mut s = source_size * (width as f32 / source_size.x);
                if s.y > height as f32 {
                    s *= height as f32 / s.y;
                }
                s
            } else {
                Vec2::new(width as f32, height as f32)
            }
        }
        SizeHint::Height(h) => source_size * (h as f32 / source_size.y),
        SizeHint::Width(w) => source_size * (w as f32 / source_size.x),
        SizeHint::Scale(scale) => scale.into_inner() * source_size,
    };

    if !scaled.x.is_finite() || !scaled.y.is_finite() || scaled.x <= 0.0 || scaled.y <= 0.0 {
        scaled = source_size;
    }
    let max_side = scaled.x.max(scaled.y);
    if max_side > MAX_SVG_RASTER_DIM {
        scaled *= MAX_SVG_RASTER_DIM / max_side;
    }

    let w = (scaled.x.round() as u32).max(1);
    let h = (scaled.y.round() as u32).max(1);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h).ok_or_else(|| format!("无法创建 SVG 位图（{w}x{h}）"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(w as f32 / source_size.x, h as f32 / source_size.y),
        &mut pixmap.as_mut(),
    );

    let image =
        ColorImage::from_rgba_premultiplied([w as usize, h as usize], pixmap.data()).with_source_size(source_size);
    Ok(Arc::new(image))
}

#[derive(Clone)]
struct SvgEntry {
    last_used: u64,
    state: Poll<Result<Arc<ColorImage>, String>>,
}

#[derive(Default)]
struct SvgState {
    pass_index: u64,
    cache: HashMap<String, HashMap<SizeHint, SvgEntry>>,
}

#[derive(Default)]
struct SvgImageLoader {
    state: Arc<Mutex<SvgState>>,
}

impl SvgImageLoader {
    const ID: &'static str = egui::generate_loader_id!(SvgImageLoader);
}

impl ImageLoader for SvgImageLoader {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, ctx: &egui::Context, uri: &str, size_hint: SizeHint) -> ImageLoadResult {
        // 动图帧 URI（如 foo.webp#0 / foo.gif#0）交给位图/动图加载器
        if egui::decode_animated_image_uri(uri).is_ok() {
            return Err(LoadError::NotSupported);
        }

        // 本地 file:// 或内置 bytes:// 若带有明确的位图扩展名，直接放行给 ImageCrateLoader
        let is_local_or_bytes = uri.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://"))
            || uri.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("bytes://"));
        if is_local_or_bytes
            && let Some(ext) = uri_path_extension(uri)
            && is_known_raster_ext(&ext)
        {
            return Err(LoadError::NotSupported);
        }

        {
            let mut state = self.state.lock();
            let pass = state.pass_index;
            if let Some(bucket) = state.cache.get_mut(uri)
                && let Some(entry) = bucket.get_mut(&size_hint)
            {
                entry.last_used = pass;
                return match &entry.state {
                    Poll::Ready(Ok(img)) => Ok(ImagePoll::Ready { image: Arc::clone(img) }),
                    Poll::Ready(Err(err)) => Err(LoadError::Loading(err.clone())),
                    Poll::Pending => Ok(ImagePoll::Pending { size: None }),
                };
            }
        }

        let (bytes, mime) = match ctx.try_load_bytes(uri) {
            Ok(BytesPoll::Ready { bytes, mime, .. }) => (bytes, mime),
            Ok(BytesPoll::Pending { size }) => return Ok(ImagePoll::Pending { size }),
            Err(err) => return Err(err),
        };

        if !is_svg_content(uri, mime.as_deref(), &bytes) {
            return Err(LoadError::NotSupported);
        }

        {
            let mut state = self.state.lock();
            let pass = state.pass_index;
            let bucket = state.cache.entry(uri.to_owned()).or_default();
            if let Some(entry) = bucket.get_mut(&size_hint) {
                entry.last_used = pass;
                return match &entry.state {
                    Poll::Ready(Ok(img)) => Ok(ImagePoll::Ready { image: Arc::clone(img) }),
                    Poll::Ready(Err(err)) => Err(LoadError::Loading(err.clone())),
                    Poll::Pending => Ok(ImagePoll::Pending { size: None }),
                };
            }
            bucket.insert(
                size_hint,
                SvgEntry {
                    last_used: pass,
                    state: Poll::Pending,
                },
            );
        }

        let uri_owned = uri.to_owned();
        let state_arc = Arc::clone(&self.state);
        let ctx = ctx.clone();
        svg_pool().spawn(move || {
            let result = rasterize_svg_bytes(&uri_owned, &bytes, size_hint);
            let repaint = {
                let mut state = state_arc.lock();
                if let Some(bucket) = state.cache.get_mut(&uri_owned)
                    && let Some(entry) = bucket.get_mut(&size_hint)
                {
                    entry.state = Poll::Ready(result);
                    true
                } else {
                    false
                }
            };
            if repaint {
                ctx.request_repaint();
            }
        });

        Ok(ImagePoll::Pending { size: None })
    }

    fn forget(&self, uri: &str) {
        let _ = self.state.lock().cache.remove(uri);
    }

    fn forget_all(&self) {
        self.state.lock().cache.clear();
    }

    fn end_pass(&self, pass_index: u64) {
        let mut state = self.state.lock();
        state.pass_index = pass_index;
        state.cache.retain(|_, bucket| {
            if bucket.len() >= 2 {
                bucket.retain(|_, entry| entry.state.is_pending() || pass_index <= entry.last_used + 1);
            }
            !bucket.is_empty()
        });
    }

    fn byte_size(&self) -> usize {
        self.state
            .lock()
            .cache
            .values()
            .flat_map(|bucket| bucket.values())
            .map(|entry| match &entry.state {
                Poll::Ready(Ok(img)) => img.pixels.len() * std::mem::size_of::<egui::Color32>(),
                Poll::Ready(Err(err)) => err.len(),
                Poll::Pending => 0,
            })
            .sum()
    }

    fn has_pending(&self) -> bool {
        self.state
            .lock()
            .cache
            .values()
            .flat_map(|bucket| bucket.values())
            .any(|entry| entry.state.is_pending())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn uri_extension_ignores_query_and_fragment() {
        assert_eq!(
            uri_path_extension("https://img.shields.io/badge/License-MIT-green.svg"),
            Some("svg".to_string())
        );
        assert_eq!(
            uri_path_extension("https://example.com/icon.SVG?raw=1#section"),
            Some("svg".to_string())
        );
        assert_eq!(
            uri_path_extension("https://img.shields.io/badge/Tauri-v2-FFC131?logo=tauri&logoColor=black"),
            None
        );
        assert_eq!(
            uri_path_extension("file:///C:/Users/demo/assets/shot.webp"),
            Some("webp".to_string())
        );
    }

    #[test]
    fn svg_detection_handles_mime_extension_and_sniffing() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="20"><rect width="80" height="20" fill="#555"/></svg>"##;
        let xml_svg = br#"<?xml version="1.0" encoding="UTF-8"?>
<!-- comment -->
<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><rect width="40" height="20"/></svg>"#;
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

        // 无 .svg 后缀 + image/svg+xml（shields.io 常见形式）
        assert!(is_svg_content(
            "https://img.shields.io/badge/Tauri-v2-FFC131?logo=tauri",
            Some("image/svg+xml;charset=utf-8"),
            svg
        ));
        // 无 .svg 后缀 + 无 MIME，但内容是 SVG
        assert!(is_svg_content("https://example.com/badge", None, xml_svg));
        // 明确 PNG MIME 不误判为 SVG
        assert!(!is_svg_content("https://example.com/badge", Some("image/png"), png));
        // 伪装 .svg 扩展名的 PNG 不误判为 SVG
        assert!(!is_svg_content("https://example.com/fake.svg", None, png));
    }

    #[test]
    fn windows_proxy_server_parsing_handles_all_formats() {
        assert_eq!(
            parse_windows_proxy_server("127.0.0.1:7890", "https").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            parse_windows_proxy_server("http://127.0.0.1:7890", "https").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:7892", "https")
                .as_deref(),
            Some("http://127.0.0.1:7891")
        );
        assert_eq!(
            parse_windows_proxy_server("http=127.0.0.1:7890;https=127.0.0.1:7891", "http").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            parse_windows_proxy_server("socks=127.0.0.1:1080", "https").as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
        assert_eq!(parse_windows_proxy_server("   ", "https"), None);
    }

    #[test]
    fn proxy_override_matches_local_and_wildcards() {
        assert!(matches_proxy_override("localhost", "localhost;127.*;<local>"));
        assert!(matches_proxy_override("127.0.0.1", "localhost;127.*;<local>"));
        assert!(matches_proxy_override("intranet", "<local>"));
        assert!(matches_proxy_override("api.corp.local", "*.corp.local"));
        assert!(!matches_proxy_override(
            "img.shields.io",
            "localhost;127.*;*.corp.local;<local>"
        ));
    }

    fn b64_encode(input: &[u8]) -> String {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = *chunk.get(1).unwrap_or(&0) as u32;
            let b2 = *chunk.get(2).unwrap_or(&0) as u32;
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[((n >> 6) & 0x3F) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(n & 0x3F) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    #[test]
    fn svg_loader_renders_extensionless_http_badge_with_text_and_embedded_data_icon() {
        // 构造类似 shields.io 的无 .svg 扩展名 + 查询串 + <text> + base64 内嵌 SVG 图标的本地 HTTP 响应
        let icon_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 14 14"><circle cx="7" cy="7" r="6" fill="#000"/></svg>"##;
        let icon_b64 = b64_encode(icon_svg.as_bytes());
        let badge_svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="20">
                <rect width="56" height="20" fill="#555"/>
                <rect x="56" width="40" height="20" fill="#ffc131"/>
                <image x="4" y="3" width="14" height="14" href="data:image/svg+xml;base64,{icon_b64}"/>
                <text x="76" y="14" fill="#000" text-anchor="middle" font-family="Verdana,Arial,sans-serif" font-size="11">v2</text>
            </svg>"##
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = badge_svg.into_bytes();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/svg+xml;charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&body);
                let _ = stream.flush();
            }
        });

        let ctx = egui::Context::default();
        install(&ctx);

        let uri = format!("http://127.0.0.1:{port}/badge/Tauri-v2-FFC131?logo=tauri&logoColor=black");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut loaded: Option<Arc<ColorImage>> = None;
        while std::time::Instant::now() < deadline {
            match ctx.try_load_image(&uri, SizeHint::Scale(2.0.into())) {
                Ok(ImagePoll::Ready { image }) => {
                    loaded = Some(image);
                    break;
                }
                Ok(ImagePoll::Pending { .. }) => std::thread::sleep(Duration::from_millis(15)),
                Err(err) => panic!("expected extensionless SVG badge to load, got error: {err}"),
            }
        }
        let _ = server.join();

        let img = loaded.expect("SVG badge did not finish loading within timeout");
        // Scale(2.0) 下 96x20 逻辑尺寸应光栅化为 192x40 物理像素，同时保留 96x20 源尺寸
        assert_eq!(img.size, [192, 40]);
        assert_eq!(img.source_size, Vec2::new(96.0, 20.0));
        // 确认右侧黄色色块及在其上渲染的深色 <text> 文字像素均存在（证明系统字体已生效）
        let mut yellow_pixels = 0usize;
        let mut dark_text_pixels = 0usize;
        for y in 4..36 {
            for x in 118..188 {
                let p = img.pixels[y * 192 + x];
                if p.a() > 200 && p.r() > 200 && p.g() > 150 && p.b() < 100 {
                    yellow_pixels += 1;
                }
                if p.a() > 200 && p.r() < 80 && p.g() < 80 && p.b() < 80 {
                    dark_text_pixels += 1;
                }
            }
        }
        assert!(yellow_pixels > 100, "expected yellow badge background pixels");
        assert!(
            dark_text_pixels > 10,
            "expected <text> glyphs to render dark pixels on badge, got {dark_text_pixels}"
        );
    }

    #[test]
    fn local_file_svg_loads_correctly() {
        let dir = std::env::temp_dir().join(format!("thundermd_svg_file_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let svg_path = dir.join("badge.svg");
        std::fs::write(
            &svg_path,
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="60" height="20"><rect width="60" height="20" fill="#2ea44f"/></svg>"##,
        )
        .unwrap();

        let ctx = egui::Context::default();
        install(&ctx);
        let uri = crate::preview::file_uri(&svg_path);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut loaded: Option<Arc<ColorImage>> = None;
        while std::time::Instant::now() < deadline {
            match ctx.try_load_image(&uri, SizeHint::default()) {
                Ok(ImagePoll::Ready { image }) => {
                    loaded = Some(image);
                    break;
                }
                Ok(ImagePoll::Pending { .. }) => std::thread::sleep(Duration::from_millis(15)),
                Err(err) => panic!("expected local SVG file to load, got: {err}"),
            }
        }
        let _ = std::fs::remove_dir_all(&dir);

        let img = loaded.expect("local SVG file did not finish loading");
        assert_eq!(img.size, [60, 20]);
        assert!(img.pixels.iter().any(|p| p.g() > 140 && p.r() < 80));
    }

    #[test]
    fn svg_loader_falls_through_to_raster_loader_for_extensionless_png() {
        let mut png_bytes = Vec::new();
        let raw = image::RgbaImage::from_raw(
            2,
            2,
            vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255],
        )
        .unwrap();
        raw.write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    png_bytes.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&png_bytes);
                let _ = stream.flush();
            }
        });

        let ctx = egui::Context::default();
        install(&ctx);

        let uri = format!("http://127.0.0.1:{port}/avatar?id=42");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut loaded: Option<Arc<ColorImage>> = None;
        while std::time::Instant::now() < deadline {
            match ctx.try_load_image(&uri, SizeHint::default()) {
                Ok(ImagePoll::Ready { image }) => {
                    loaded = Some(image);
                    break;
                }
                Ok(ImagePoll::Pending { .. }) => std::thread::sleep(Duration::from_millis(15)),
                Err(err) => panic!("expected extensionless PNG to fall through to raster loader, got: {err}"),
            }
        }
        let _ = server.join();

        let img = loaded.expect("extensionless PNG did not finish loading");
        assert_eq!(img.size, [2, 2]);
    }
}
