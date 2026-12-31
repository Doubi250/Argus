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

#[cfg(all(test, windows))]
mod tests {
    use super::ReqwestPluginHttpClient;
    use argus_app::external_plugins::PluginManager;
    use argus_core::plugins::PluginsSettings;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    #[test]
    fn external_polling_and_manual_refresh_leave_language_files_alone() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let languages = dir.join("language");
        std::fs::create_dir(&languages).unwrap();
        let language = languages.join("sample.json");
        std::fs::write(&language, b"{}").unwrap();
        std::fs::write(dir.join("value.txt"), r#"{"id":"room","value":"22"}"#).unwrap();
        let command = json!({
            "id":"local",
            "kind":{"type":"command","program":"cmd.exe","args":["/d", "/c", "type", "value.txt"],"cwd":dir}
        });
        std::fs::write(dir.join("local.json"), command.to_string()).unwrap();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/sample", server.local_addr().unwrap());
        let (sent, received) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            for count in 1..=4 {
                let (mut stream, _) = server.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut header = String::new();
                while !header.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut header).unwrap(), 0);
                }
                assert!(header.starts_with("GET /sample "));
                let body = json!({"items":[{"id":"value","value":count.to_string()}]}).to_string();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                sent.send(count).unwrap();
            }
        });
        let mut settings: PluginsSettings = serde_json::from_value(json!({
            "magpie":{"enabled":false},
            "providers":[{"id":"http","pollSeconds":3,"kind":{"type":"httpJson","url":url}}]
        }))
        .unwrap();
        let manager = PluginManager::spawn(
            settings.clone(),
            dir.to_owned(),
            Arc::new(ReqwestPluginHttpClient::new()),
        );
        let next = || received.recv_timeout(Duration::from_secs(15)).unwrap();
        assert_eq!(next(), 1);
        assert_eq!(next(), 2);
        // With the next scheduled poll an hour away only a manual refresh
        // can produce the last sample.
        settings.providers[0].poll_seconds = 3600;
        manager.update(settings);
        assert_eq!(next(), 3);
        manager.refresh();
        assert_eq!(next(), 4);
        worker.join().unwrap();
        manager.shutdown();
        let source = manager.source();
        let snapshot = source.read().unwrap();
        let readings = snapshot
            .items
            .iter()
            .map(|i| (i.id.as_str(), i.value.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(readings, [("http:value", "4"), ("local:room", "22")]);
        assert!(snapshot.providers.iter().all(|p| p.error.is_none()));
        assert_eq!(std::fs::read(language).unwrap(), b"{}");
    }
}
