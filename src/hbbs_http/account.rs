use super::HbbHttpResponse;
use crate::hbbs_http::create_http_client_with_url;
use hbb_common::{
    config::{Config, LocalConfig},
    log, ResultType,
};
use serde_derive::{Deserialize, Serialize};
use serde_repr::{Deserialize_repr, Serialize_repr};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use url::Url;

lazy_static::lazy_static! {
    static ref OIDC_SESSION: Arc<RwLock<OidcSession>> = Arc::new(RwLock::new(OidcSession::new()));
}

const QUERY_INTERVAL_SECS: f32 = 1.0;
const QUERY_TIMEOUT_SECS: u64 = 60 * 3;

const REQUESTING_ACCOUNT_AUTH: &str = "Requesting account auth";
const WAITING_ACCOUNT_AUTH: &str = "Waiting account auth";
const LOGIN_ACCOUNT_AUTH: &str = "Login account auth";

#[derive(Deserialize, Clone)]
pub struct OidcAuthUrl {
    code: String,
    url: Url,
}

impl OidcAuthUrl {
    // Only pass web links to the system browser. Other schemes can start
    // native handlers or access files without a browser prompt.
    fn is_web_login(&self) -> bool {
        self.url.has_host() && matches!(self.url.scheme(), "http" | "https")
    }
}

