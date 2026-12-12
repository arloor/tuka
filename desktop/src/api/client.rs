use crate::api::types::*;
use crate::sidecar::DaemonEndpoint;
use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use reqwest::{Client, Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Instant;

// Keep preview transfers within the same object limit as daemon/internal/localmedia.
pub(crate) const MAX_MEDIA_BYTES: usize = 50 << 20;
const SESSION_RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

#[derive(Default)]
pub(crate) struct SessionHttpTiming {
    pub started_at: Option<Instant>,
    pub finished_at: Option<Instant>,
    pub status: Option<u16>,
    pub response_bytes: Option<usize>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SessionListQuery<'a> {
    pub query: &'a str,
    pub project: Option<&'a str>,
    pub unread: bool,
    pub archived: bool,
    pub pinned: Option<bool>,
    pub expanded: bool,
    pub limit_override: Option<usize>,
}

#[derive(Clone)]
pub struct ApiClient {
    http: Client,
    endpoint: Arc<RwLock<DaemonEndpoint>>,
}

impl ApiClient {
    pub fn new(endpoint: DaemonEndpoint) -> Self {
        let http = Client::builder()
            .no_proxy()
            .build()
            .expect("build reqwest client");
        Self {
            http,
            endpoint: Arc::new(RwLock::new(endpoint)),
        }
    }

    pub fn update_endpoint(&self, endpoint: DaemonEndpoint) {
        *self.endpoint.write().unwrap() = endpoint;
    }

    pub fn endpoint(&self) -> DaemonEndpoint {
        self.endpoint.read().unwrap().clone()
    }

    /// Resolves a relative `/api/chat/media/...` or `tuka-media://<sha256>` URI
    /// to a loopback URL carrying the daemon auth token.
    pub fn authenticated_media_url(&self, raw_url: &str) -> String {
        let ep = self.endpoint();
        let trimmed = raw_url.trim();
        if let Some(id) = trimmed.strip_prefix("tuka-media://") {
            let id = id.trim_matches('/');
            if !id.is_empty() {
                return format!(
                    "{}/api/chat/media/{}?token={}",
                    ep.base_url,
                    url_encode(id),
                    url_encode(&ep.token)
                );
            }
        }
        if trimmed.starts_with('/') {
            let sep = if trimmed.contains('?') { '&' } else { '?' };
            format!(
                "{}{trimmed}{sep}token={}",
                ep.base_url,
                url_encode(&ep.token)
            )
        } else {
            trimmed.to_string()
        }
    }

    /// Resolves an external `http(s)://` image URL through `tukad`'s image proxy
    /// so clients inherit SSRF checks, MIME sniffing, and local caching.
    pub fn authenticated_image_proxy_url(&self, target_url: &str) -> String {
        let ep = self.endpoint();
        format!(
            "{}/api/chat/image_proxy?url={}&token={}",
            ep.base_url,
            url_encode(target_url.trim()),
            url_encode(&ep.token)
        )
    }

    /// Resolves a workspace or subagent screenshot path through `tukad`'s
    /// `/api/chat/workspace/file` endpoint with daemon-enforced path policy.
    pub fn authenticated_workspace_file_url(&self, raw_path: &str) -> String {
        let ep = self.endpoint();
        format!(
            "{}/api/chat/workspace/file?path={}&token={}",
            ep.base_url,
            url_encode(raw_path.trim()),
            url_encode(&ep.token)
        )
    }

    pub async fn download_preview_image(
        &self,
        source: &str,
    ) -> Result<std::sync::Arc<gpui::Image>> {
        let endpoint = self.endpoint();
        let origin = reqwest::Url::parse(&endpoint.base_url)?;
        let mut url = reqwest::Url::parse(source).map_err(|_| anyhow::anyhow!("图片地址无效"))?;
        anyhow::ensure!(
            url.origin() == origin.origin()
                && (url.path().starts_with("/api/chat/media/")
                    || url.path() == "/api/chat/image_proxy"
                    || url.path() == "/api/chat/workspace/file"),
            "图片未通过本地媒体服务加载"
        );
        let query = url
            .query_pairs()
            .filter(|(key, _)| key != "token")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        url.set_query(None);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let response = self
            .http
            .get(url)
            .bearer_auth(endpoint.token)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("无法连接本地媒体服务"))?;
        anyhow::ensure!(
            response.status().is_success(),
            "媒体服务返回 {}",
            response.status()
        );
        let format = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                gpui::ImageFormat::from_mime_type(value.split(';').next().unwrap_or("").trim())
            })
            .ok_or_else(|| anyhow::anyhow!("不支持此图片格式"))?;
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        use futures_util::StreamExt as _;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| anyhow::anyhow!("下载图片中断"))?;
            anyhow::ensure!(
                bytes.len() + chunk.len() <= MAX_MEDIA_BYTES,
                "图片超过 50 MiB"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(std::sync::Arc::new(gpui::Image::from_bytes(format, bytes)))
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let ep = self.endpoint();
        let url = format!("{}{path}", ep.base_url);
        let mut req = self.http.request(method, url);
        if !ep.token.is_empty() {
            req = req.bearer_auth(&ep.token);
        }
        req.header("X-Tuke-User-ID", "local")
    }

    async fn check_json<T: serde::de::DeserializeOwned>(
        resp: reqwest::Response,
        timing: Option<&mut SessionHttpTiming>,
    ) -> Result<T> {
        let status = resp.status();
        let text = resp.text().await.context("read HTTP response body");
        if let Some(timing) = timing {
            timing.finished_at = Some(Instant::now());
            timing.status = Some(status.as_u16());
            timing.response_bytes = text.as_ref().ok().map(String::len);
        }
        let text = text?;
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                if !err.message.is_empty() {
                    return Err(anyhow!("{}", err.message));
                }
            }
            return Err(anyhow!("HTTP {status}: {text}"));
        }
        serde_json::from_str(&text).with_context(|| format!("decode JSON: {text}"))
    }

    pub async fn list_projects(&self) -> Result<Vec<Project>> {
        #[derive(Deserialize)]
        struct Wrap {
            projects: Vec<Project>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/projects")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.projects)
    }

    pub async fn save_project(&self, id: &str, name: &str, roots: &[String]) -> Result<Project> {
        #[derive(Deserialize)]
        struct Wrap {
            project: Project,
        }
        let (method, path) = if id.is_empty() {
            (Method::POST, "/api/chat/projects".to_string())
        } else {
            (
                Method::PUT,
                format!("/api/chat/projects/{}", url_encode(id)),
            )
        };
        let resp = self
            .request(method, &path)
            .json(&json!({"name":name,"roots":roots}))
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.project)
    }

    pub async fn delete_project(&self, id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::DELETE,
                &format!("/api/chat/projects/{}", url_encode(id)),
            )
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "delete project failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn workspace_context(
        &self,
        project: &str,
        session: &str,
    ) -> Result<WorkspaceContext> {
        let path = format!(
            "/api/chat/workspace?projectId={}&sessionId={}",
            url_encode(project),
            url_encode(session)
        );
        Self::check_json(self.request(Method::GET, &path).send().await?, None).await
    }

    pub async fn workspace_git_status(
        &self,
        project: &str,
        session: &str,
    ) -> Result<WorkspaceGitStatus> {
        let path = format!(
            "/api/chat/workspace/git?projectId={}&sessionId={}",
            url_encode(project),
            url_encode(session)
        );
        Self::check_json(self.request(Method::GET, &path).send().await?, None).await
    }

    pub async fn workspace_git_diff(
        &self,
        project: &str,
        session: &str,
        file_path: &str,
    ) -> Result<WorkspaceGitDiff> {
        let path = format!(
            "/api/chat/workspace/diff?projectId={}&sessionId={}&path={}",
            url_encode(project),
            url_encode(session),
            url_encode(file_path)
        );
        Self::check_json(self.request(Method::GET, &path).send().await?, None).await
    }

    pub async fn list_models(&self) -> Result<ModelsResponse> {
        let resp = self.request(Method::GET, "/api/chat/models").send().await?;
        Self::check_json(resp, None).await
    }

    pub async fn list_sessions(&self, query: SessionListQuery<'_>) -> Result<SessionListResponse> {
        let limit = if query.expanded {
            100
        } else if let Some(limit) = query.limit_override {
            limit.clamp(1, 100)
        } else if query.project.is_some() {
            PROJECT_TASK_PREVIEW_LIMIT
        } else {
            TASK_PREVIEW_LIMIT
        };
        let mut path = format!(
            "/api/chat/sessions?limit={limit}&unread={}&archived={}",
            query.unread, query.archived
        );
        if let Some(id) = query.project {
            path.push_str(&format!("&projectId={}", url_encode(id)));
        }
        if let Some(pinned) = query.pinned {
            path.push_str(&format!("&pinned={pinned}"));
        }
        if !query.query.trim().is_empty() {
            path.push_str(&format!("&q={}", url_encode(query.query.trim())));
        }
        let resp = self
            .request(Method::GET, &path)
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let mut result: SessionListResponse = Self::check_json(resp, None).await?;
        let mut seen: std::collections::HashSet<_> =
            result.sessions.iter().map(|i| i.id.clone()).collect();
        while query.expanded && !result.next_cursor.is_empty() {
            let resp = self
                .request(
                    Method::GET,
                    &format!("{path}&cursor={}", url_encode(&result.next_cursor)),
                )
                .timeout(SESSION_RPC_TIMEOUT)
                .send()
                .await?;
            let page: SessionListResponse = Self::check_json(resp, None).await?;
            if page.next_cursor == result.next_cursor {
                return Err(anyhow!("任务分页游标未推进"));
            }
            result.sessions.extend(
                page.sessions
                    .into_iter()
                    .filter(|i| seen.insert(i.id.clone())),
            );
            result.next_cursor = page.next_cursor;
        }
        Ok(result)
    }

    pub(crate) async fn get_session(
        &self,
        session_id: &str,
        trace: Option<(&str, &mut SessionHttpTiming)>,
    ) -> Result<SessionDetailResponse> {
        let mut request = self
            .request(
                Method::GET,
                &format!("/api/chat/sessions/{}", url_encode(session_id)),
            )
            .timeout(SESSION_RPC_TIMEOUT);
        let mut timing = None;
        if let Some((request_id, http_timing)) = trace {
            request = request.header("X-Tuka-Session-Load-ID", request_id);
            http_timing.started_at = Some(Instant::now());
            timing = Some(http_timing);
        }
        match request.send().await {
            Ok(resp) => Self::check_json(resp, timing).await,
            Err(err) => {
                if let Some(timing) = timing {
                    timing.finished_at = Some(Instant::now());
                }
                Err(err.into())
            }
        }
    }

    pub async fn get_run_events(&self, session_id: &str, cursor: u64) -> Result<RunEventsResponse> {
        let resp = self
            .request(
                Method::GET,
                &format!(
                    "/api/chat/sessions/{}/run_events?cursor={cursor}",
                    url_encode(session_id)
                ),
            )
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn list_pending_questions(&self) -> Result<Vec<PendingQuestion>> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            questions: Vec<PendingQuestion>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/questions")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.questions)
    }

    pub async fn answer_question(
        &self,
        session_id: &str,
        request_id: &str,
        req: AnswerQuestionRequest,
    ) -> Result<()> {
        let path = format!(
            "/api/chat/sessions/{}/questions/{}/answer",
            url_encode(session_id),
            url_encode(request_id)
        );
        let resp = self
            .request(Method::POST, &path)
            .json(&req)
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                if !err.message.is_empty() {
                    return Err(anyhow!("{}", err.message));
                }
            }
            return Err(anyhow!("answer question failed ({status}): {text}"));
        }
        Ok(())
    }

    pub async fn rename_session(&self, id: &str, title: &str) -> Result<()> {
        let response = self
            .request(
                Method::PATCH,
                &format!("/api/chat/sessions/{}", url_encode(id)),
            )
            .json(&serde_json::json!({"title": title}))
            .send()
            .await?;
        Self::check_json::<Value>(response, None).await?;
        Ok(())
    }

    pub async fn update_navigation(&self, id: &str, patch: Value) -> Result<()> {
        self.request(
            Method::PATCH,
            &format!("/api/chat/sessions/{}/navigation", url_encode(id)),
        )
        .timeout(SESSION_RPC_TIMEOUT)
        .json(&patch)
        .send()
        .await?
        .error_for_status()?;
        Ok(())
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<DeleteSessionOutcome> {
        let resp = self
            .request(
                Method::DELETE,
                &format!("/api/chat/sessions/{}", url_encode(session_id)),
            )
            .timeout(SESSION_RPC_TIMEOUT)
            .send()
            .await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(DeleteSessionOutcome::Deleted);
        }
        let text = resp.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(DeleteSessionOutcome::NotFound);
        }
        if let Ok(err) = serde_json::from_str::<ErrorView>(&text)
            && !err.message.is_empty()
        {
            return Err(anyhow!("{}", err.message));
        }
        Err(anyhow!("delete session failed ({status}): {text}"))
    }

    pub async fn steer_run(&self, session_id: &str, message: &str) -> Result<SteerRunOutcome> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{session_id}/steer"),
            )
            .json(&json!({ "message": message }))
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await.context("read steer_run response")?;
        if status == reqwest::StatusCode::CONFLICT {
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                if err.code == "not_running" {
                    return Ok(SteerRunOutcome::NotRunning);
                }
            }
        }
        if !status.is_success() {
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                if !err.message.is_empty() {
                    return Err(anyhow!("{}", err.message));
                }
            }
            return Err(anyhow!("steer run failed ({status}): {text}"));
        }
        #[derive(Deserialize)]
        struct Wrap {
            steer: SteerMessage,
        }
        let wrapped: Wrap = serde_json::from_str(&text)
            .with_context(|| format!("decode steer_run JSON: {text}"))?;
        Ok(SteerRunOutcome::Queued(wrapped.steer))
    }

    pub async fn browser_bridge_connected(&self) -> Result<Option<bool>> {
        let snapshot: Value = Self::check_json(
            self.request(Method::GET, "/api/chat/control-runs")
                .timeout(std::time::Duration::from_secs(3))
                .send()
                .await?,
            None,
        )
        .await?;
        Ok(snapshot["browserBridgeConnected"].as_bool())
    }

    pub async fn cancel_run(&self, session_id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{session_id}/cancel"),
            )
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "cancel run failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn restore_artifact(&self, sid: &str, id: &str, file: &str, content: &str) -> Result<String> {
        let path = format!("/api/chat/sessions/{}/artifacts/restore", url_encode(sid));
        let resp = self.request(Method::POST, &path)
            .json(&json!({"id":id,"file":file,"content":content})).send().await?;
        let data: Value = Self::check_json(resp, None).await?;
        data["file_path"].as_str().map(str::to_owned).ok_or_else(|| anyhow!("缺少恢复路径"))
    }

    pub async fn change_work_mode(
        &self,
        id: &str,
        mode: &str,
        ticket: &str,
    ) -> Result<SessionDetailResponse> {
        let resp = self
            .request(
                Method::PATCH,
                &format!("/api/chat/sessions/{}/work-mode", url_encode(id)),
            )
            .json(&json!({"mode":mode,"ticket":ticket}))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "切换模式失败，请刷新会话或升级服务端：{}",
                resp.status()
            ));
        }
        Ok(resp.json().await?)
    }

    pub async fn rollback_session(&self, session_id: &str, event_id: &str) -> Result<()> {
        let resp = self
            .request(
                Method::POST,
                &format!("/api/chat/sessions/{session_id}/rollback"),
            )
            .json(&json!({ "eventId": event_id }))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!(
                "rollback failed: {}",
                resp.text().await.unwrap_or_default()
            ));
        }
        Ok(())
    }

    pub async fn export_session_markdown(&self, session_id: &str) -> Result<String> {
        let resp = self
            .request(
                Method::GET,
                &format!("/api/chat/sessions/{session_id}/export"),
            )
            .send()
            .await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(anyhow!("export failed ({status}): {body}"));
        }
        Ok(body)
    }

    pub async fn import_local_media(&self, local_path: &Path) -> Result<MediaObject> {
        let resp = self
            .request(Method::POST, "/api/chat/media")
            .json(&json!({ "path": local_path.to_string_lossy() }))
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Wrap {
            media: MediaObject,
        }
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok(wrapped.media)
    }

    pub async fn upload_media_bytes(
        &self,
        bytes: Vec<u8>,
        filename: &str,
        mime_type: &str,
    ) -> Result<MediaObject> {
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(mime_type)
            .with_context(|| format!("invalid media MIME type: {mime_type}"))?;
        let form = reqwest::multipart::Form::new().part("file", part);
        let resp = self
            .request(Method::POST, "/api/chat/media")
            .multipart(form)
            .send()
            .await?;
        #[derive(Deserialize)]
        struct Wrap {
            media: MediaObject,
        }
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok(wrapped.media)
    }

    pub async fn run_sse(
        &self,
        req: RunSSERequest,
        tx: async_channel::Sender<RunStreamMessage>,
    ) -> Result<()> {
        let resp = self
            .request(Method::POST, "/api/chat/run_sse")
            .json(&req)
            .send()
            .await
            .context("connect run_sse")?;
        if !resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Ok(err) = serde_json::from_str::<ErrorView>(&text) {
                let _ = tx.send(RunStreamMessage::Error(err.clone())).await;
                return Err(anyhow!("{}", err.message));
            }
            return Err(anyhow!("run_sse failed: {text}"));
        }

        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut current_event = String::new();
        let mut current_data = String::new();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk.context("read SSE chunk")?;
            let text = String::from_utf8_lossy(&bytes);
            buffer.push_str(&text);

            while let Some(pos) = buffer.find('\n') {
                let mut line = buffer[..pos].to_string();
                buffer.drain(..=pos);
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if !current_data.is_empty() {
                        dispatch_run_sse(&current_event, &current_data, &tx).await;
                    }
                    current_event.clear();
                    current_data.clear();
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(ev) = line.strip_prefix("event:") {
                    current_event = ev.trim().to_string();
                } else if let Some(d) = line.strip_prefix("data:") {
                    if !current_data.is_empty() {
                        current_data.push('\n');
                    }
                    current_data.push_str(d.trim_start());
                }
            }
        }
        if !current_data.is_empty() {
            dispatch_run_sse(&current_event, &current_data, &tx).await;
        }
        Ok(())
    }

    pub async fn subscribe_global_events(
        &self,
        tx: async_channel::Sender<GlobalEvent>,
    ) -> Result<()> {
        let resp = self
            .request(Method::GET, "/api/chat/events")
            .send()
            .await
            .context("connect global events")?;
        if !resp.status().is_success() {
            return Err(anyhow!("global events HTTP {}", resp.status()));
        }
        if tx
            .send(GlobalEvent {
                event_type: "global_connected".into(),
                payload: serde_json::Value::Null,
                timestamp: String::new(),
            })
            .await
            .is_err()
        {
            return Ok(());
        }
        let mut stream = resp.bytes_stream();
        let mut buffer = String::new();
        let mut current_data = String::new();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(pos) = buffer.find('\n') {
                let mut line = buffer[..pos].to_string();
                buffer.drain(..=pos);
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if !current_data.is_empty() {
                        if let Ok(evt) = serde_json::from_str::<GlobalEvent>(&current_data) {
                            if tx.send(evt).await.is_err() {
                                return Ok(());
                            }
                        }
                        current_data.clear();
                    }
                    continue;
                }
                if let Some(d) = line.strip_prefix("data:") {
                    if !current_data.is_empty() {
                        current_data.push('\n');
                    }
                    current_data.push_str(d.trim_start());
                }
            }
        }
        Ok(())
    }

    pub async fn get_settings(&self) -> Result<PublicSettings> {
        #[derive(Deserialize)]
        struct Wrap {
            settings: PublicSettings,
        }
        let resp = self
            .request(Method::GET, "/api/chat/settings")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.settings)
    }

    pub async fn discover_models(
        &self,
        provider: &str,
        key: &str,
        base_url: Option<&str>,
        prefer_cache: bool,
    ) -> Result<ProviderCatalog> {
        let mut payload = json!({"provider":provider,"apiKey":key,"preferCache":prefer_cache});
        if let Some(base_url) =
            base_url.filter(|url| !url.trim().is_empty() && !key.trim().is_empty())
        {
            payload["baseUrl"] = json!(base_url);
        }
        let resp = self
            .request(Method::POST, "/api/chat/settings/models")
            .timeout(SESSION_RPC_TIMEOUT)
            .json(&payload)
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn update_settings(&self, payload: Value) -> Result<(PublicSettings, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wrap {
            settings: PublicSettings,
            #[serde(default)]
            restart_required: bool,
        }
        let resp = self
            .request(Method::PUT, "/api/chat/settings")
            .json(&payload)
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok((wrapped.settings, wrapped.restart_required))
    }

    pub async fn start_openai_oauth(
        &self,
        add_account: bool,
        account_id: Option<&str>,
    ) -> Result<StartOpenAiOAuthResponse> {
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/start")
            .json(&json!({
                "addAccount": add_account,
                "accountId": account_id.unwrap_or(""),
            }))
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn switch_openai_oauth_account(
        &self,
        account_id: &str,
    ) -> Result<(OpenAiOAuthStatus, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wrap {
            #[serde(default)]
            status: OpenAiOAuthStatus,
            #[serde(default)]
            restart_required: bool,
        }
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/switch")
            .json(&json!({ "accountId": account_id }))
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok((wrapped.status, wrapped.restart_required))
    }

    pub async fn cancel_openai_oauth(&self) -> Result<OpenAiOAuthStatus> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            status: OpenAiOAuthStatus,
        }
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/cancel")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.status)
    }

    pub async fn logout_openai_oauth(
        &self,
        account_id: Option<&str>,
        reset_client: bool,
    ) -> Result<(OpenAiOAuthStatus, bool)> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wrap {
            #[serde(default)]
            status: OpenAiOAuthStatus,
            #[serde(default)]
            restart_required: bool,
        }
        let resp = self
            .request(Method::POST, "/api/chat/auth/openai/logout")
            .json(&json!({
                "accountId": account_id.unwrap_or(""),
                "resetClient": reset_client,
            }))
            .send()
            .await?;
        let wrapped: Wrap = Self::check_json(resp, None).await?;
        Ok((wrapped.status, wrapped.restart_required))
    }

    pub async fn get_feishu_status(&self) -> Result<FeishuRuntimeStatus> {
        let resp = self
            .request(Method::GET, "/api/chat/feishu/status")
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn get_feishu_bind(&self) -> Result<FeishuBindStatus> {
        let resp = self
            .request(Method::GET, "/api/chat/feishu/bind")
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn confirm_feishu_bind(&self, code: &str) -> Result<()> {
        let resp = self
            .request(Method::POST, "/api/chat/feishu/bind")
            .json(&json!({ "code": code.trim() }))
            .send()
            .await?;
        let _: Value = Self::check_json(resp, None).await?;
        Ok(())
    }

    pub async fn unbind_feishu(&self) -> Result<()> {
        let resp = self
            .request(Method::DELETE, "/api/chat/feishu/bind")
            .send()
            .await?;
        let _: Value = Self::check_json(resp, None).await?;
        Ok(())
    }

    pub async fn list_schedules(&self) -> Result<Vec<ScheduleView>> {
        #[derive(Deserialize)]
        struct Wrap {
            #[serde(default)]
            schedules: Vec<ScheduleView>,
        }
        let resp = self
            .request(Method::GET, "/api/chat/schedules")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.schedules)
    }

    pub async fn create_schedule(&self, draft: &ScheduleDraft) -> Result<ScheduleView> {
        #[derive(Deserialize)]
        struct Wrap {
            schedule: ScheduleView,
        }
        let resp = self
            .request(Method::POST, "/api/chat/schedules")
            .json(draft)
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.schedule)
    }

    pub async fn delete_schedule(&self, id: i64) -> Result<()> {
        let resp = self
            .request(Method::DELETE, &format!("/api/chat/schedules/{id}"))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(anyhow!("delete schedule failed"));
        }
        Ok(())
    }

    pub async fn run_schedule_now(&self, id: i64) -> Result<ScheduleView> {
        #[derive(Deserialize)]
        struct Wrap {
            schedule: ScheduleView,
        }
        let resp = self
            .request(Method::POST, &format!("/api/chat/schedules/{id}/run"))
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.schedule)
    }

    pub async fn list_memories(&self) -> Result<Vec<MemoryEntryView>> {
        let resp = self
            .request(Method::GET, "/api/chat/memories")
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(Vec::new());
        }
        let val: Value = Self::check_json(resp, None).await?;
        Ok(Self::parse_memory_entries(&val))
    }

    fn parse_memory_entries(val: &Value) -> Vec<MemoryEntryView> {
        ["notes", "entries", "files"]
            .into_iter()
            .find_map(|key| val.get(key).and_then(Value::as_array))
            .into_iter()
            .flatten()
            .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
            .collect()
    }

    pub async fn read_memory_file(&self, path: &str) -> Result<MemoryFileView> {
        let resp = self
            .request(Method::GET, &memory_file_route(path))
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn search_memories(&self, query: &str) -> Result<Vec<MemorySearchMatch>> {
        let resp = self
            .request(Method::GET, "/api/chat/memories/search")
            .query(&[("q", query)])
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Ok(Vec::new());
        }
        Self::check_json(resp, None).await
    }

    pub async fn write_memory_file(
        &self,
        path: &str,
        content: &str,
        expected_revision: &str,
    ) -> Result<MemoryEntryView> {
        let resp = self
            .memory_mutation_request(Method::PUT, path, expected_revision, Some(content))
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn delete_memory_file(&self, path: &str, expected_revision: &str) -> Result<()> {
        let resp = self
            .memory_mutation_request(Method::DELETE, path, expected_revision, None)
            .send()
            .await?;
        if resp.status().is_success() {
            return Ok(());
        }
        Self::check_json(resp, None).await
    }

    fn memory_mutation_request(
        &self,
        method: Method,
        path: &str,
        expected_revision: &str,
        content: Option<&str>,
    ) -> RequestBuilder {
        let mut body = json!({ "expectedRevision": expected_revision });
        if let Some(content) = content {
            body["content"] = json!(content);
        }
        self.request(method, &memory_file_route(path)).json(&body)
    }

    pub async fn get_remote_status(&self) -> Result<RemoteRuntimeStatus> {
        #[derive(Deserialize)]
        struct Wrap {
            remote: RemoteRuntimeStatus,
        }
        let resp = self
            .request(Method::GET, "/api/chat/remote/status")
            .send()
            .await?;
        Ok(Self::check_json::<Wrap>(resp, None).await?.remote)
    }

    pub async fn reveal_remote_token(&self) -> Result<RemoteTokenReveal> {
        let resp = self
            .request(Method::POST, "/api/chat/remote/token/reveal")
            .send()
            .await?;
        Self::check_json(resp, None).await
    }

    pub async fn rotate_remote_token(&self) -> Result<RemoteTokenReveal> {
        let resp = self
            .request(Method::POST, "/api/chat/remote/token/rotate")
            .send()
            .await?;
        Self::check_json(resp, None).await
    }
}

