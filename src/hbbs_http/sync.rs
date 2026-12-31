use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[cfg(not(any(target_os = "ios")))]
use crate::{common::API_LOG_INTERVAL, ui_interface::get_builtin_option, Connection};
use hbb_common::{
    config::{self, Config, LocalConfig},
    log,
    tokio::{self, sync::broadcast, time::Instant},
};
use base::config::keys;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const UPLOAD_SYSINFO_TIMEOUT: Duration = Duration::from_secs(120);
const TIME_CONN: Duration = Duration::from_secs(3);

#[cfg(any(not(target_os = "ios"), test))]
fn idle_heartbeat_interval() -> Duration {
    const MIN_SECS: u64 = 15;
    const MAX_SECS: u64 = 300;
    let value = Config::get_option(keys::OPTION_API_IDLE_HEARTBEAT_INTERVAL_SECONDS);
    let seconds = value.trim().parse::<u64>().unwrap_or(MIN_SECS);
    Duration::from_secs(seconds.clamp(MIN_SECS, MAX_SECS))
}

#[cfg(any(not(target_os = "ios"), test))]
fn idle_heartbeat_due(url: &str, last_sent: Option<&(String, Instant)>) -> bool {
    last_sent.map_or(true, |(last_url, at)| {
        last_url != url || at.elapsed() >= idle_heartbeat_interval()
    })
}

// Capture both the effective destination and the configuration generation:
// even an A -> B -> A switch invalidates an outstanding request.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SyncTarget {
    epoch: u64,
    api: String,
    id: String,
    scope: String,
}

impl SyncTarget {
    fn current() -> Self {
        Self {
            epoch: Config::server_epoch(),
            api: sync_api(),
            id: Config::get_id(),
            scope: Config::server_scope(),
        }
    }

    fn active(&self) -> bool {
        !self.api.is_empty()
            && !Config::get_bool_option("stop-service")
            && self == &Self::current()
            && self.epoch == Config::server_epoch()
    }

    fn endpoint(&self, route: &str) -> String {
        format!("{}/api/{route}", self.api.trim_end_matches('/'))
    }

    // One acknowledgement for the installed policy, never a global bare timestamp.
    fn acknowledgement(&self, version: i64) -> String {
        json!([self.scope, self.api, self.id, version]).to_string()
    }

    fn version(&self, saved: &str) -> i64 {
        match serde_json::from_str::<(String, String, String, i64)>(saved) {
            Ok((scope, api, id, version))
                if scope == self.scope && api == self.api && id == self.id => version,
            _ => 0,
        }
    }
}

const STRATEGY_ACK: &str = "strategy_ack";

#[derive(Clone)]
pub(crate) struct Disconnect {
    target: SyncTarget,
    connections: Vec<i32>,
}

impl Disconnect {
    pub(crate) fn contains(&self, id: &i32) -> bool {
        self.connections.contains(id) && self.target.active()
    }
}

#[cfg(not(any(target_os = "ios")))]
lazy_static::lazy_static! {
    static ref SENDER : Mutex<broadcast::Sender<Disconnect>> = Mutex::new(start_hbbs_sync());
    static ref PRO: Arc<Mutex<bool>> = Default::default();
}

#[cfg(not(any(target_os = "ios")))]
pub fn start() {
    let _sender = SENDER.lock().unwrap();
}

#[cfg(not(target_os = "ios"))]
pub(crate) fn signal_receiver() -> broadcast::Receiver<Disconnect> {
    SENDER.lock().unwrap().subscribe()
}

