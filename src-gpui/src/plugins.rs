//! HTTP client port implementation for `argus-app` external plugins.

use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use argus_app::ports::{PluginHttpClient, PluginHttpFailure};
use url::Host;

const MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub(crate) struct ReqwestPluginHttpClient {
    direct: OnceLock<reqwest::Client>,
    proxied: OnceLock<reqwest::Client>,
}

impl ReqwestPluginHttpClient {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn client_for(&self, url: &str) -> &reqwest::Client {
        let is_loopback = url::Url::parse(url).ok().is_some_and(|parsed| {
            matches!(parsed.host(), Some(Host::Domain(h)) if h.eq_ignore_ascii_case("localhost"))
                || matches!(parsed.host(), Some(Host::Ipv4(ip)) if ip.is_loopback())
                || matches!(parsed.host(), Some(Host::Ipv6(ip)) if ip.is_loopback())
        });
        if is_loopback {
            self.direct.get_or_init(|| {
                reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .unwrap_or_default()
            })
        } else {
            self.proxied
                .get_or_init(|| reqwest::Client::builder().build().unwrap_or_default())
        }
    }
}

fn request_failure(error: reqwest::Error) -> PluginHttpFailure {
    PluginHttpFailure {
        timed_out: error.is_timeout(),
        message: error.to_string(),
    }
}

impl PluginHttpClient for ReqwestPluginHttpClient {
    fn get_text(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<String, String> {
        self.get_text_classified(url, headers, timeout)
            .map_err(|error| error.message)
    }

    fn get_text_classified(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<String, PluginHttpFailure> {
        let client = self.client_for(url).clone();
        let url = url.to_owned();
        let headers = headers.to_vec();
        crate::async_runtime::block_on(async move {
            let mut req = client.get(&url).timeout(timeout);
            for (k, v) in &headers {
                if !k.trim().is_empty() {
                    req = req.header(k.trim(), v);
                }
            }
            let mut resp = req.send().await.map_err(request_failure)?;
            let status = resp.status();
            if !status.is_success() {
                return Err(format!("HTTP {status}").into());
            }
            let mut buf = Vec::new();
            while let Some(chunk) = resp.chunk().await.map_err(request_failure)? {
                let remaining = MAX_BODY_BYTES.saturating_sub(buf.len());
                if remaining == 0 {
                    break;
                }
                let take = chunk.len().min(remaining);
                (&chunk[..take])
                    .read_to_end(&mut buf)
                    .map_err(|e| e.to_string())?;
                if buf.len() >= MAX_BODY_BYTES {
                    break;
                }
            }
            String::from_utf8(buf).map_err(|e| PluginHttpFailure::from(e.to_string()))
        })
    }
}
