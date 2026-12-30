//! Shared address book sign-in. Flutter carries only a book identifier. The
//! reference stays on its transport and is consumed by one login challenge.
use super::{AuditOwner, LoginConfigHandler};
use base::message_proto::Hash;
use hbb_common::{
    anyhow::anyhow,
    bail,
    config::{Config, PeerScope},
    sha2::{Digest, Sha256},
    ResultType,
};
use serde_json::{json, Value};
use std::{
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use url::{Host, Url};
use zeroize::Zeroizing;

const DENIED: &str = "Address book access expired or denied. Please reopen the entry.";
const MAX_RESPONSE: usize = 2048;
const PREFIX: &str = "idesk-book-v1:";

#[derive(PartialEq, Eq)]
pub(super) enum Launch {
    Managed(String),
    Manual,
    Invalid,
}

impl Launch {
    pub(super) fn selector(&self) -> Option<String> {
        match self {
            Self::Manual => Some("idesk-book-manual".into()),
            Self::Managed(guid) => Some(format!("{PREFIX}{guid}")),
            Self::Invalid => None,
        }
    }

    pub(super) fn parse(field: String) -> Self {
        if field == "idesk-book-manual" {
            return Self::Manual;
        }
        if let Some(guid) = field.strip_prefix(PREFIX) {
            if guid.len() == 36 && uuid::Uuid::parse_str(guid).is_ok() {
                return Self::Managed(guid.to_owned());
            }
        }
        // An old UI or stale cached profile cannot inject a shared password.
        Self::Invalid
    }
}

// No Debug, Clone or serialization. A parallel port forward owns a different
// grant even when it uses the same window and LoginConfigHandler.
pub(crate) struct Pending {
    id: String,
    guid: String,
}

struct Grant {
    reference: Zeroizing<String>,
    until: Instant,
}

impl Grant {
    fn check(&self) -> ResultType<()> {
        if Instant::now() >= self.until {
            bail!(DENIED);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct TerminalLogin(Option<(Zeroizing<String>, Zeroizing<String>)>);

impl TerminalLogin {
    pub(crate) fn for_attempt(&mut self, user: String, password: String) -> (String, String) {
        // The retry dialog only sends the device password. A new OS identity
        // replaces the entire tuple and must never inherit the old password.
        if !user.is_empty() || !password.is_empty() {
            self.0 = Some((Zeroizing::new(user), Zeroizing::new(password)));
        }
        self.0.as_ref().map(|(u, p)| (u.as_str().to_owned(), p.as_str().to_owned()))
            .unwrap_or_default()
    }

    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }
}

fn endpoint(api: &str, path: &str) -> Option<Url> {
    let mut url = Url::parse(api).ok()?;
    let local = match url.host()? {
        Host::Ipv4(ip) => ip == std::net::Ipv4Addr::LOCALHOST,
        Host::Ipv6(ip) => ip == std::net::Ipv6Addr::LOCALHOST,
        Host::Domain(_) => false,
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.path_segments_mut().ok()?.pop_if_empty().extend(["api", "ab", path]);
    Some(url)
}

fn binding(login: &LoginConfigHandler) -> Option<(&AuditOwner, &str)> {
    if !login.owns_current_server()
        || !PeerScope::is_server_id(&login.id)
        || login.other_server.is_some()
        || login.switch_uuid.is_some()
        || crate::common::is_direct_ip_access(&login.id)
    {
        return None;
    }
    let Launch::Managed(guid) = login.book.as_ref()? else {
        return None;
    };
    Some((login.active_owner()?, guid))
}

fn proxy_address(proxy: String) -> String {
    // Address book hosts must be resolved by the SOCKS proxy, including
    // when the saved configuration spells out the SOCKS5 scheme.
    match proxy.split_once("://") {
        None => format!("socks5h://{proxy}"),
        Some((scheme, address)) if scheme.eq_ignore_ascii_case("socks5") => {
            format!("socks5h://{address}")
        }
        _ => proxy,
    }
}

fn client_for(url: &Url) -> ResultType<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .use_rustls_tls()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(6));
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        builder = builder.use_preconfigured_tls(hbb_common::verifier::client_config(false)?);
    }
    if let Some(conf) = Config::get_socks() {
        if url.scheme() != "https" {
            bail!(DENIED);
        }
        let mut proxy = reqwest::Proxy::all(proxy_address(conf.proxy))?;
        if !conf.username.is_empty() && !conf.password.is_empty() {
            proxy = proxy.basic_auth(&conf.username, &conf.password);
        }
        builder = builder.proxy(proxy);
    }
    Ok(builder.build()?)
}

// Flutter never receives a response body here. A proxy error or a 200 JSON
// error from an older server may include some of the submitted form data.
pub(crate) async fn write(
    destination: &str,
    method: &str,
    body: Option<String>,
    headers: &str,
) -> ResultType<String> {
    let (operation, method) = match method {
        "book-post" => ("add", reqwest::Method::POST),
        "book-put" => ("update", reqwest::Method::PUT),
        _ => bail!(DENIED),
    };
    let owner = AuditOwner::current().ok_or_else(|| anyhow!(DENIED))?;
    let mut target = endpoint(&owner.api, "peer").ok_or_else(|| anyhow!(DENIED))?;
    let requested = Url::parse(destination)?;
    let guid = requested.path().rsplit('/').next().ok_or_else(|| anyhow!(DENIED))?;
    if guid.len() != 36 || uuid::Uuid::parse_str(guid).is_err() {
        bail!(DENIED);
    }
    target.path_segments_mut().map_err(|_| anyhow!(DENIED))?.extend([operation, guid]);
    if requested != target {
        bail!(DENIED);
    }
    let content: Value = serde_json::from_str(body.as_deref().unwrap_or(""))?;
    let id = content["id"].as_str().ok_or_else(|| anyhow!(DENIED))?;
    if !PeerScope::is_server_id(id) || !content["password"].is_string() || content.get("hash").is_some() {
        bail!(DENIED);
    }
    let client = client_for(&target)?;
    let headers: Value = serde_json::from_str(headers)?;
    let token = crate::get_local_option("access_token");
    if token.is_empty() || headers["Authorization"] != format!("Bearer {}", token)
        || AuditOwner::current().as_ref() != Some(&owner)
    {
        bail!(DENIED);
    }
    let mut response = client.request(method, target).bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&content).send().await?;
    if response.status() != reqwest::StatusCode::OK || response.chunk().await?.is_some()
        || AuditOwner::current().as_ref() != Some(&owner)
    {
        bail!(DENIED);
    }
    Ok("book-ok".to_owned())
}