#[cfg(not(any(target_os = "ios")))]
fn start_hbbs_sync() -> broadcast::Sender<Disconnect> {
    let (tx, _rx) = broadcast::channel::<Disconnect>(16);
    std::thread::spawn(move || start_hbbs_sync_async());
    return tx;
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StrategyOptions {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub config_options: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra: HashMap<String, String>,
}

#[derive(Default)]
struct InfoUploaded {
    uploaded: bool,
    last_uploaded: Option<Instant>,
    username: Option<String>,
}

impl InfoUploaded {
    fn uploaded(username: String) -> Self {
        Self {
            uploaded: true,
            last_uploaded: None,
            username: Some(username),
        }
    }
}

#[cfg(not(any(target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
async fn start_hbbs_sync_async() {
    let mut interval = crate::idesk_interval(tokio::time::interval_at(
        Instant::now() + TIME_CONN,
        TIME_CONN,
    ));
    let mut last_sent = None;
    let mut info_uploaded = InfoUploaded::default();
    let mut sysinfo_ver = String::new();
    let mut previous = None;
    let mut modified_at = 0i64;
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let target = SyncTarget::current();
                if previous.as_ref() != Some(&target) {
                    modified_at = if previous.is_none() {
                        target.version(&LocalConfig::get_option(STRATEGY_ACK))
                    } else {
                        // Returning to an earlier server needs a fresh policy too.
                        LocalConfig::set_option(STRATEGY_ACK.to_owned(), String::new());
                        0
                    };
                    previous = Some(target.clone());
                    last_sent = None;
                    info_uploaded = InfoUploaded::default();
                    sysinfo_ver.clear();
                    *PRO.lock().unwrap() = false;
                }
                if !target.active() {
                    continue;
                }
                let url = target.endpoint("heartbeat");
                let id = &target.id;
                let conns = Connection::alive_conns();
                // For Windows:
                // We can't skip uploading sysinfo when the username is empty, because the username may
                // always be empty before login. We also need to upload the other sysinfo info.
                //
                // https://github.com/rustdesk/rustdesk/discussions/8031
                // We still need to check the username after uploading sysinfo, because
                // 1. The username may be empty when logining in, and it can be fetched after a while.
                //    In this case, we need to upload sysinfo again.
                // 2. The username may be changed after uploading sysinfo, and we need to upload sysinfo again.
                //
                // The Windows session will switch to the last user session before the restart,
                // so it may be able to get the username before login.
                // But strangely, sometimes we can get the username before login,
                // we may not be able to get the username before login after the next restart.
                let mut v = crate::get_sysinfo();
                let sys_username = v["username"].as_str().unwrap_or_default().to_string();
                // Though the username comparison is only necessary on Windows,
                // we still keep the comparison on other platforms for consistency.
                let need_upload = (!info_uploaded.uploaded || info_uploaded.username.as_ref() != Some(&sys_username)) &&
                    info_uploaded.last_uploaded.map(|x| x.elapsed() >= UPLOAD_SYSINFO_TIMEOUT).unwrap_or(true);
                if need_upload {
                    v["version"] = json!(crate::VERSION);
                    v["id"] = json!(id);
                    v["uuid"] = json!(crate::encode64(hbb_common::get_uuid()));
                    let ab_name = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_NAME);
                    if !ab_name.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_NAME] = json!(ab_name);
                    }
                    let ab_tag = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_TAG);
                    if !ab_tag.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_TAG] = json!(ab_tag);
                    }
                    let ab_alias = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_ALIAS);
                    if !ab_alias.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_ALIAS] = json!(ab_alias);
                    }
                    let ab_note = Config::get_option(keys::OPTION_PRESET_ADDRESS_BOOK_NOTE);
                    if !ab_note.is_empty() {
                        v[keys::OPTION_PRESET_ADDRESS_BOOK_NOTE] = json!(ab_note);
                    }
                    let username = get_builtin_option(keys::OPTION_PRESET_USERNAME);
                    if !username.is_empty() {
                        v[keys::OPTION_PRESET_USERNAME] = json!(username);
                    }
                    let strategy_name = get_builtin_option(keys::OPTION_PRESET_STRATEGY_NAME);
                    if !strategy_name.is_empty() {
                        v[keys::OPTION_PRESET_STRATEGY_NAME] = json!(strategy_name);
                    }
                    let device_group_name = get_builtin_option(keys::OPTION_PRESET_DEVICE_GROUP_NAME);
                    if !device_group_name.is_empty() {
                        v[keys::OPTION_PRESET_DEVICE_GROUP_NAME] = json!(device_group_name);
                    }
                    let device_username = Config::get_option(keys::OPTION_PRESET_DEVICE_USERNAME);
                    if !device_username.is_empty() {
                        v["username"] = json!(device_username);
                    }
                    let device_name = Config::get_option(keys::OPTION_PRESET_DEVICE_NAME);
                    if !device_name.is_empty() {
                        v["hostname"] = json!(device_name);
                    }
                    let note = Config::get_option(keys::OPTION_PRESET_NOTE);
                    if !note.is_empty() {
                        v[keys::OPTION_PRESET_NOTE] = json!(note);
                    }
                    let v = v.to_string();
                    let mut hash = "".to_owned();
                    if crate::is_public(&url) {
                        use sha2::{Digest, Sha256};
                        let mut hasher = Sha256::new();
                        hasher.update(url.as_bytes());
                        hasher.update(&v.as_bytes());
                        let res = hasher.finalize();
                        hash = hbb_common::base64::encode(&res[..]);
                        let old_hash = config::Status::get("sysinfo_hash");
                        let ver = config::Status::get("sysinfo_ver"); // sysinfo_ver is the version of sysinfo on server's side
                        if hash == old_hash {
                            // When the api doesn't exist, Ok("") will be returned in test.
                            let response = crate::post_request(target.endpoint("sysinfo_ver"), String::new(), "").await;
                            if !target.active() {
                                continue;
                            }
                            let samever = match response {
                                Ok(x)  => {
                                    sysinfo_ver = x.clone();
                                    *PRO.lock().unwrap() = true;
                                    x == ver
                                }
                                _ => {
                                    false // to make sure Pro can be assigned in below post for old
                                            // hbbs pro not supporting sysinfo_ver, use false for ensuring
                                }
                            };
                            if samever {
                                info_uploaded = InfoUploaded::uploaded(sys_username);
                                log::info!("sysinfo not changed, skip upload");
                                continue;
                            }
                        }
                    }
                    if !target.active() {
                        continue;
                    }
                    let response = crate::post_request(target.endpoint("sysinfo"), v, "").await;
                    if !target.active() {
                        continue;
                    }
                    match response {
                        Ok(x)  => {
                            if x == "SYSINFO_UPDATED" {
                                info_uploaded = InfoUploaded::uploaded(sys_username);
                                log::info!("sysinfo updated");
                                if !hash.is_empty() {
                                    config::Status::set("sysinfo_hash", hash);
                                    config::Status::set("sysinfo_ver", sysinfo_ver.clone());
                                }
                                *PRO.lock().unwrap() = true;
                            } else if x == "ID_NOT_FOUND" {
                                info_uploaded.last_uploaded = None; // next heartbeat will upload sysinfo again
                            } else {
                                info_uploaded.last_uploaded = Some(Instant::now());
                            }
                        }
                        _ => {
                            info_uploaded.last_uploaded = Some(Instant::now());
                        }
                    }
                }
                let uuid = hbb_common::get_uuid();
                let device = crate::tickets::Device::new(target.scope.clone(), target.epoch, id, &uuid);
                if !crate::tickets::take_retry(&device)
                    && conns.is_empty() && !idle_heartbeat_due(&url, last_sent.as_ref())
                {
                    continue;
                }
                last_sent = Some((url.clone(), Instant::now()));
                let mut v = Value::default();
                v["id"] = json!(id);
                v["uuid"] = json!(crate::encode64(uuid));
                v["dt_exp"] = json!(device.expiry());
                v["ver"] = json!(hbb_common::get_version_number(crate::VERSION));
                if !conns.is_empty() {
                    v["conns"] = json!(conns);
                }
                v["modified_at"] = json!(modified_at);
                if !target.active() {
                    continue;
                }
                let response = crate::post_request(url, v.to_string(), "").await;
                if !target.active() {
                    continue;
                }
                if let Err(err) = &response {
                    hbb_common::throttled_log!(API_LOG_INTERVAL, warn, "Heartbeat failed: {err:?}");
                }
                if let Ok(s) = response {
                    if let Ok(mut rsp) = serde_json::from_str::<HashMap::<&str, Value>>(&s) {
                        if let Some(ticket) = rsp.get("device_ticket").and_then(Value::as_str) {
                            device.save(ticket, rsp.get("device_ticket_exp").and_then(Value::as_u64));
                        }
                        if rsp.remove("sysinfo").is_some() {
                            info_uploaded.uploaded = false;
                            config::Status::set("sysinfo_hash", "".to_owned());
                            log::info!("sysinfo required to forcely update");
                        }
                        if let Some(conns) = rsp.remove("disconnect") {
                            if let Ok(connections) = serde_json::from_value::<Vec<i32>>(conns) {
                                SENDER.lock().unwrap().send(Disconnect {
                                    target: target.clone(),
                                    connections,
                                }).ok();
                            }
                        }
                        if let Some(strategy) = rsp.remove("strategy") {
                            if !strategy.is_null() {
                                let Ok(mut strategy) = serde_json::from_value::<StrategyOptions>(strategy) else {
                                    continue;
                                };
                                #[cfg(all(target_os = "linux", feature = "drm"))]
                                let drm_capture_was_on = crate::platform::linux::drm_capture_enabled();
                                // Authentication and server keys are excluded by the filter.
                                filter_config_options(&mut strategy.config_options);
                                if !target.active() || !Config::apply_option_patch_if_current(
                                    target.epoch, strategy.config_options,
                                ) {
                                    continue;
                                }
                                #[cfg(all(target_os = "linux", feature = "drm"))]
                                crate::platform::linux::sync_drm_capture_to_service(drm_capture_was_on).await;
                                log::info!("strategy updated");
                            }
                        }
                        if let Some(version) = rsp.get("modified_at").and_then(Value::as_i64) {
                            if version != modified_at && target.active() {
                                LocalConfig::set_option(STRATEGY_ACK.to_owned(), target.acknowledgement(version));
                                modified_at = version;
                            }
                        }
                    }
                }
            }
        }
    }
}