#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct DeviceInfo {
    /// Linux , Windows , Android ...
    #[serde(default)]
    pub os: String,

    /// `browser` or `client`
    #[serde(default)]
    pub r#type: String,

    /// device name from rustdesk client,
    /// browser info(name + version) from browser
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WhitelistItem {
    data: String, // ip / device uuid
    info: DeviceInfo,
    exp: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserInfo {
    #[serde(default, flatten)]
    pub settings: UserSettings,
    #[serde(default)]
    pub login_device_whitelist: Vec<WhitelistItem>,
    #[serde(default)]
    pub other: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UserSettings {
    #[serde(default)]
    pub email_verification: bool,
    #[serde(default)]
    pub email_alarm_notification: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize_repr, Deserialize_repr)]
#[repr(i64)]
pub enum UserStatus {
    Disabled = 0,
    Normal = 1,
    Unverified = -1,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPayload {
    pub name: String,
    #[serde(default)]
    pub account_uid: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub status: UserStatus,
    pub info: UserInfo,
    #[serde(default)]
    pub is_admin: bool,
    #[serde(default)]
    pub third_auth_type: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct AuthBody {
    #[serde(default, skip_serializing)]
    device_ticket: Option<String>,
    #[serde(default, skip_serializing)]
    device_ticket_exp: Option<u64>,
    pub access_token: String,
    pub r#type: String,
    #[serde(default)]
    pub tfa_type: String,
    #[serde(default)]
    pub secret: String,
    pub user: UserPayload,
}

pub struct OidcSession {
    warmed_api_server: Option<String>,
    state_msg: &'static str,
    failed_msg: String,
    code_url: Option<OidcAuthUrl>,
    auth_body: Option<AuthBody>,
    auth_attempt: u64,
    server_epoch: u64,
    peer_epoch: u64,
    running: bool,
    query_timeout: Duration,
}

#[derive(Serialize)]
pub struct AuthResult {
    pub state_msg: String,
    pub failed_msg: String,
    pub url: Option<String>,
    pub auth_body: Option<AuthBody>,
}

impl Default for UserStatus {
    fn default() -> Self {
        UserStatus::Normal
    }
}

impl OidcSession {
    fn new() -> Self {
        Self {
            warmed_api_server: None,
            state_msg: REQUESTING_ACCOUNT_AUTH,
            failed_msg: "".to_owned(),
            code_url: None,
            auth_body: None,
            auth_attempt: 0,
            server_epoch: Config::server_epoch(),
            peer_epoch: Config::peer_epoch(),
            running: false,
            query_timeout: Duration::from_secs(QUERY_TIMEOUT_SECS),
        }
    }

    fn ensure_client(api_server: &str) {
        let mut write_guard = OIDC_SESSION.write().unwrap();
        if write_guard.warmed_api_server.as_deref() == Some(api_server) {
            return;
        }
        // This URL is used to detect the appropriate TLS implementation for the server.
        let login_option_url = format!("{}/api/login-options", api_server);
        if create_http_client_with_url(&login_option_url).is_ok() {
            write_guard.warmed_api_server = Some(api_server.to_owned());
        }
    }

    fn auth(
        api_server: &str,
        op: &str,
        id: &str,
        uuid: &str,
    ) -> ResultType<HbbHttpResponse<OidcAuthUrl>> {
        Self::ensure_client(api_server);
        let body = serde_json::json!({
            "op": op,
            "id": id,
            "uuid": uuid,
            "deviceInfo": crate::ui_interface::get_login_device_info(),
            "apiDomain": api_server,
        })
        .to_string();
        let resp = crate::post_request_sync(format!("{}/api/oidc/auth", api_server), body, "")?;
        HbbHttpResponse::parse(&resp)
    }

    fn query(
        api_server: &str,
        code: &str,
        id: &str,
        uuid: &str,
    ) -> ResultType<HbbHttpResponse<AuthBody>> {
        let url = Url::parse_with_params(
            &format!("{}/api/oidc/auth-query", api_server),
            &[("code", code), ("id", id), ("uuid", uuid)],
        )?;
        Self::ensure_client(api_server);
        #[derive(Deserialize)]
        struct HttpResponseBody {
            body: String,
        }

        let resp =
            crate::http_request_sync(url.to_string(), "GET".to_owned(), None, "{}".to_owned())?;
        let resp = serde_json::from_str::<HttpResponseBody>(&resp)?;
        HbbHttpResponse::parse(&resp.body)
    }

    fn reset(&mut self) {
        self.state_msg = REQUESTING_ACCOUNT_AUTH;
        self.failed_msg = "".to_owned();
        self.running = false;
        self.code_url = None;
        self.auth_body = None;
    }

    fn before_task(&mut self) {
        self.reset();
        self.running = true;
    }

    fn after_task(&mut self) {
        self.running = false;
    }

    fn start_auth_attempt(&mut self, server_epoch: u64, peer_epoch: u64) -> u64 {
        self.server_epoch = server_epoch;
        self.peer_epoch = peer_epoch;
        self.auth_body = None;
        self.code_url = None;
        self.auth_attempt = self.auth_attempt.wrapping_add(1);
        self.auth_attempt
    }

    fn cancel_auth_attempt(&mut self) {
        self.auth_body = None;
        self.code_url = None;
        self.auth_attempt = self.auth_attempt.wrapping_add(1);
    }

    fn is_current_auth_attempt(&self, auth_attempt: u64) -> bool {
        self.auth_attempt == auth_attempt && self.server_epoch == Config::server_epoch()
    }

    fn auth_attempt_is_current(auth_attempt: u64) -> bool {
        OIDC_SESSION
            .read()
            .unwrap()
            .is_current_auth_attempt(auth_attempt)
    }

    fn set_state_if_current(auth_attempt: u64, state_msg: &'static str, failed_msg: String) {
        let mut session = OIDC_SESSION.write().unwrap();
        if session.is_current_auth_attempt(auth_attempt) {
            session.set_state(state_msg, failed_msg);
        }
    }

    fn sleep(secs: f32) {
        std::thread::sleep(std::time::Duration::from_secs_f32(secs));
    }

    fn auth_task(
        api_server: String,
        scope: String,
        op: String,
        id: String,
        uuid: String,
        remember_me: bool,
        auth_attempt: u64,
    ) {
        if !Self::auth_attempt_is_current(auth_attempt) {
            return;
        }
        log::info!("Requesting OIDC authorization");
        let auth_request_res = Self::auth(&api_server, &op, &id, &uuid);
        if !Self::auth_attempt_is_current(auth_attempt) {
            return;
        }
        let code_url = match auth_request_res {
            Ok(HbbHttpResponse::Data(code_url)) if code_url.is_web_login() => code_url,
            Ok(HbbHttpResponse::<_>::Error(err)) => {
                Self::set_state_if_current(auth_attempt, REQUESTING_ACCOUNT_AUTH, err);
                return;
            }
            Ok(_) => {
                Self::set_state_if_current(
                    auth_attempt,
                    REQUESTING_ACCOUNT_AUTH,
                    "Invalid auth response".to_owned(),
                );
                return;
            }
            Err(err) => {
                Self::set_state_if_current(auth_attempt, REQUESTING_ACCOUNT_AUTH, err.to_string());
                return;
            }
        };

        {
            let mut session = OIDC_SESSION.write().unwrap();
            if !session.is_current_auth_attempt(auth_attempt) {
                return;
            }
            session.set_state(WAITING_ACCOUNT_AUTH, "".to_owned());
            session.code_url = Some(code_url.clone());
        }

        let begin = Instant::now();
        let query_timeout = OIDC_SESSION.read().unwrap().query_timeout;
        while Self::auth_attempt_is_current(auth_attempt) && begin.elapsed() < query_timeout {
            let query_result = Self::query(&api_server, &code_url.code, &id, &uuid);
            if !Self::auth_attempt_is_current(auth_attempt) {
                return;
            }
            match query_result {
                Ok(HbbHttpResponse::<_>::Data(mut auth_body)) => {
                    let mut session = OIDC_SESSION.write().unwrap();
                    if !session.is_current_auth_attempt(auth_attempt) {
                        return;
                    }
                    if scope.is_empty() || scope != crate::ui_interface::account_scope() {
                        session.set_state(WAITING_ACCOUNT_AUTH, "Server changed".to_owned());
                        return;
                    }
                    let before = session.peer_epoch;
                    if Config::peer_epoch() != before {
                        session.set_state(WAITING_ACCOUNT_AUTH, "Server changed".to_owned());
                        return;
                    }
                    let target = auth_body.device_ticket.as_ref()
                        .and_then(|_| crate::ui_interface::login_target(before));
                    if auth_body.r#type == "access_token" && remember_me {
                        LocalConfig::save_account_at(
                            scope.clone(),
                            auth_body.access_token.clone(),
                            serde_json::json!({
                                "name": auth_body.user.name,
                                "account_uid": auth_body.user.account_uid,
                                "display_name": auth_body.user.display_name,
                                "avatar": auth_body.user.avatar,
                                "status": auth_body.user.status
                            })
                            .to_string(),
                            before,
                        );
                        if LocalConfig::account_option(&scope, "access_token") != auth_body.access_token {
                            session.set_state(WAITING_ACCOUNT_AUTH, "Could not save login".to_owned());
                            return;
                        }
                    }
                    if !session.is_current_auth_attempt(auth_attempt) {
                        return;
                    }
                    let ticket = auth_body.device_ticket.take().filter(|_| {
                        auth_body.r#type == "access_token" && !auth_body.access_token.is_empty()
                    });
                    let expiry = auth_body.device_ticket_exp.take();
                    session.set_state(LOGIN_ACCOUNT_AUTH, "".to_owned());
                    session.auth_body = Some(auth_body);
                    drop(session);
                    if let (Some(target), Some(ticket)) = (target, ticket) {
                        target.save(ticket, expiry);
                    }
                    crate::ui_interface::notify_login_change(before);
                    return;
                }
                Ok(HbbHttpResponse::<_>::Error(err)) => {
                    if err.contains("No authed oidc is found") {
                        // ignore, keep querying
                    } else {
                        Self::set_state_if_current(auth_attempt, WAITING_ACCOUNT_AUTH, err);
                        return;
                    }
                }
                // Raw transport errors can include the authorization code.
                Err(err) if !err.is::<serde_json::Error>() => {
                    hbb_common::throttled_log!(
                        crate::common::API_LOG_INTERVAL,
                        warn,
                        "OIDC polling failed (request failed), retrying"
                    );
                }
                Err(_) | Ok(HbbHttpResponse::ErrorFormat | HbbHttpResponse::DataTypeFormat) => {
                    hbb_common::throttled_log!(
                        crate::common::API_LOG_INTERVAL,
                        warn,
                        "OIDC polling failed (invalid response), retrying"
                    );
                }
            }
            Self::sleep(QUERY_INTERVAL_SECS);
        }

        if begin.elapsed() >= query_timeout && Self::auth_attempt_is_current(auth_attempt) {
            Self::set_state_if_current(auth_attempt, WAITING_ACCOUNT_AUTH, "timeout".to_owned());
        }
    }

    fn set_state(&mut self, state_msg: &'static str, failed_msg: String) {
        self.state_msg = state_msg;
        self.failed_msg = failed_msg;
    }

    fn wait_stop_querying() {
        let wait_secs = 0.3;
        while OIDC_SESSION.read().unwrap().running {
            Self::sleep(wait_secs);
        }
    }

    pub fn account_auth(
        api_server: String,
        scope: String,
        op: String,
        id: String,
        uuid: String,
        remember_me: bool,
        server_epoch: u64,
        peer_epoch: u64,
    ) {
        let auth_attempt = OIDC_SESSION
            .write()
            .unwrap()
            .start_auth_attempt(server_epoch, peer_epoch);
        Self::wait_stop_querying();
        {
            let mut session = OIDC_SESSION.write().unwrap();
            if !session.is_current_auth_attempt(auth_attempt) {
                return;
            }
            session.before_task();
        }
        std::thread::spawn(move || {
            Self::auth_task(api_server, scope, op, id, uuid, remember_me, auth_attempt);
            OIDC_SESSION.write().unwrap().after_task();
        });
    }

    fn get_result_(&self) -> AuthResult {
        if self.server_epoch != Config::server_epoch() {
            return AuthResult {
                state_msg: WAITING_ACCOUNT_AUTH.to_owned(),
                failed_msg: "Server changed".to_owned(),
                url: None,
                auth_body: None,
            };
        }
        AuthResult {
            state_msg: self.state_msg.to_string(),
            failed_msg: self.failed_msg.clone(),
            url: self.code_url.as_ref().map(|x| x.url.to_string()),
            auth_body: self.auth_body.clone(),
        }
    }

    pub fn auth_cancel() {
        OIDC_SESSION.write().unwrap().cancel_auth_attempt();
    }

    pub fn get_result() -> AuthResult {
        OIDC_SESSION.read().unwrap().get_result_()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_credentials_are_consumed_only_by_native_storage() {
        let mut body = serde_json::json!({
            "type":"access_token","access_token":"test","user":{"name":"user","info":{}}
        });
        assert!(serde_json::from_value::<AuthBody>(body.clone()).unwrap().device_ticket.is_none());
        body["device_ticket"] = serde_json::json!("credential");
        body["device_ticket_exp"] = serde_json::json!(123);
        let response = serde_json::from_value::<AuthBody>(body).unwrap();
        assert!(response.device_ticket.is_some());
        let published = serde_json::to_value(response).unwrap();
        assert!(published.get("device_ticket").is_none());
        assert!(published.get("device_ticket_exp").is_none());
    }

    #[test]
    fn oidc_never_publishes_a_stale_server_attempt() {
        let mut session = OidcSession::new();
        let stale = Config::server_epoch().wrapping_sub(1);
        let attempt = session.start_auth_attempt(stale, Config::peer_epoch());
        session.code_url = Some(OidcAuthUrl {
            code: String::new(),
            url: Url::parse("https://issuer.example.invalid").unwrap(),
        });
        assert!(!session.is_current_auth_attempt(attempt));
        let result = session.get_result_();
        assert!(result.url.is_none() && result.auth_body.is_none());
        assert!(!result.failed_msg.is_empty());
    }

    #[test]
    fn oidc_login_accepts_only_web_urls() {
        for (url, allowed) in [
            ("https://idp.example.test/authorize", true),
            ("http://localhost:8080/login", true),
            ("file://example.test/shared/login", false),
            ("idesk://connect", false),
            ("mailto:user@example.test", false),
        ] {
            let response = OidcAuthUrl {
                code: String::new(),
                url: Url::parse(url).unwrap(),
            };
            assert_eq!(response.is_web_login(), allowed, "{url}");
        }
    }
}
