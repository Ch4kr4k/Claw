//! Signing in to an `OpenCode` Console account, instead of pasting an API key.
//!
//! The Console offers the OAuth device flow (RFC 8628) to any CLI: claw asks
//! for a code, the user approves it in the browser, and claw polls for the
//! tokens. The session is kept in `~/.claw/credentials.json` and serves the
//! `opencode/` models whenever `OPENCODE_API_KEY` is not set.
//!
//! Access tokens are short-lived, and each refresh token works once: using
//! an old one revokes the whole session. So refreshes are serialized between
//! claw processes with a lock file, and run on a thread of their own, which
//! a cancelled turn cannot stop between the reply and saving it.
//!
//! `OpenCode` sells models two ways, each with an API of its own: through the
//! Go subscription, and from a balance. claw shows them as one provider and
//! uses the subscription for the models it includes ([`on_go`]).

use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::ApiError;

/// The variable holding an `OpenCode` API key, which wins over the account.
pub const API_KEY_ENV: &str = "OPENCODE_API_KEY";
/// Another Console to sign in to (a self-hosted one, or a test server).
const SERVER_ENV: &str = "CLAW_OPENCODE_CONSOLE_URL";
const DEFAULT_SERVER: &str = "https://opencode.ai/console";
const CLIENT_ID: &str = "claw";
const USER_AGENT: &str = concat!("claw/", env!("CARGO_PKG_VERSION"));
const CREDENTIALS_ENTRY: &str = "opencode";
/// Refresh this long before the token expires.
const REFRESH_MARGIN_SECS: u64 = 60;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const SIGNED_OUT: &str =
    "the OpenCode sign-in has expired or was revoked; run /login to sign in again";

/// A signed-in account. No `Debug`: it holds tokens.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    server: String,
    access_token: String,
    refresh_token: String,
    /// Unix seconds.
    expires_at: u64,
    #[serde(default)]
    org_id: Option<String>,
    #[serde(default)]
    org_name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

impl Session {
    /// `me@example.com (My workspace)`, with what is known.
    #[must_use]
    pub fn label(&self) -> String {
        let org = self.org_name.as_ref().or(self.org_id.as_ref());
        match (&self.email, org) {
            (Some(email), Some(org)) => format!("{email} ({org})"),
            (Some(one), None) | (None, Some(one)) => one.clone(),
            (None, None) => "OpenCode account".to_string(),
        }
    }

    fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let request = request.bearer_auth(&self.access_token);
        match &self.org_id {
            Some(org) => request
                .header("x-org-id", org)
                .header("x-opencode-org-id", org),
            None => request,
        }
    }
}

/// A sign-in waiting for approval in the browser.
#[derive(Clone)]
pub struct DeviceLogin {
    server: String,
    device_code: String,
    /// What the browser page shows, for the user to compare.
    pub user_code: String,
    pub url: String,
    pub interval: Duration,
    pub expires_in: Duration,
}

/// What the Console says about a [`DeviceLogin`].
pub enum DevicePoll {
    Pending,
    /// Poll less often from now on.
    SlowDown,
    Approved(Box<Session>),
    /// Denied or expired; polling again is pointless.
    Failed(String),
}

#[derive(Deserialize)]
struct DeviceReply {
    device_code: String,
    user_code: String,
    verification_uri_complete: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    refresh_token: String,
    expires_in: u64,
    #[serde(default)]
    org_id: Option<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn http() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
}

fn console_server() -> String {
    std::env::var(SERVER_ENV)
        .ok()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_SERVER.to_string())
        .trim()
        .trim_end_matches('/')
        .to_string()
}

/// Asks the Console for a code the user approves in the browser.
pub async fn start_device_login() -> Result<DeviceLogin, String> {
    start_at(&console_server()).await
}

async fn start_at(server: &str) -> Result<DeviceLogin, String> {
    let response = http()
        .map_err(|error| error.to_string())?
        .post(format!("{server}/auth/device/code"))
        .json(&json!({ "client_id": CLIENT_ID, "supports_org_scope": true }))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("the OpenCode Console answered HTTP {status}"));
    }
    let reply: DeviceReply = response.json().await.map_err(|error| error.to_string())?;
    // The URL is usually a path on the Console's host. It is handed to the
    // desktop to open, so only web pages are accepted.
    let url = reqwest::Url::parse(&format!("{server}/"))
        .and_then(|base| base.join(&reply.verification_uri_complete))
        .map_err(|error| format!("invalid sign-in URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("invalid sign-in URL: not a web page".to_string());
    }
    Ok(DeviceLogin {
        server: server.to_string(),
        device_code: reply.device_code,
        user_code: reply.user_code,
        url: url.to_string(),
        interval: Duration::from_secs(reply.interval.max(1)),
        expires_in: Duration::from_secs(reply.expires_in),
    })
}