fn sync_api() -> String {
    let url = crate::common::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    if url.is_empty() || crate::is_public(&url) {
        return "".to_owned();
    }
    url
}

const BLOCKED_CONFIG_OPTIONS: &[&str] = &[
    // Server endpoints and trust.
    keys::OPTION_CUSTOM_RENDEZVOUS_SERVER,
    "rendezvous-servers",
    keys::OPTION_API_SERVER,
    keys::OPTION_RELAY_SERVER,
    keys::OPTION_KEY,
    keys::OPTION_ICE_SERVERS,
    // Transport security.
    keys::OPTION_ALLOW_INSECURE_TLS_FALLBACK,
    keys::OPTION_ALLOW_WEBSOCKET,
    keys::OPTION_WEBSOCKET_PORT,
    // Authentication and credentials.
    "2fa",
    "bot",
    keys::OPTION_PRESET_ADDRESS_BOOK_PASSWORD,
    keys::OPTION_ENABLE_TRUSTED_DEVICES,
    keys::OPTION_TRUSTED_DEVICE_EXPIRATION,
    // Deployment and address book metadata.
    keys::OPTION_PRESET_ADDRESS_BOOK_NAME,
    keys::OPTION_PRESET_ADDRESS_BOOK_TAG,
    keys::OPTION_PRESET_ADDRESS_BOOK_ALIAS,
    keys::OPTION_PRESET_ADDRESS_BOOK_NOTE,
    keys::OPTION_PRESET_DEVICE_NAME,
    keys::OPTION_PRESET_DEVICE_USERNAME,
    keys::OPTION_PRESET_NOTE,
    // Recording location and service state.
    keys::OPTION_WINDOWS_SERVICE_VIDEO_SAVE_DIRECTORY,
    "stop-service",
    "reg_recovery",
];