async fn dispatch_run_sse(
    event_name: &str,
    data: &str,
    tx: &async_channel::Sender<RunStreamMessage>,
) {
    match event_name {
        "session" => {
            if let Ok(ev) = serde_json::from_str::<SessionSSEEvent>(data) {
                let _ = tx.send(RunStreamMessage::Session(ev)).await;
            }
        }
        "event" => {
            if let Ok(ev) = serde_json::from_str::<EventView>(data) {
                let _ = tx.send(RunStreamMessage::Event(ev)).await;
            }
        }
        "done" => {
            let _ = tx.send(RunStreamMessage::Done).await;
        }
        "error" => {
            if let Ok(err) = serde_json::from_str::<ErrorView>(data) {
                let _ = tx.send(RunStreamMessage::Error(err)).await;
            }
        }
        _ => {}
    }
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{:02X}", byte);
            }
        }
    }
    out
}

fn memory_file_route(path: &str) -> String {
    let path = path
        .split('/')
        .map(url_encode)
        .collect::<Vec<_>>()
        .join("/");
    format!("/api/chat/memories/files/{path}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn memory_list_accepts_current_and_legacy_notes() {
        let entries = ApiClient::parse_memory_entries(&json!({
            "index": "MEMORY.md",
            "notes": [{"path":"notes/coffee.md","name":"咖啡","summary":"不加糖","category":"preference","scope":"global","revision":"r1","updatedAt":"2000-01-01T00:00:00Z"}],
            "entries": [{"path":"notes/legacy.md","title":"旧笔记"}]
        }));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "咖啡");
        assert_eq!(entries[0].summary, "不加糖");
        assert_eq!(entries[0].scope, "global");
        assert_eq!(entries[0].category, "preference");
        assert_eq!(entries[0].revision, "r1");
        assert_eq!(entries[0].updated_at, "2000-01-01T00:00:00Z");
        for key in ["entries", "files"] {
            let entries = ApiClient::parse_memory_entries(&json!({
                (key): [{"path":"notes/legacy.md","title":"旧笔记"}]
            }));
            assert_eq!(entries[0].name, "旧笔记");
            assert!(entries[0].revision.is_empty());
        }
        assert!(ApiClient::parse_memory_entries(&json!({"notes": null})).is_empty());
        let settings: MemorySettings = serde_json::from_value(json!({"enabled": true})).unwrap();
        assert_eq!(settings.idle_seconds, 60);

        let file: MemoryFileView = serde_json::from_value(json!({
            "path": "notes/coffee.md", "content": "不加糖", "revision": "r1",
            "offset": 0, "totalBytes": 9,
        }))
        .unwrap();
        assert_eq!(file.path, "notes/coffee.md");
        assert_eq!(file.content, "不加糖");
        assert_eq!(file.revision, "r1");
    }

    #[tokio::test]
    async fn memory_mutations_send_revisions_and_surface_conflicts() {
        let api = ApiClient::new(DaemonEndpoint {
            base_url: "http://127.0.0.1:1".to_string(),
            token: String::new(),
            data_dir: String::new(),
            managed: false,
        });
        let path = "notes/咖啡#.md";
        for (method, content, expected) in [
            (
                Method::PUT,
                Some("新内容"),
                json!({"content":"新内容","expectedRevision":"r1"}),
            ),
            (Method::DELETE, None, json!({"expectedRevision":"r1"})),
        ] {
            let req = api
                .memory_mutation_request(method.clone(), path, "r1", content)
                .build()
                .unwrap();
            assert_eq!(req.method(), &method);
            assert_eq!(
                req.url().path(),
                "/api/chat/memories/files/notes/%E5%92%96%E5%95%A1%23.md"
            );
            assert_eq!(
                serde_json::from_slice::<Value>(req.body().unwrap().as_bytes().unwrap()).unwrap(),
                expected
            );
        }

        let success = gpui::http_client::http::Response::builder()
            .status(200)
            .body(r#"{"path":"notes/咖啡#.md","name":"咖啡","revision":"r2"}"#)
            .unwrap();
        let updated = ApiClient::check_json::<MemoryEntryView>(success.into(), None)
            .await
            .unwrap();
        assert_eq!(updated.revision, "r2");

        let failure = gpui::http_client::http::Response::builder()
            .status(409)
            .body(r#"{"code":"revision_conflict","message":"请读取当前版本后重试"}"#)
            .unwrap();
        let err = ApiClient::check_json::<()>(failure.into(), None)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "请读取当前版本后重试");
    }

    #[tokio::test]
    async fn session_load_sends_request_id_and_counts_chunked_response_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = r#"{"session":{"id":"chat","title":"会话","updatedAt":""},"events":[],"running":false}"#;
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut buffer = [0; 1024];
                let count = stream.read(&mut buffer).unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(request.starts_with("get /api/chat/sessions/chat "));
            assert!(request.contains("\r\nx-tuka-session-load-id: desktop-request\r\n"));
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            )
            .unwrap();
        });
        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: String::new(),
            data_dir: String::new(),
            managed: false,
        });
        let mut timing = SessionHttpTiming::default();
        let result = client
            .get_session("chat", Some(("desktop-request", &mut timing)))
            .await
            .unwrap();
        assert_eq!(result.session.id, "chat");
        assert_eq!(timing.status, Some(200));
        assert_eq!(timing.response_bytes, Some(body.len()));
        assert!(timing.finished_at.unwrap() >= timing.started_at.unwrap());
        server.join().unwrap();
    }

    #[tokio::test]
    async fn upload_media_bytes_sends_multipart_payload_and_parses_response() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut content_length = 0usize;
            let mut header_end = None;
            loop {
                let n = stream.read(&mut buf).expect("read request");
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&raw[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_length = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_length {
                        break;
                    }
                }
            }

            let body = r#"{"media":{"id":"abc123","uri":"tuka-media://abc123","url":"/api/chat/media/abc123","mimeType":"image/png","size":8,"width":1,"height":1,"name":"pasted-image-1.png"}}"#;
            let resp = format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write response");
            raw
        });

        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "secret-token".into(),
            data_dir: String::new(),
            managed: false,
        });
        let png_sig = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let media = client
            .upload_media_bytes(png_sig.clone(), "pasted-image-1.png", "image/png")
            .await
            .expect("upload_media_bytes should succeed");

        let raw_req = server_thread.join().expect("server thread");
        let req_text = String::from_utf8_lossy(&raw_req);
        assert!(req_text.starts_with("POST /api/chat/media HTTP/1.1\r\n"));
        assert!(req_text.contains("authorization: Bearer secret-token"));
        assert!(req_text.contains("x-tuke-user-id: local"));
        assert!(req_text.contains("multipart/form-data"));
        assert!(req_text.contains("name=\"file\""));
        assert!(req_text.contains("filename=\"pasted-image-1.png\""));
        assert!(raw_req.windows(png_sig.len()).any(|w| w == png_sig.as_slice()));

        assert_eq!(media.id, "abc123");
        assert_eq!(media.uri, "tuka-media://abc123");
        assert_eq!(media.mime_type, "image/png");
        assert_eq!(media.name, "pasted-image-1.png");
    }

    #[tokio::test]
    async fn steer_run_parses_queued_and_not_running_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = if idx == 0 {
                    let body = r#"{"steer":{"id":"st-1","sessionId":"sess-1","text":"拖动三列符号","createdAt":"2026-12-04T13:00:00Z"}}"#;
                    format!(
                        "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    let body = r#"{"code":"not_running","message":"当前会话未在运行"}"#;
                    format!(
                        "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                stream.write_all(resp.as_bytes()).expect("write response");
            }
        });

        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "secret-token".into(),
            data_dir: String::new(),
            managed: false,
        });

        match client
            .steer_run("sess-1", "拖动三列符号")
            .await
            .expect("queued steer")
        {
            SteerRunOutcome::Queued(msg) => {
                assert_eq!(msg.id, "st-1");
                assert_eq!(msg.text, "拖动三列符号");
            }
            SteerRunOutcome::NotRunning => panic!("expected queued outcome"),
        }

        match client
            .steer_run("sess-1", "拖动三列符号")
            .await
            .expect("not running steer")
        {
            SteerRunOutcome::NotRunning => {}
            SteerRunOutcome::Queued(_) => panic!("expected not_running outcome"),
        }

        server_thread.join().expect("server thread");
    }

    #[tokio::test]
    async fn delete_session_handles_deleted_not_found_and_error_message() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().unwrap();

        let server_thread = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = match idx {
                    0 => "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string(),
                    1 => {
                        let body = r#"{"code":"not_found","message":"会话不存在"}"#;
                        format!(
                            "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                    _ => {
                        let body = r#"{"code":"session_busy","message":"会话正在处理另一项请求"}"#;
                        format!(
                            "HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    }
                };
                stream.write_all(resp.as_bytes()).expect("write response");
            }
        });

        let client = ApiClient::new(DaemonEndpoint {
            base_url: format!("http://{addr}"),
            token: "secret-token".into(),
            data_dir: String::new(),
            managed: false,
        });

        assert_eq!(
            client.delete_session("sess-1").await.unwrap(),
            DeleteSessionOutcome::Deleted
        );
        assert_eq!(
            client.delete_session("sess-1").await.unwrap(),
            DeleteSessionOutcome::NotFound
        );
        let err = client.delete_session("sess-busy").await.unwrap_err();
        assert_eq!(err.to_string(), "会话正在处理另一项请求");

        server_thread.join().expect("server thread");
    }
}