/// Asks once whether the sign-in was approved. `Err` is a passing problem
/// (no network, a server error): ask again.
pub async fn poll_device_login(login: &DeviceLogin) -> Result<DevicePoll, String> {
    let http = http().map_err(|error| error.to_string())?;
    let response = http
        .post(format!("{}/auth/device/token", login.server))
        .json(&json!({
            "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            "device_code": login.device_code,
            "client_id": CLIENT_ID,
        }))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .map_err(|_| format!("the OpenCode Console answered HTTP {status}"))?;
    if let Ok(token) = serde_json::from_value::<TokenReply>(body.clone()) {
        let session = describe(&http, &login.server, token).await;
        return Ok(DevicePoll::Approved(Box::new(session)));
    }
    match body.get("error").and_then(Value::as_str) {
        Some("authorization_pending") => Ok(DevicePoll::Pending),
        Some("slow_down") => Ok(DevicePoll::SlowDown),
        Some("access_denied") => Ok(DevicePoll::Failed(
            "the request was denied in the browser".to_string(),
        )),
        Some("expired_token") => Ok(DevicePoll::Failed("the code expired".to_string())),
        Some(other) => Ok(DevicePoll::Failed(other.to_string())),
        None => Err(format!("the OpenCode Console answered HTTP {status}")),
    }
}

/// The session for new tokens, with the account's email and workspace. Those
/// are only shown, except for the workspace id of a token not bound to one.
async fn describe(http: &reqwest::Client, server: &str, token: TokenReply) -> Session {
    let get = |path: &'static str| {
        let request = http
            .get(format!("{server}{path}"))
            .bearer_auth(&token.access_token);
        async move {
            let response = request.send().await.ok()?.error_for_status().ok()?;
            response.json::<Value>().await.ok()
        }
    };
    let (user, orgs) = tokio::join!(get("/api/user"), get("/api/orgs"));
    let text = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_string);
    let mut orgs: Vec<(String, String)> = orgs
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|org| Some((text(org, "name")?, text(org, "id")?)))
        .collect();
    orgs.sort();
    // As opencode does: the workspace picked in the browser, else the first.
    let org = match &token.org_id {
        Some(id) => orgs.into_iter().find(|(_, org)| org == id),
        None => orgs.into_iter().next(),
    };
    let (org_name, listed_id) = org.unzip();
    Session {
        server: server.to_string(),
        access_token: token.access_token,
        refresh_token: token.refresh_token,
        expires_at: now() + token.expires_in,
        org_id: token.org_id.or(listed_id),
        org_name,
        email: user.as_ref().and_then(|user| text(user, "email")),
    }
}

/// The signed-in account, if any.
#[must_use]
pub fn saved_session() -> Option<Session> {
    let entry = runtime::load_credentials_entry(CREDENTIALS_ENTRY).ok()??;
    serde_json::from_value(entry).ok()
}

/// Keeps a new sign-in for later sessions.
pub fn save_session(session: &Session) -> std::io::Result<()> {
    let _lock = lock()?;
    forget_models();
    store(session)
}

/// Forgets the signed-in account. Returns whether there was one.
pub fn sign_out() -> std::io::Result<bool> {
    let _lock = lock()?;
    forget_models();
    let signed_in = runtime::load_credentials_entry(CREDENTIALS_ENTRY)?.is_some();
    runtime::save_credentials_entry(CREDENTIALS_ENTRY, None)?;
    Ok(signed_in)
}

fn store(session: &Session) -> std::io::Result<()> {
    let value = serde_json::to_value(session).map_err(std::io::Error::other)?;
    runtime::save_credentials_entry(CREDENTIALS_ENTRY, Some(value))
}