fn filter_config_options(options: &mut HashMap<String, String>) {
    let rejected: Vec<_> = BLOCKED_CONFIG_OPTIONS
        .iter()
        .copied()
        .filter(|key| options.contains_key(*key))
        .collect();
    if !rejected.is_empty() {
        hbb_common::throttled_log!(
            crate::common::API_LOG_INTERVAL,
            warn,
            "Rejected heartbeat strategy options: {rejected:?}"
        );
    }
    options.retain(|key, _| !BLOCKED_CONFIG_OPTIONS.contains(&key.as_str()));
}

#[allow(unused)]
#[cfg(not(any(target_os = "ios")))]
pub fn is_pro() -> bool {
    PRO.lock().unwrap().clone()
}

// Fire-and-forget by design: the switch flow must not block on this POST.
// If the device clock is outside the server's accepted window, the server
// returns its current Unix time and this task re-signs and retries once.
#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn register_switch_grant(switch_uuid: String) {
    tokio::spawn(async move {
        let api_server = crate::common::get_api_server(
            Config::get_option("api-server"),
            Config::get_option("custom-rendezvous-server"),
        );
        if api_server.is_empty() || crate::is_public(&api_server) {
            return;
        }
        use hbb_common::sodiumoxide::crypto::{hash::sha256, sign};
        let switch_code = crate::encode64(sha256::hash(switch_uuid.as_bytes()).0);
        let switch_code_verifier = switch_code_verifier(&switch_code);
        let timestamp = (hbb_common::get_time() / 1000).to_string();
        let id = Config::get_id();
        let kp = Config::get_key_pair();
        let Some(sk) = sign::SecretKey::from_slice(&kp.0) else {
            log::error!("Failed to register switch grant: no device key");
            return;
        };
        let url = format!("{}/api/switch-grant", api_server);
        let mut timestamp = timestamp;
        for attempt in 0..2 {
            let signature = sign::sign_detached(
                &switch_grant_signed_msg(&id, &switch_code_verifier, &timestamp),
                &sk,
            );
            let body = json!({
                "id": &id,
                "switch_code_verifier": &switch_code_verifier,
                "timestamp": &timestamp,
                "signature": crate::encode64(signature.to_bytes()),
            })
            .to_string();
            let response = match crate::post_request(url.clone(), body, "").await {
                Ok(response) => response,
                Err(e) => {
                    log::error!("Failed to register switch grant: {}", e);
                    return;
                }
            };
            let response = match serde_json::from_str::<Value>(&response) {
                Ok(response) => response,
                Err(e) => {
                    log::error!("Failed to register switch grant: invalid response: {}", e);
                    return;
                }
            };
            match response.get("accepted").and_then(Value::as_bool) {
                Some(true) => return,
                Some(false) => {}
                None => {
                    log::error!("Failed to register switch grant: missing accepted response");
                    return;
                }
            }
            let Some(server_time) = response["server_time"].as_i64() else {
                log::error!("Failed to register switch grant: rejected by server");
                return;
            };
            if attempt == 0 {
                log::warn!("Switch grant timestamp rejected, retrying with server time");
                timestamp = server_time.to_string();
            } else {
                log::error!("Failed to register switch grant after retrying with server time");
            }
        }
    });
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn switch_code_verifier(switch_code: &str) -> String {
    use hbb_common::sodiumoxide::crypto::hash::sha256;

    let prefix = b"switch-grant-verifier\0";
    let mut msg = Vec::with_capacity(prefix.len() + switch_code.len());
    msg.extend_from_slice(prefix);
    msg.extend_from_slice(switch_code.as_bytes());
    crate::encode64(sha256::hash(&msg).0)
}