async fn post(
    lc: &Arc<RwLock<LoginConfigHandler>>,
    id: &str,
    guid: &str,
    action: &str,
    body: Value,
) -> ResultType<Value> {
    let (url, fingerprint) = {
        let login = lc.read().unwrap();
        let (owner, current) = binding(&login).ok_or_else(|| anyhow!(DENIED))?;
        if login.id != id || current != guid {
            bail!(DENIED);
        }
        (endpoint(&owner.api, action).ok_or_else(|| anyhow!(DENIED))?, owner.token_hash)
    };

    let client = client_for(&url)?;
    let token = crate::get_local_option("access_token");
    let current: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    if token.is_empty() || current != fingerprint || binding(&lc.read().unwrap()).is_none() {
        bail!(DENIED);
    }
    let mut response = client.post(url).bearer_auth(token)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&body).send().await?;
    if response.status() != reqwest::StatusCode::OK {
        bail!(DENIED);
    }
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await? {
        if part.len() > MAX_RESPONSE - bytes.len() {
            bail!(DENIED);
        }
        bytes.extend_from_slice(&part);
    }
    let login = lc.read().unwrap();
    let (owner, current) = binding(&login).ok_or_else(|| anyhow!(DENIED))?;
    if id != login.id || current != guid || owner.token_hash != fingerprint {
        bail!(DENIED);
    }
    Ok(serde_json::from_slice(&bytes)?)
}

// Validate the local owner and selector before dialing. No expiring ticket
// exists until the secured stream supplies a challenge and the UI is ready.
pub(super) fn prepare(login: &LoginConfigHandler) -> ResultType<Option<Pending>> {
    match &login.book {
        None => Ok(None),
        Some(Launch::Manual) if login.owns_current_server() && PeerScope::is_server_id(&login.id) => Ok(None),
        Some(Launch::Managed(_)) => {
            let (_, guid) = binding(login).ok_or_else(|| anyhow!(DENIED))?;
            Ok(Some(Pending { guid: guid.to_owned(), id: login.id.clone() }))
        }
        _ => bail!(DENIED),
    }
}