/// Held while the session is read, refreshed and saved; released on drop.
fn lock() -> std::io::Result<std::fs::File> {
    let path = runtime::credentials_path()?.with_extension("lock");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

/// Whether the account answers for a provider whose key variable is unset.
/// Its token only goes to the host that issued it: a base URL changed to
/// another server needs a key of its own.
pub(crate) fn account_serves(key_env: &str, base_url: &str) -> bool {
    key_env == API_KEY_ENV
        && saved_session().is_some_and(|session| same_origin(&session.server, base_url))
}

fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

/// Sends `request` as the signed-in account. A token the server no longer
/// takes is refreshed once.
pub(crate) async fn send_with_account(
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, ApiError> {
    let again = request.try_clone();
    let session = fresh_session(None).await?;
    let response = session.authorize(request).send().await?;
    match again {
        Some(again) if response.status() == reqwest::StatusCode::UNAUTHORIZED => {
            let session = fresh_session(Some(session.access_token)).await?;
            Ok(session.authorize(again).send().await?)
        }
        _ => Ok(response),
    }
}

/// The saved session with a usable access token, refreshed when it is about
/// to expire or is the `rejected` one.
async fn fresh_session(rejected: Option<String>) -> Result<Session, ApiError> {
    let saved = saved_session().ok_or_else(|| ApiError::Auth(SIGNED_OUT.to_string()))?;
    if usable(&saved, rejected.as_deref()) {
        return Ok(saved);
    }
    let (done, refreshed) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = done.send(refresh(rejected.as_deref()));
    });
    refreshed
        .await
        .unwrap_or_else(|_| Err(ApiError::Auth("the OpenCode token refresh failed".into())))
}

fn usable(session: &Session, rejected: Option<&str>) -> bool {
    session.expires_at > now() + REFRESH_MARGIN_SECS
        && rejected != Some(session.access_token.as_str())
}

fn refresh(rejected: Option<&str>) -> Result<Session, ApiError> {
    let _lock = lock()?;
    let mut session = saved_session().ok_or_else(|| ApiError::Auth(SIGNED_OUT.to_string()))?;
    // Another claw may have refreshed it while this one waited.
    if usable(&session, rejected) {
        return Ok(session);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let token = runtime.block_on(async {
        let response = http()?
            .post(format!("{}/auth/device/token", session.server))
            .json(&json!({
                "grant_type": "refresh_token",
                "refresh_token": session.refresh_token,
                "client_id": CLIENT_ID,
            }))
            .send()
            .await?;
        let status = response.status();
        if status.is_success() {
            return Ok(response.json::<TokenReply>().await?);
        }
        let body: Value = response.json().await.unwrap_or_default();
        Err(ApiError::Auth(
            if body.get("error").and_then(Value::as_str) == Some("invalid_grant") {
                SIGNED_OUT.to_string()
            } else {
                format!("refreshing the OpenCode sign-in failed: HTTP {status}")
            },
        ))
    })?;
    session.access_token = token.access_token;
    session.refresh_token = token.refresh_token;
    session.expires_at = now() + token.expires_in;
    if token.org_id.is_some() && token.org_id != session.org_id {
        session.org_id = token.org_id;
        session.org_name = None;
    }
    store(&session)?;
    Ok(session)
}

/// What `OpenCode` asks of coding agents: their own user agent, and a stable
/// id per conversation for routing and prompt caching (Go refuses requests
/// without one).
pub(crate) fn identify(
    request: reqwest::RequestBuilder,
    session_id: Option<&str>,
) -> reqwest::RequestBuilder {
    static PROCESS_SESSION: OnceLock<String> = OnceLock::new();
    let session = session_id.unwrap_or_else(|| {
        PROCESS_SESSION.get_or_init(|| format!("claw-{}-{}", now(), std::process::id()))
    });
    request
        .header("user-agent", USER_AGENT)
        .header("x-opencode-session", session)
}

/// The API of the Go subscription (the balance's is the provider's default
/// base URL).
pub(crate) const GO_BASE_URL: &str = "https://opencode.ai/inference/go/openai/v1";
/// The two APIs' names, in the workspace's config and in the catalog.
const BALANCE: &str = "opencode";
const GO: &str = "opencode-go";

/// A model the workspace can use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceModel {
    pub id: String,
    /// Included in the Go subscription, rather than paid from the balance.
    pub go: bool,
}

/// The models last listed, and the key they were listed for (`None`: the
/// account).
type Listed = Option<(Option<String>, Vec<WorkspaceModel>)>;
static LISTED: Mutex<Listed> = Mutex::new(None);

fn forget_models() {
    *LISTED.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// The catalog's name for the API that serves `id` (its wire name).
pub(crate) const fn catalog_id(go: bool) -> &'static str {
    if go {
        GO
    } else {
        BALANCE
    }
}