#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn switch_grant_signed_msg(id: &str, switch_code_verifier: &str, timestamp: &str) -> Vec<u8> {
    let mut msg =
        Vec::with_capacity(13 + id.len() + 1 + switch_code_verifier.len() + 1 + timestamp.len());
    msg.extend_from_slice(b"switch-grant\0");
    msg.extend_from_slice(id.as_bytes());
    msg.push(0);
    msg.extend_from_slice(switch_code_verifier.as_bytes());
    msg.push(0);
    msg.extend_from_slice(timestamp.as_bytes());
    msg
}

#[cfg(all(
    test,
    feature = "flutter",
    not(any(target_os = "android", target_os = "ios"))
))]
mod tests {
    use super::{switch_code_verifier, switch_grant_signed_msg};

    #[test]
    fn test_switch_code_verifier_is_not_raw_switch_code() {
        let switch_code = "code-abc";
        let verifier = switch_code_verifier(switch_code);
        assert_ne!(verifier, switch_code);
        assert_eq!(verifier, switch_code_verifier(switch_code));
        assert_eq!(
            verifier,
            "dMIn3uiPe77XodFB5IKi7PrKJ7l7+zVquNn0ObSaHQc="
        );
    }

    #[test]
    fn test_switch_grant_signed_msg_layout() {
        let expected: Vec<u8> = [
            &b"switch-grant\0"[..],
            b"id1",
            b"\0",
            b"c1",
            b"\0",
            b"1700000000",
        ]
        .concat();
        assert_eq!(switch_grant_signed_msg("id1", "c1", "1700000000"), expected);
    }
}

#[cfg(test)]
mod heartbeat_tests {
    use super::{
        config::OVERWRITE_SETTINGS, idle_heartbeat_due, idle_heartbeat_interval, keys, Instant,
    };

    fn sample_target() -> super::SyncTarget {
        super::SyncTarget {
            epoch: 1,
            api: "https://heartbeat.example/my-heartbeat/".into(),
            id: "123456781".into(),
            scope: "one".into(),
        }
    }

    #[test]
    fn sync_routes_preserve_hostname_and_path_prefix() {
        let target = sample_target();
        for route in ["heartbeat", "sysinfo", "sysinfo_ver"] {
            assert_eq!(target.endpoint(route), format!("https://heartbeat.example/my-heartbeat/api/{route}"));
        }
    }