async fn authorize(lc: &Arc<RwLock<LoginConfigHandler>>, pending: &Pending) -> ResultType<Grant> {
    let Pending { id, guid } = pending;
    let start = Instant::now();
    let response = post(lc, id, guid, "connect", json!({"guid": guid, "id": id}))
        .await.map_err(|_| anyhow!(DENIED))?;
    let ttl = response["expires_in"].as_u64().filter(|v| (1..=60).contains(v))
        .ok_or_else(|| anyhow!(DENIED))?;
    let reference = response["grant"].as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()))
        .ok_or_else(|| anyhow!(DENIED))?;
    Ok(Grant {
        reference: Zeroizing::new(reference.to_owned()),
        until: start + Duration::from_secs(ttl),
    })
}

fn proof(body: &Value, allow: bool) -> Option<Vec<u8>> {
    match body.get("proof")? {
        Value::Null => Some(Vec::new()),
        Value::String(hex) if allow && hex.len() == 64 && hex.bytes().all(|c| c.is_ascii_hexdigit()) => {
            (0..64).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok()).collect()
        }
        _ => None,
    }
}

pub(super) async fn consume(
    lc: &Arc<RwLock<LoginConfigHandler>>,
    challenge: &Hash,
    trust: &mut crate::trusted_devices::client::Session,
    allow: bool,
) -> ResultType<Vec<u8>> {
    if matches!(lc.read().unwrap().book, Some(Launch::Manual)) {
        return Ok(Vec::new());
    }
    let pending = trust.book_pending.take().ok_or_else(|| anyhow!(DENIED))?;
    if ![&challenge.salt, &challenge.challenge].iter().all(|s| {
        !s.is_empty() && s.len() <= 128 && s.bytes().all(|c| c.is_ascii_graphic())
    }) {
        bail!(DENIED);
    }
    let grant = authorize(lc, &pending).await?;
    grant.check()?;
    let body = json!({
        "id": pending.id, "grant": grant.reference.as_str(), "salt": challenge.salt,
        "challenge": challenge.challenge, "use_credential": allow,
    });
    let answer = post(lc, &pending.id, &pending.guid, "credential", body)
        .await.map_err(|_| anyhow!(DENIED))?;
    let response = proof(&answer, allow).ok_or_else(|| anyhow!(DENIED))?;
    grant.check()?;
    trust.book_authorized = true;
    Ok(response)
}

/// A terminal may first need OS login data. Only that path defers redemption
/// until the credentials dialog returns. Never use the peer file as fallback.
pub(super) async fn handle_hash(
    lc: Arc<RwLock<LoginConfigHandler>>,
    hash: Hash,
    interface: &impl super::Interface,
    trust: &mut crate::trusted_devices::client::Session,
    peer: &mut hbb_common::Stream,
) -> ResultType<()> {
    let (approval, terminal_admin) = {
        let login = lc.read().unwrap();
        (login.skips_saved_password(), login.is_terminal_admin)
    };
    if terminal_admin {
        let kind = if approval { "terminal-admin-login-request-approval" } else { "terminal-admin-login" };
        interface.msgbox(kind, "", "", "");
        return Ok(());
    }
    let password = consume(&lc, &hash, trust, !approval).await?;
    if approval {
        interface.msgbox(
            "wait-remote-accept-nook", "Prompt",
            "Please wait for the remote side to accept your session request...", "",
        );
    } else if password.is_empty() {
        interface.msgbox("input-password", "Password Required", "", "");
    }
    super::send_login(lc, String::new(), String::new(), password, trust, peer).await
}