/// Whether the Go subscription serves `id`. Asks the workspace once per
/// process and sign-in. When it cannot say, a model the plan is known to
/// include counts as Go: that never spends the balance unasked.
pub(crate) async fn on_go(id: &str, api_key: Option<&str>) -> bool {
    let listed = || {
        let listed = LISTED.lock().unwrap_or_else(PoisonError::into_inner);
        let (key, models) = listed.as_ref()?;
        (key.as_deref() == api_key).then(|| models.iter().any(|model| model.go && model.id == id))
    };
    if let Some(go) = listed() {
        return go;
    }
    match workspace_models(api_key).await {
        Ok(models) => models.iter().any(|model| model.go && model.id == id),
        Err(_) => super::catalog::lists_model(GO, id).unwrap_or(false),
    }
}

/// Whether the Go subscription pays for `model` (`opencode/…`), as far as it
/// is known without asking: from the models last listed, else the catalog.
#[must_use]
pub fn plan_pays(model: &str) -> bool {
    let Some((prefix, id)) = model.split_once('/') else {
        return false;
    };
    if !matches!(prefix, BALANCE | GO) {
        return false;
    }
    let listed = LISTED.lock().unwrap_or_else(PoisonError::into_inner);
    match listed.as_ref() {
        Some((_, models)) => models.iter().any(|model| model.go && model.id == id),
        None => super::catalog::lists_model(GO, id).unwrap_or(false),
    }
}

/// The models the workspace can use for writing text: the subscription's,
/// then those only the balance pays for. Asks as the owner of `api_key`, or
/// without one as the signed-in account.
pub async fn workspace_models(api_key: Option<&str>) -> Result<Vec<WorkspaceModel>, String> {
    let (server, account) = match api_key {
        Some(_) => (console_server(), None),
        None => {
            let session = saved_session().ok_or(SIGNED_OUT)?;
            (session.server.clone(), Some(session))
        }
    };
    let request = http()
        .map_err(|error| error.to_string())?
        .get(format!("{server}/api/v2/config"));
    let response = match (api_key, account) {
        (Some(key), _) => request.bearer_auth(key).send().await.map_err(Into::into),
        _ => send_with_account(request).await,
    }
    .map_err(|error: ApiError| error.to_string())?;
    let status = response.status();
    let config: Value = response.json().await.unwrap_or_default();
    if config.get("_tag").and_then(Value::as_str) == Some("SsoRequired") {
        return Err(format!(
            "your workspace requires SSO; sign in at {server} and try again"
        ));
    }
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    let balance_url = super::hosted::hosted_openai_provider(BALANCE)
        .ok_or("unknown provider")?
        .config
        .default_base_url;
    let (go, balance) = tokio::join!(
        super::hosted::list_models(GO_BASE_URL, "", false),
        super::hosted::list_models(balance_url, "", false),
    );
    let known = |provider, id: &str| super::catalog::lists_model(provider, id).unwrap_or(true);
    let go = text_models(&config, GO, go?, |id| known(GO, id));
    // OpenCode serves the balance's free models to its own app only.
    let balance = text_models(&config, BALANCE, balance?, |id| {
        known(BALANCE, id) && !super::catalog::is_free(BALANCE, id)
    });
    let models = merge(go, balance);
    *LISTED.lock().unwrap_or_else(PoisonError::into_inner) =
        Some((api_key.map(str::to_string), models.clone()));
    Ok(models)
}

fn merge(go: Vec<String>, balance: Vec<String>) -> Vec<WorkspaceModel> {
    let balance = balance
        .into_iter()
        .filter(|id| !go.contains(id))
        .map(|id| WorkspaceModel { id, go: false })
        .collect::<Vec<_>>();
    let mut models = go
        .into_iter()
        .map(|id| WorkspaceModel { id, go: true })
        .collect::<Vec<_>>();
    models.extend(balance);
    models
}