    #[test]
    fn acknowledgements_belong_to_one_server_and_device() {
        let target = sample_target();
        let saved = target.acknowledgement(123);
        assert_eq!(target.version(&saved), 123);
        assert_eq!(target.version("123"), 0);
        for other in [
            super::SyncTarget { api: "https://two.example".into(), ..target.clone() },
            super::SyncTarget { scope: "two".into(), ..target.clone() },
            super::SyncTarget { id: "123456782".into(), ..target.clone() },
        ] {
            assert_eq!(other.version(&saved), 0);
        }
        assert_ne!(target, super::SyncTarget { epoch: 3, ..target.clone() });
    }

    #[tokio::test(start_paused = true)]
    async fn switching_api_bypasses_the_idle_interval() {
        let url = "https://a.example/api/heartbeat";
        let last_sent = (url.to_owned(), Instant::now());
        tokio::time::advance(super::TIME_CONN).await;
        assert!(!idle_heartbeat_due(url, Some(&last_sent)));
        assert!(idle_heartbeat_due(
            "https://b.example/api/heartbeat",
            Some(&last_sent)
        ));
    }

    #[test]
    fn configured_idle_heartbeat_interval() {
        let key = keys::OPTION_API_IDLE_HEARTBEAT_INTERVAL_SECONDS;
        let actual = ["", "invalid", "10", "60", "600"].map(|value| {
            OVERWRITE_SETTINGS
                .write()
                .unwrap()
                .insert(key.into(), value.into());
            idle_heartbeat_interval().as_secs()
        });
        OVERWRITE_SETTINGS.write().unwrap().remove(key);
        assert_eq!(actual, [15, 15, 15, 60, 300]);
    }
}

#[cfg(test)]
mod strategy_tests {
    use super::{filter_config_options, HashMap};

    #[test]
    fn strategy_cannot_replace_or_clear_server_trust_and_credentials() {
        for value in ["attacker", "Y", "N", ""] {
            let mut options = [
                "custom-rendezvous-server",
                "rendezvous-servers",
                "api-server",
                "relay-server",
                "key",
                "ice-servers",
                "allow-insecure-tls-fallback",
                "allow-websocket",
                "websocket-port",
                "2fa",
                "bot",
                "preset-address-book-password",
                "enable-trusted-devices",
                "trusted-device-expiration-days",
                "preset-address-book-name",
                "preset-address-book-tag",
                "preset-address-book-alias",
                "preset-address-book-note",
                "preset-device-name",
                "preset-device-username",
                "preset-note",
                "windows-service-video-save-directory",
                "stop-service",
                "reg_recovery",
            ]
            .into_iter()
            .map(|key| (key.to_owned(), value.to_owned()))
            .collect::<HashMap<_, _>>();
            options.insert("enable-clipboard".to_owned(), "N".to_owned());
            options.insert("allow-auto-disconnect".to_owned(), String::new());
            filter_config_options(&mut options);
            assert_eq!(
                options,
                HashMap::from([
                    ("enable-clipboard".to_owned(), "N".to_owned()),
                    ("allow-auto-disconnect".to_owned(), String::new()),
                ])
            );
        }
    }

    #[test]
    fn existing_and_unknown_policy_options_are_preserved() {
        let policy_keys = [
            // Existing server strategy options.
            "access-mode",
            "enable-keyboard",
            "enable-remote-printer",
            "enable-clipboard",
            "enable-file-transfer",
            "enable-audio",
            "enable-terminal",
            "enable-tunnel",
            "enable-remote-restart",
            "enable-record-session",
            "enable-block-input",
            "enable-privacy-mode",
            "enable-camera",
            "allow-remote-config-modification",
            "approve-mode",
            "verification-method",
            "temporary-password-length",
            "allow-numeric-one-time-password",
            "allow-hide-cm",
            "enable-lan-discovery",
            "direct-server",
            "direct-access-port",
            "whitelist",
            "id-whitelist",
            "allow-auto-disconnect",
            "auto-disconnect-timeout",
            "allow-remove-wallpaper",
            // Security policy controls.
            "allow-only-conn-window-open",
            "allow-scope-violation-close",
            "allow-scope-violation-alarm",
            // Future strategy option.
            "future-strategy-option",
        ];
        for value in ["Y", "N", ""] {
            let mut options: HashMap<_, _> = policy_keys
                .into_iter()
                .map(|key| (key.to_owned(), value.to_owned()))
                .collect();
            let expected = options.clone();
            filter_config_options(&mut options);
            assert_eq!(options, expected);
        }
    }
}