pub(super) async fn ui_password(
    lc: &Arc<RwLock<LoginConfigHandler>>,
    typed: &str,
    trust: &mut crate::trusted_devices::client::Session,
) -> ResultType<Vec<u8>> {
    let (hash, approval) = {
        let login = lc.read().unwrap();
        (login.hash.clone(), login.skips_saved_password())
    };
    if hash.salt.is_empty() || hash.challenge.is_empty() {
        bail!(DENIED);
    }
    if trust.book_pending.is_some() {
        // A mapping may receive Data::Login before its own challenge. It must
        // consume its own authorization even when the password was typed.
        let password = consume(lc, &hash, trust, !approval && typed.is_empty()).await?;
        if !password.is_empty() {
            return Ok(password);
        }
    }
    if typed.is_empty() || approval {
        return Ok(Vec::new());
    }
    // A manually typed retry in this window is also session-only.
    let h1 = Sha256::new().chain_update(typed.as_bytes()).chain_update(hash.salt.as_bytes()).finalize();
    Ok(Sha256::new().chain_update(h1).chain_update(hash.challenge.as_bytes()).finalize().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_proxy_resolves_socks_hosts_remotely_and_preserves_http_proxies() {
        for proxy in ["[::1]:1080", "socks5://[::1]:1080", "SOCKS5://[::1]:1080", "socks5h://[::1]:1080"] {
            let address = proxy_address(proxy.into());
            assert_eq!(address, "socks5h://[::1]:1080");
            assert!(reqwest::Proxy::all(address).is_ok());
        }
        for proxy in ["http://proxy.example:8080", "https://proxy.example"] {
            assert_eq!(proxy_address(proxy.into()), proxy);
        }
    }

    #[test]
    fn only_the_expected_book_marker_and_origin_are_accepted() {
        assert!(matches!(Launch::parse("not a marker".into()), Launch::Invalid));
        assert!(matches!(Launch::parse("idesk-book-v1:123".into()), Launch::Invalid));
        assert!(matches!(Launch::parse("idesk-book-v1:53a6a065-e591-450f-9f93-62913f340310".into()), Launch::Managed(_)));
        assert!(endpoint("http://external.example", "connect").is_none());
        assert!(endpoint("https://user@example.org", "connect").is_none());
        assert!(endpoint("https://example.org/?query", "connect").is_none());
        assert!(endpoint("http://[::1]:18080", "connect").is_some());
        assert_eq!(endpoint("https://example.org/base/", "credential").unwrap().path(), "/base/api/ab/credential");
    }

    use hbb_common::tokio;

    #[tokio::test]
    async fn expired_and_missing_grants_fail_closed_before_network_io() {
        let mut login = LoginConfigHandler::default();
        let guid = uuid::Uuid::new_v4().to_string();
        login.book = Some(Launch::Managed(guid.clone()));
        let lc = Arc::new(RwLock::new(login));
        let mut trust = crate::trusted_devices::client::Session::default();
        let expired = Grant { reference: Zeroizing::new("a".repeat(64)), until: Instant::now() };
        assert!(expired.check().is_err());
        trust.book_pending = Some(Pending { id: "123456".to_owned(), guid });
        let mut hash = Hash::default();
        hash.salt = "one".to_owned();
        hash.challenge = "two".to_owned();
        for _ in 0..2 {
            assert!(consume(&lc, &hash, &mut trust, true).await.is_err());
            assert!(trust.book_pending.is_none());
            assert!(!trust.book_authorized);
        }
    }

    #[test]
    fn terminal_retry_keeps_only_the_current_login_until_completion() {
        let mut os = TerminalLogin::default();
        let first = os.for_attempt("admin".into(), "first".into());
        assert_eq!(os.for_attempt(String::new(), String::new()), first);
        assert_eq!(os.for_attempt("next".into(), String::new()), ("next".into(), String::new()));
        os.clear();
        assert_eq!(os.for_attempt(String::new(), String::new()), (String::new(), String::new()));
    }

    #[test]
    fn a_login_proof_is_already_the_final_wire_value_and_null_never_means_saved() {
        let hex = "d650dada78a542a115d1fdb8094819d8fecfa0b79f78e58e057ee67aee88a2ec";
        let h1 = Sha256::digest(b"Escrowed-Pa55Zx8pQ2");
        let expected = Sha256::new().chain_update(h1).chain_update(b"chal-2").finalize();
        assert_eq!(proof(&json!({"proof": hex}), true).unwrap(), expected.to_vec());
        assert!(proof(&json!({"proof": hex}), false).is_none());
        assert!(proof(&json!({"hash": hex}), true).is_none());
        assert!(proof(&json!({"proof": "x".repeat(64)}), true).is_none());
        assert_eq!(proof(&json!({"proof": null}), true), Some(Vec::new()));
    }
}
