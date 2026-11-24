// Copyright The Tenir Authors
// SPDX-License-Identifier: Apache-2.0

//! A browser for the console's scenario: the Chrome of this machine,
//! headless, driven through its DevTools protocol. It opens pages, types
//! and presses keys as a person would, reads what has the focus, sizes its
//! window, and reads the accessibility tree that a screen reader reads.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// Where Chrome is on this machine: `TENIR_SUITE_CHROME`, or macOS's place
/// for it.
pub fn chrome() -> anyhow::Result<PathBuf> {
    if let Ok(path) = std::env::var("TENIR_SUITE_CHROME") {
        return Ok(PathBuf::from(path));
    }
    let mac = PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome");
    if mac.exists() {
        return Ok(mac);
    }
    bail!("no Chrome: install it, or set TENIR_SUITE_CHROME to its binary")
}

/// One headless Chrome, with one page.
pub struct Browser {
    child: Child,
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    session: String,
    next: u64,
    _profile: tempfile::TempDir,
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

impl Browser {
    /// Starts Chrome with an empty profile and a window of `width` by
    /// `height`.
    pub async fn start(width: u32, height: u32) -> anyhow::Result<Self> {
        let profile = tempfile::TempDir::new()?;
        let mut child = Command::new(chrome()?)
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-background-networking",
                &format!("--window-size={width},{height}"),
                &format!("--user-data-dir={}", profile.path().display()),
                "about:blank",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("starting Chrome")?;
        let stderr = child.stderr.take().context("Chrome's error stream")?;
        let mut lines = BufReader::new(stderr).lines();
        let address = tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(line) = lines.next_line().await? {
                if let Some(at) = line.strip_prefix("DevTools listening on ") {
                    return anyhow::Ok(at.trim().to_owned());
                }
            }
            bail!("Chrome stopped before it listened")
        })
        .await
        .context("Chrome did not listen within 30 s")??;
        // Chrome goes on writing to its error stream; it is read to its end.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        let (socket, _) = tokio_tungstenite::connect_async(address.as_str())
            .await
            .context("reaching Chrome's DevTools")?;
        let mut browser = Self {
            child,
            socket,
            session: String::new(),
            next: 0,
            _profile: profile,
        };
        let target = browser
            .send(None, "Target.createTarget", json!({ "url": "about:blank" }))
            .await?;
        let target = target["targetId"].as_str().context("no target")?.to_owned();
        let attached = browser
            .send(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target, "flatten": true }),
            )
            .await?;
        browser.session = attached["sessionId"]
            .as_str()
            .context("no session")?
            .to_owned();
        for domain in ["Page.enable", "Runtime.enable", "Accessibility.enable"] {
            browser.call(domain, json!({})).await?;
        }
        browser.size(width, height).await?;
        Ok(browser)
    }

    async fn send(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> anyhow::Result<Value> {
        self.next += 1;
        let id = self.next;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        self.socket.send(Message::text(message.to_string())).await?;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let next = tokio::time::timeout(left, self.socket.next())
                .await
                .with_context(|| format!("{method}: no answer within 60 s"))?;
            let Some(frame) = next else {
                bail!("{method}: Chrome closed its DevTools");
            };
            let Message::Text(text) = frame? else {
                continue;
            };
            let answer: Value = serde_json::from_str(&text)?;
            if answer["id"] != json!(id) {
                continue;
            }
            if let Some(error) = answer.get("error") {
                bail!("{method}: {error}");
            }
            return Ok(answer["result"].clone());
        }
    }

    /// One call of the protocol on the page.
    pub async fn call(&mut self, method: &str, params: Value) -> anyhow::Result<Value> {
        let session = self.session.clone();
        self.send(Some(&session), method, params).await
    }

    /// The window's size, as a phone's or a desktop's.
    pub async fn size(&mut self, width: u32, height: u32) -> anyhow::Result<()> {
        self.call(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": width < 600 }),
        )
        .await?;
        Ok(())
    }

    /// The default text size, which the console's type follows: 16 is the
    /// browser's own, 32 is twice it.
    pub async fn text_size(&mut self, pixels: u32) -> anyhow::Result<()> {
        self.call(
            "Page.setFontSizes",
            json!({ "fontSizes": { "standard": pixels, "fixed": pixels } }),
        )
        .await?;
        Ok(())
    }

    /// The value of an expression on the page, awaited when it is a promise.
    pub async fn eval(&mut self, expression: &str) -> anyhow::Result<Value> {
        let answer = self
            .call(
                "Runtime.evaluate",
                json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
            )
            .await?;
        if let Some(thrown) = answer.get("exceptionDetails") {
            bail!("the page threw: {thrown}");
        }
        Ok(answer["result"]["value"].clone())
    }

    /// Opens `url`, and waits until the page has loaded.
    pub async fn open(&mut self, url: &str) -> anyhow::Result<()> {
        self.call("Page.navigate", json!({ "url": url })).await?;
        self.loaded().await
    }

    /// Waits until the page that the last action led to has loaded.
    pub async fn loaded(&mut self) -> anyhow::Result<()> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if self.eval("document.readyState").await.ok() == Some(json!("complete")) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        bail!("the page did not load within 30 s")
    }

    /// Waits until `expression` is true on the page.
    pub async fn until(
        &mut self,
        what: &str,
        expression: &str,
        patience: Duration,
    ) -> anyhow::Result<()> {
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline {
            if self.eval(expression).await.ok() == Some(json!(true)) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        bail!("{what}: not within {}s", patience.as_secs())
    }

    /// Presses a key, such as `Tab`, `Enter` or `Escape`, with Shift when
    /// asked.
    pub async fn press(&mut self, key: &str, shift: bool) -> anyhow::Result<()> {
        let code = match key {
            "Tab" => 9,
            "Enter" => 13,
            "Escape" => 27,
            " " => 32,
            _ => 0,
        };
        for kind in ["rawKeyDown", "keyUp"] {
            let mut event = json!({
                "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": code,
                "nativeVirtualKeyCode": code, "modifiers": if shift { 8 } else { 0 },
            });
            if key == "Enter" && kind == "rawKeyDown" {
                event["type"] = json!("keyDown");
                event["text"] = json!("\r");
            }
            self.call("Input.dispatchKeyEvent", event).await?;
        }
        Ok(())
    }

    /// Types text where the focus is.
    pub async fn type_text(&mut self, text: &str) -> anyhow::Result<()> {
        self.call("Input.insertText", json!({ "text": text }))
            .await?;
        Ok(())
    }

    /// The page's text, as a person reads it.
    pub async fn text(&mut self) -> anyhow::Result<String> {
        Ok(self
            .eval("document.body.innerText")
            .await?
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }

    /// A picture of the whole page as it shows now, as a PNG file.
    pub async fn shot(&mut self, path: &Path) -> anyhow::Result<()> {
        let metrics = self.call("Page.getLayoutMetrics", json!({})).await?;
        let size = &metrics["cssContentSize"];
        let clip = json!({
            "x": 0, "y": 0, "scale": 1,
            "width": size["width"].as_f64().unwrap_or(1280.0),
            "height": size["height"].as_f64().unwrap_or(900.0),
        });
        let shot = self
            .call(
                "Page.captureScreenshot",
                json!({ "format": "png", "clip": clip, "captureBeyondViewport": true }),
            )
            .await?;
        let data = shot["data"].as_str().context("Chrome gave no picture")?;
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data)?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    /// The accessibility tree, as a screen reader reads it.
    pub async fn tree(&mut self) -> anyhow::Result<Vec<Value>> {
        let tree = self.call("Accessibility.getFullAXTree", json!({})).await?;
        Ok(tree["nodes"].as_array().cloned().unwrap_or_default())
    }
}
