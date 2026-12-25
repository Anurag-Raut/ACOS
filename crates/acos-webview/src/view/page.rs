//! What an app asks of a loaded page beyond navigation: load data under a base
//! URL, POST, extra headers, zoom, history moves, archives and page dialogs, and
//! the resource and console events behind the client callbacks.

use super::*;

/// The next main document request of a view, and what the app wants from it.
#[derive(Debug, Clone, Default)]
pub struct MainRequest {
    pub headers: Vec<(String, String)>,
    pub post: Option<Vec<u8>>,
    /// The committed page becomes the only history entry.
    pub replace_history: bool,
    document: Option<Document>,
}

#[derive(Debug, Clone)]
struct Document {
    mime: String,
    body: Vec<u8>,
}

#[derive(Debug, Default)]
pub(super) struct MainRequests {
    next: Option<(String, MainRequest)>,
    /// Documents the app loaded under a base URL. The engine asks for them again
    /// on reload and on history moves.
    documents: HashMap<String, Document>,
}

const MAX_DOCUMENTS: usize = 16;

/// How to answer a paused main document request.
#[derive(Debug)]
pub enum MainAnswer {
    Continue(MainRequest),
    Document { mime: String, body: Vec<u8> },
}

/// The bookkeeping of one network request, until it ends.
#[derive(Debug, Clone)]
pub(super) struct Resource {
    url: String,
    method: String,
    main: bool,
}

const MAX_RESOURCES: usize = 4096;

fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    format!("{scheme}://{host}").to_ascii_lowercase()
}

/// Whether a base URL can be the real URL of a document that the app supplies.
fn hosts_documents(url: &str) -> bool {
    ["http://", "https://", "file://"]
        .iter()
        .any(|scheme| url.to_ascii_lowercase().starts_with(scheme))
}