/// The `listed` models as the workspace changed them. Its config only holds
/// the differences: `{"providers": {"opencode": {"models": {"glm-5.3":
/// {"disabled": true}, "our-own": {"package": …}}}}}`. A provider it leaves
/// out is not offered, and neither are listed models `usable` refuses.
fn text_models(
    config: &Value,
    provider: &str,
    listed: Vec<String>,
    usable: impl Fn(&str) -> bool,
) -> Vec<String> {
    let entry = &config["providers"][provider];
    if !entry.is_object() {
        return Vec::new();
    }
    let changed = entry["models"].as_object();
    let mut ids = listed;
    ids.extend(changed.into_iter().flatten().map(|(id, _)| id.clone()));
    ids.sort();
    ids.dedup();
    ids.retain(|id| {
        let model = &entry["models"][id.as_str()];
        let offered = model.is_object() || usable(id);
        offered && model["disabled"] != Value::Bool(true)
    });
    ids
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    type Requests = Arc<Mutex<Vec<String>>>;

    /// Answers each request with the next `(status, body)`, and records them.
    async fn console(replies: Vec<(u16, Value)>) -> (String, Requests) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}/console", listener.local_addr().unwrap());
        let seen = Requests::default();
        let requests = Arc::clone(&seen);
        tokio::spawn(async move {
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut text = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let read = socket.read(&mut chunk).await.unwrap();
                    text.extend_from_slice(&chunk[..read]);
                    let request = String::from_utf8_lossy(&text).to_string();
                    let Some((head, sent)) = request.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|length| length.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if read == 0 || sent.len() >= length {
                        break;
                    }
                }
                requests
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&text).to_string());
                let body = body.to_string();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (server, seen)
    }

    /// Points credentials at an empty directory for one test.
    struct Home {
        dir: std::path::PathBuf,
        previous: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn new(name: &str) -> Self {
            let lock = crate::test_env_lock();
            let dir =
                std::env::temp_dir().join(format!("claw-opencode-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let previous = std::env::var_os("CLAW_CONFIG_HOME");
            std::env::set_var("CLAW_CONFIG_HOME", &dir);
            Self {
                dir,
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(previous) => std::env::set_var("CLAW_CONFIG_HOME", previous),
                None => std::env::remove_var("CLAW_CONFIG_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn session(server: &str, expires_at: u64) -> Session {
        Session {
            server: server.to_string(),
            access_token: "old".to_string(),
            refresh_token: "refresh-1".to_string(),
            expires_at,
            org_id: Some("org_1".to_string()),
            org_name: Some("Lab".to_string()),
            email: Some("me@example.com".to_string()),
        }
    }

    fn tokens() -> Value {
        json!({"access_token": "new", "refresh_token": "refresh-2", "expires_in": 3600, "org_id": "org_1"})
    }

    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn device_login_waits_for_approval_and_names_the_workspace() {
        block_on(async {
            let (server, requests) = console(vec![
                (
                    200,
                    json!({"device_code": "dev", "user_code": "ABCD-EFGH",
                        "verification_uri_complete": "/console/device?user_code=ABCD-EFGH",
                        "expires_in": 600, "interval": 5}),
                ),
                (400, json!({"error": "authorization_pending"})),
                (400, json!({"error": "slow_down"})),
                (400, json!({"error": "access_denied"})),
                (502, json!("bad gateway")),
            ])
            .await;
            let login = start_at(&server).await.unwrap();
            assert_eq!(login.user_code, "ABCD-EFGH");
            assert_eq!(login.url, format!("{server}/device?user_code=ABCD-EFGH"));
            assert!(requests.lock().unwrap()[0].contains(r#""client_id":"claw""#));
            let poll = async || poll_device_login(&login).await;
            assert!(matches!(poll().await, Ok(DevicePoll::Pending)));
            assert!(matches!(poll().await, Ok(DevicePoll::SlowDown)));
            assert!(matches!(poll().await, Ok(DevicePoll::Failed(_))));
            assert!(poll().await.is_err(), "a server error is not a refusal");
        });
    }

    #[test]
    fn approval_gives_a_session_even_without_the_account_details() {
        block_on(async {
            let (server, _) =
                console(vec![(200, tokens()), (500, json!({})), (500, json!({}))]).await;
            let login = DeviceLogin {
                server,
                device_code: "dev".into(),
                user_code: String::new(),
                url: String::new(),
                interval: Duration::from_secs(5),
                expires_in: Duration::from_secs(600),
            };
            let Ok(DevicePoll::Approved(session)) = poll_device_login(&login).await else {
                panic!("not approved");
            };
            assert_eq!(session.label(), "org_1");
            assert!(session.expires_at > now() + 3000);
        });
    }

    #[test]
    fn sign_in_is_saved_privately_and_removed_on_sign_out() {
        let home = Home::new("save");
        assert!(saved_session().is_none());
        save_session(&session(DEFAULT_SERVER, 1)).unwrap();
        assert_eq!(
            saved_session().unwrap().label(),
            "me@example.com (Lab)".to_string()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = std::fs::metadata(home.dir.join("credentials.json")).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }
        assert!(sign_out().unwrap());
        assert!(!sign_out().unwrap());
        assert!(saved_session().is_none());
        drop(home);
    }

    #[test]
    fn token_only_serves_the_host_that_issued_it() {
        let _home = Home::new("origin");
        let zen = "https://opencode.ai/inference/openai/v1";
        assert!(!account_serves(API_KEY_ENV, zen), "signed out");
        save_session(&session(DEFAULT_SERVER, 1)).unwrap();
        assert!(account_serves(API_KEY_ENV, zen));
        assert!(!account_serves(API_KEY_ENV, "https://evil.example/v1"));
        assert!(!account_serves(
            API_KEY_ENV,
            "https://opencode.ai.evil.example/v1"
        ));
        assert!(!account_serves(
            API_KEY_ENV,
            "http://opencode.ai/inference/openai/v1"
        ));
        assert!(!account_serves("ZAI_API_KEY", zen));
    }

    #[test]
    fn expired_token_is_refreshed_once_and_saved() {
        let _home = Home::new("refresh");
        block_on(async {
            let (server, requests) = console(vec![(200, tokens())]).await;
            save_session(&session(&server, now() + 10)).unwrap();
            // The second one finds the refreshed token instead of spending
            // the used refresh token.
            let (a, b) = tokio::join!(fresh_session(None), fresh_session(None));
            assert!(a.is_ok_and(|session| session.access_token == "new"));
            assert!(b.is_ok_and(|session| session.access_token == "new"));
            let requests = requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert!(requests[0].contains("refresh-1"));
        });
        let saved = saved_session().unwrap();
        assert_eq!(saved.refresh_token, "refresh-2");
        assert_eq!(saved.label(), "me@example.com (Lab)");
    }

    #[test]
    fn rejected_token_is_refreshed_and_the_request_sent_again() {
        let _home = Home::new("rejected");
        block_on(async {
            let (server, requests) = console(vec![
                (401, json!({"_tag": "Unauthorized"})),
                (200, tokens()),
                (200, json!({})),
            ])
            .await;
            save_session(&session(&server, now() + 3000)).unwrap();
            let request = identify(http().unwrap().get(&server), Some("chat-1"));
            let response = send_with_account(request).await.unwrap();
            assert!(response.status().is_success());
            let requests = requests.lock().unwrap();
            assert!(requests[0].contains("Bearer old"));
            assert!(requests[2].contains("Bearer new"));
            assert!(requests[2].contains("x-org-id: org_1"));
            assert!(requests[2].contains("x-opencode-session: chat-1"));
            assert!(requests[2].contains("user-agent: claw/"));
        });
    }

    #[test]
    fn revoked_session_asks_to_sign_in_again() {
        let _home = Home::new("revoked");
        block_on(async {
            let (server, _) = console(vec![(400, json!({"error": "invalid_grant"}))]).await;
            save_session(&session(&server, 1)).unwrap();
            let error = fresh_session(None).await.err().expect("revoked");
            assert!(error.to_string().contains("/login"), "{error}");
        });
    }

    #[test]
    fn workspace_config_changes_the_listed_models() {
        let chat = "aisdk:@ai-sdk/openai-compatible";
        let config = json!({"providers": {
            "opencode": {"package": chat, "models": {
                "ours": {},
                "off": {"disabled": true}
            }},
            "opencode-go": {"package": chat, "models": {}}
        }});
        let listed = || ["off", "kimi-k3", "bge-m3"].map(str::to_string).to_vec();
        let offered =
            |config: &Value, provider| text_models(config, provider, listed(), |id| id != "bge-m3");
        assert_eq!(offered(&config, "opencode"), ["kimi-k3", "ours"]);
        // No changes: everything listed is offered.
        assert_eq!(offered(&config, "opencode-go"), ["kimi-k3", "off"]);
        assert!(offered(&json!({"providers": {}}), "opencode").is_empty());
    }

    #[test]
    fn the_subscription_comes_before_the_balance() {
        let ids = |ids: &[&str]| ids.iter().map(ToString::to_string).collect::<Vec<_>>();
        let models = merge(ids(&["glm", "kimi"]), ids(&["claude", "kimi"]));
        let found = models
            .iter()
            .map(|model| (model.id.as_str(), model.go))
            .collect::<Vec<_>>();
        assert_eq!(found, [("glm", true), ("kimi", true), ("claude", false)]);
    }
}