fn escape_pattern(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        if matches!(c, '*' | '?' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Chromium's name for a console call type, as `ConsoleMessage.MessageLevel`.
fn console_level(kind: &str) -> &'static str {
    match kind {
        "error" | "assert" => "error",
        "warning" => "warning",
        "debug" | "verbose" => "debug",
        _ => "log",
    }
}

fn console_text(args: &Value) -> String {
    let texts: Vec<String> = args
        .as_array()
        .into_iter()
        .flatten()
        .map(|arg| match &arg["value"] {
            Value::String(text) => text.clone(),
            Value::Null => arg["description"]
                .as_str()
                .or_else(|| arg["unserializableValue"].as_str())
                .or_else(|| arg["subtype"].as_str())
                .unwrap_or_else(|| arg["type"].as_str().unwrap_or("undefined"))
                .to_string(),
            other => other.to_string(),
        })
        .collect();
    truncate(&texts.join(" "), 4000)
}

/// Whether a document names an `http` address other than an XML namespace.
fn names_http_resource(document: &[u8]) -> bool {
    String::from_utf8_lossy(document)
        .to_ascii_lowercase()
        .split("http://")
        .skip(1)
        .any(|rest| !rest.starts_with("www.w3.org/"))
}

impl View {
    /// `WebView.loadUrl(url, headers)` and `WebView.postUrl`: the extra headers
    /// and the body apply to the main document request only.
    pub fn load_request(&self, url: &str, request: MainRequest) -> Result<Value> {
        self.replace_history
            .store(request.replace_history, Ordering::SeqCst);
        if request.headers.is_empty() && request.post.is_none() {
            self.forget_document(url);
            return self.load_url(url);
        }
        let ticket = self.reserve_navigation_ticket();
        let wait = self.run_navigation_ticket(ticket, || {
            self.forget_document(url);
            self.arm_main_request(url, request)?;
            self.begin_navigation(url, None)
        })?;
        let outcome = self.finish_navigation(wait);
        self.disarm_main_request();
        map_load_outcome(outcome)
    }

    /// `WebView.loadDataWithBaseURL`: the document gets the base URL as its own
    /// URL, so relative links, the origin and page storage work as on Android.
    /// Without a usable base URL it is a `data:` document. An `https` document that
    /// may show `http` content is one too: the engine blocks that content in every
    /// document with an `https` URL of its own, whatever `setMixedContentMode` says.
    pub fn load_document(
        &self,
        data: &str,
        mime: &str,
        encoding: &str,
        base_url: Option<&str>,
    ) -> Result<Value> {
        let base = base_url.map(without_fragment).filter(|base| hosts_documents(base));
        let Some(base) = base else {
            return self.load_data(data, mime, encoding, base_url);
        };
        let body = if encoding == "base64" {
            base64_decode(data)
                .ok_or_else(|| Error::proto(code::BAD_REQUEST, "loadData: invalid base64 data"))?
        } else {
            data.as_bytes().to_vec()
        };
        if base.starts_with("https://") && self.allows_mixed_content() && names_http_resource(&body)
        {
            return self.load_data(data, mime, encoding, base_url);
        }
        let mime = if mime.to_ascii_lowercase().contains("charset=") {
            mime.to_string()
        } else {
            format!("{mime}; charset=utf-8")
        };
        let request = MainRequest {
            document: Some(Document { mime, body }),
            ..MainRequest::default()
        };
        let ticket = self.reserve_navigation_ticket();
        let wait = self.run_navigation_ticket(ticket, || {
            self.arm_main_request(base, request)?;
            self.begin_navigation(base, None)
        })?;
        let outcome = self.finish_navigation(wait);
        self.disarm_main_request();
        let mut loaded = map_load_outcome(outcome)?;
        if let Some(base) = base_url {
            loaded["url"] = json!(base);
        }
        Ok(loaded)
    }

    fn arm_main_request(&self, url: &str, request: MainRequest) -> Result<()> {
        self.main_requests.lock().expect("main requests").next =
            Some((origin_of(url), request));
        self.apply_fetch_patterns()
    }

    fn disarm_main_request(&self) {
        let armed = self
            .main_requests
            .lock()
            .expect("main requests")
            .next
            .take()
            .is_some();
        if armed {
            let _ = self.apply_fetch_patterns();
        }
    }

    fn forget_document(&self, url: &str) {
        self.main_requests
            .lock()
            .expect("main requests")
            .documents
            .remove(without_fragment(url));
    }

    pub(super) fn main_request_armed(&self) -> bool {
        self.main_requests
            .lock()
            .expect("main requests")
            .next
            .is_some()
    }

    /// The patterns that pause the main document requests this module answers.
    pub(super) fn main_request_patterns(&self) -> Vec<Value> {
        let requests = self.main_requests.lock().expect("main requests");
        let pattern = |url: &str| {
            json!({"urlPattern": url, "resourceType": "Document", "requestStage": "Request"})
        };
        if requests.next.is_some() {
            return vec![pattern("*")];
        }
        requests
            .documents
            .keys()
            .map(|url| pattern(&escape_pattern(url)))
            .collect()
    }

    /// The app's answer to a paused main document request, if it has one.
    pub fn answer_main_request(
        &self,
        url: &str,
        method: &str,
        resource_type: &str,
        frame_id: &str,
    ) -> Option<MainAnswer> {
        if !self.is_main_frame_request(resource_type, frame_id) {
            return None;
        }
        let url = without_fragment(url);
        let mut requests = self.main_requests.lock().expect("main requests");
        if requests
            .next
            .as_ref()
            .is_some_and(|(origin, _)| *origin == origin_of(url))
        {
            let (_, request) = requests.next.take()?;
            let Some(document) = request.document else {
                return Some(MainAnswer::Continue(request));
            };
            if requests.documents.len() >= MAX_DOCUMENTS {
                requests.documents.clear();
            }
            requests.documents.insert(url.to_string(), document);
        }
        if method != "GET" {
            return None;
        }
        requests
            .documents
            .get(url)
            .map(|document| MainAnswer::Document {
                mime: document.mime.clone(),
                body: document.body.clone(),
            })
    }

    pub fn continue_main_request(
        &self,
        request_id: &str,
        headers: &Value,
        request: &MainRequest,
    ) -> Result<()> {
        let mut merged: Vec<Value> = if self.cookies_blocked.load(Ordering::SeqCst) {
            headers_without_cookies(headers)
        } else {
            headers
                .as_object()
                .into_iter()
                .flatten()
                .map(|(name, value)| json!({"name": name, "value": value}))
                .collect()
        };
        let mut extra = request.headers.clone();
        if request.post.is_some()
            && !extra.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        {
            extra.push((
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ));
        }
        for (name, value) in extra {
            merged.retain(|header| {
                !header["name"]
                    .as_str()
                    .is_some_and(|known| known.eq_ignore_ascii_case(&name))
            });
            merged.push(json!({"name": name, "value": value}));
        }
        let mut params = json!({"requestId": request_id, "headers": merged});
        if let Some(body) = &request.post {
            params["method"] = json!("POST");
            params["postData"] = json!(base64_encode(body));
        }
        self.call("Fetch.continueRequest", params, self.browser.call_timeout)?;
        Ok(())
    }

    /// `WebView.goBackOrForward`.
    pub fn history_go(&self, delta: i64) -> Result<Value> {
        let (entries, current) = self.navigation_history()?;
        let target = current + delta;
        if target < 0 || target as usize >= entries.len() {
            return Err(Error::proto(
                code::NAVIGATION_FAILED,
                "no history entry in that direction",
            ));
        }
        let entry_id = entries[target as usize]["id"].as_i64().unwrap_or(target);
        self.call(
            "Page.navigateToHistoryEntry",
            json!({"entryId": entry_id}),
            self.browser.call_timeout,
        )?;
        Ok(self.nav.snapshot())
    }

    /// Finish a load that takes the place of the whole history: true when only its
    /// own entry is left. The engine refuses while the commit is still in progress,
    /// so the caller asks at the commit and again at the end of the load.
    pub fn settle_replaced_history(&self) -> bool {
        if !self.replace_history.load(Ordering::SeqCst) {
            return false;
        }
        let entries = self
            .clear_history()
            .ok()
            .and_then(|state| state["entries"].as_array().map(Vec::len));
        let replaced = entries == Some(1);
        if replaced {
            self.replace_history.store(false, Ordering::SeqCst);
        }
        replaced
    }

    /// `WebView.clearHistory`: only the current entry stays.
    pub fn clear_history(&self) -> Result<Value> {
        self.call(
            "Page.resetNavigationHistory",
            json!({}),
            self.browser.call_timeout,
        )?;
        self.history("state")
    }

    /// `WebView.zoomBy` (`factor`) and `WebView.setInitialScale` (`scale`).
    /// The page's own limits apply.
    pub fn zoom(&self, factor: Option<f64>, scale: Option<f64>) -> Result<Value> {
        let limits = self.read_page_scale_limits();
        let current = *self.page_scale.lock().expect("page scale");
        let wanted = scale.unwrap_or(current * factor.unwrap_or(1.0));
        if !wanted.is_finite() || wanted <= 0.0 {
            return Err(Error::proto(code::BAD_REQUEST, "zoom needs a positive scale"));
        }
        let next = if limits.scalable || scale.is_some() {
            wanted.clamp(limits.min, limits.max)
        } else {
            current
        };
        if (next - current).abs() > 0.0001 {
            self.call(
                "Emulation.setPageScaleFactor",
                json!({"pageScaleFactor": next}),
                self.browser.call_timeout,
            )?;
            *self.page_scale.lock().expect("page scale") = next;
        }
        Ok(json!({
            "previous": current, "scale": next,
            "min": limits.min, "max": limits.max, "scalable": limits.scalable,
        }))
    }

    /// `WebView.saveWebArchive`: the page as MHTML.
    pub fn archive(&self) -> Result<Value> {
        self.call(
            "Page.captureSnapshot",
            json!({"format": "mhtml"}),
            self.browser.call_timeout,
        )
    }

    /// `WebView.getCertificate`: the DER chain of the page's server, base64.
    pub fn certificate(&self, origin: &str) -> Result<Value> {
        let res = self.call(
            "Network.getCertificate",
            json!({"origin": origin}),
            self.browser.call_timeout,
        )?;
        Ok(json!({"chain": res["tableNames"]}))
    }

    /// `WebStorage.deleteAllData` (`*`) and `deleteOrigin`.
    pub fn clear_storage(&self, origin: &str) -> Result<()> {
        self.call(
            "Storage.clearDataForOrigin",
            json!({"origin": origin, "storageTypes": "local_storage,indexeddb,websql,cache_storage,service_workers"}),
            self.browser.call_timeout,
        )?;
        Ok(())
    }

    /// `WebStorage.getUsageForOrigin` and `getQuotaForOrigin`.
    pub fn storage_usage(&self, origin: &str) -> Result<Value> {
        let res = self.call(
            "Storage.getUsageAndQuota",
            json!({"origin": origin}),
            self.browser.call_timeout,
        )?;
        Ok(json!({"usage": res["usage"], "quota": res["quota"]}))
    }

    /// Tell the app about the page's requests, for a client that overrides
    /// `onLoadResource`, `onReceivedHttpError` or `onReceivedError`.
    pub fn set_resource_events(&self, enabled: bool) -> Result<()> {
        if enabled {
            self.call("Network.enable", json!({}), self.browser.call_timeout)?;
            self.engine_settings
                .lock()
                .expect("engine settings")
                .network_enabled = true;
        }
        self.resource_events.store(enabled, Ordering::SeqCst);
        if !enabled {
            self.resources.lock().expect("resources").clear();
        }
        Ok(())
    }

    /// Answer the page's open `alert`, `confirm`, `prompt` or `beforeunload`.
    pub fn answer_dialog(&self, accept: bool, text: &str) -> Result<()> {
        self.dialog_open.store(false, Ordering::SeqCst);
        self.close_dialog(accept, text)
    }

    pub(super) fn resource_event(&self, method: &str, p: &Value) -> Vec<ViewEvent> {
        if !self.resource_events.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let id = p["requestId"].as_str().unwrap_or("").to_string();
        let mut resources = self.resources.lock().expect("resources");
        match method {
            "Network.requestWillBeSent" => {
                let url = p["request"]["url"].as_str().unwrap_or("").to_string();
                let main = self.is_main_frame_request(
                    p["type"].as_str().unwrap_or(""),
                    p["frameId"].as_str().unwrap_or(""),
                );
                if resources.len() >= MAX_RESOURCES {
                    resources.clear();
                }
                resources.insert(
                    id,
                    Resource {
                        url: url.clone(),
                        method: p["request"]["method"].as_str().unwrap_or("GET").to_string(),
                        main,
                    },
                );
                vec![ViewEvent::Resource {
                    name: "resource.load",
                    fields: json!({"url": url}),
                }]
            }
            "Network.responseReceived" => {
                let status = p["response"]["status"].as_i64().unwrap_or(0);
                let Some(resource) = resources.get(&id).filter(|_| status >= 400) else {
                    return Vec::new();
                };
                vec![ViewEvent::Resource {
                    name: "resource.httpError",
                    fields: json!({
                        "url": resource.url, "method": resource.method,
                        "isForMainFrame": resource.main, "status": status,
                        "reason": p["response"]["statusText"],
                        "mime": p["response"]["mimeType"],
                        "headers": p["response"]["headers"],
                    }),
                }]
            }
            "Network.loadingFailed" => {
                let Some(resource) = resources.remove(&id) else {
                    return Vec::new();
                };
                if resource.main || p["canceled"].as_bool().unwrap_or(false) {
                    return Vec::new();
                }
                vec![ViewEvent::Resource {
                    name: "resource.error",
                    fields: json!({
                        "url": resource.url, "method": resource.method,
                        "message": p["errorText"],
                    }),
                }]
            }
            "Network.loadingFinished" => {
                resources.remove(&id);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// A console call, an uncaught exception or an engine message, as
    /// `WebChromeClient.onConsoleMessage` gets it (lines count from 1).
    pub(super) fn console_event(&self, method: &str, p: &Value) -> Vec<ViewEvent> {
        let (level, text, url, line) = match method {
            "Runtime.consoleAPICalled" => {
                let frame = &p["stackTrace"]["callFrames"][0];
                (
                    console_level(p["type"].as_str().unwrap_or("log")),
                    console_text(&p["args"]),
                    frame["url"].as_str().unwrap_or("").to_string(),
                    frame["lineNumber"].as_i64().unwrap_or(-1) + 1,
                )
            }
            "Runtime.exceptionThrown" => {
                let details = &p["exceptionDetails"];
                let thrown = details["exception"]["description"]
                    .as_str()
                    .and_then(|text| text.lines().next())
                    .map(str::to_string)
                    .unwrap_or_else(|| console_text(&json!([details["exception"]])));
                let text = details["text"].as_str().unwrap_or("Uncaught");
                (
                    "error",
                    truncate(&format!("{text} {thrown}"), 4000),
                    details["url"].as_str().unwrap_or("").to_string(),
                    details["lineNumber"].as_i64().unwrap_or(-1) + 1,
                )
            }
            _ => {
                let entry = &p["entry"];
                (
                    console_level(entry["level"].as_str().unwrap_or("info")),
                    truncate(entry["text"].as_str().unwrap_or(""), 4000),
                    entry["url"].as_str().unwrap_or("").to_string(),
                    entry["lineNumber"].as_i64().unwrap_or(-1) + 1,
                )
            }
        };
        vec![ViewEvent::Console {
            level,
            text,
            url,
            line: line.max(0),
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_url_hosts_a_document_only_for_a_scheme_the_engine_can_pause() {
        assert!(hosts_documents("https://media.example.invalid/"));
        assert!(hosts_documents("file:///android_asset/"));
        for base in ["", "about:blank", "data:text/html,x", "app://local/", "content://x/"] {
            assert!(!hosts_documents(base), "{base}");
        }
    }

    #[test]
    fn a_main_request_matches_its_own_origin_and_escapes_its_pattern() {
        assert_eq!(origin_of("https://Media.example.com/a?b#c"), "https://media.example.com");
        assert_ne!(origin_of("https://a.example.com/"), origin_of("http://a.example.com/"));
        assert_eq!(escape_pattern("https://a/x?q=*"), "https://a/x\\?q=\\*");
    }

    #[test]
    fn console_text_joins_values_and_descriptions() {
        let args = json!([
            {"type": "string", "value": "n"}, {"type": "number", "value": 3},
            {"type": "object", "description": "Array(2)"}, {"type": "undefined"},
        ]);
        assert_eq!(console_text(&args), "n 3 Array(2) undefined");
        assert_eq!(console_level("assert"), "error");
        assert_eq!(console_level("info"), "log");
    }
}
