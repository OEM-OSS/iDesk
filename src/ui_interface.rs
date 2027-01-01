use base::config::keys::{self, *};
#[cfg(any(target_os = "android", target_os = "ios"))]
use hbb_common::password_security;
use hbb_common::{
    allow_err,
    config::{self, Config, LocalConfig, PeerConfig},
    directories_next,
    log,
    tokio,
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use hbb_common::{
    sleep,
    tokio::{sync::mpsc, time},
};
use serde_derive::Serialize;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::process::Child;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use crate::common::SOFTWARE_UPDATE_URL;
#[cfg(feature = "flutter")]
use crate::hbbs_http::account;
#[cfg(not(any(target_os = "ios")))]
use crate::ipc;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub type Children = Arc<Mutex<(bool, HashMap<(String, String), Child>)>>;

#[derive(Clone, Debug, Serialize)]
pub struct UiStatus {
    pub status_num: i32,
    #[cfg(not(feature = "flutter"))]
    pub key_confirmed: bool,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    pub mouse_time: i64,
    #[cfg(not(feature = "flutter"))]
    pub id: String,
    #[cfg(feature = "flutter")]
    pub video_conn_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoginDeviceInfo {
    pub os: String,
    pub r#type: String,
    pub name: String,
}

lazy_static::lazy_static! {
    static ref UI_STATUS : Arc<Mutex<UiStatus>> = Arc::new(Mutex::new(UiStatus{
        status_num: 0,
        #[cfg(not(feature = "flutter"))]
        key_confirmed: false,
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        mouse_time: 0,
        #[cfg(not(feature = "flutter"))]
        id: "".to_owned(),
        #[cfg(feature = "flutter")]
        video_conn_count: 0,
    }));
    static ref ASYNC_JOB_STATUS : Arc<Mutex<String>> = Default::default();
    static ref TEMPORARY_PASSWD : Arc<Mutex<String>> = Arc::new(Mutex::new("".to_owned()));
    static ref IS_REMOTE_MODIFY_ENABLED_BY_CONTROL_PERMISSIONS : Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
lazy_static::lazy_static! {
    static ref OPTION_SYNCED: Arc<Mutex<bool>> = Default::default();
    static ref OPTIONS : Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(Config::get_options()));
    pub static ref SENDER : Mutex<mpsc::UnboundedSender<ipc::Data>> = Mutex::new(check_connect_status(true));
    static ref CHILDREN : Children = Default::default();
}

#[cfg(target_os = "windows")]
lazy_static::lazy_static! {
    pub static ref IS_FILE_TRANSFER_ENABLED: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
}

pub const ID_CHANGE_DISABLED: &str = "Changing the local device ID is disabled.";

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn get_id() -> String {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return Config::get_id();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return ipc::get_id();
}

#[inline]
pub fn goto_install() {
    allow_err!(crate::run_me(vec!["--install"]));
    std::process::exit(0);
}

#[inline]
pub fn install_me(_options: String, _path: String, _silent: bool, _debug: bool) {
    #[cfg(windows)]
    std::thread::spawn(move || {
        if let Err(err) = crate::platform::windows::install_me(&_options, _path, _silent, _debug) {
            log::error!("Installation failed: {err:#}");
            if !_silent
                && !err
                    .downcast_ref::<::windows::core::Error>()
                    .is_some_and(|err| {
                        err.code() == ::windows::Win32::Foundation::ERROR_CANCELLED.to_hresult()
                    })
            {
                crate::platform::windows::message_box(&format!("Installation failed:\n{err:#}!"));
            }
        }
        std::process::exit(0);
    });
}

#[inline]
pub fn update_me(_path: String) {
    goto_install();
}

#[inline]
pub fn run_without_install() {
    crate::run_me(vec!["--noinstall"]).ok();
    std::process::exit(0);
}

#[inline]
pub fn show_run_without_install() -> bool {
    let mut it = std::env::args();
    if let Some(tmp) = it.next() {
        if crate::is_setup(&tmp) {
            return it.next() == None;
        }
    }
    false
}

#[inline]
pub fn get_license() -> String {
    #[cfg(windows)]
    if let Ok(lic) = crate::platform::windows::get_license_from_exe_name() {
        #[cfg(feature = "flutter")]
        return format!("Key: {}\nHost: {}\nAPI: {}", lic.key, lic.host, lic.api);
        // default license format is html formed (sciter)
        #[cfg(not(feature = "flutter"))]
        return format!(
            "<br /> Key: {} <br /> Host: {} API: {}",
            lic.key, lic.host, lic.api
        );
    }
    Default::default()
}

#[inline]
pub fn refresh_options() {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        *OPTIONS.lock().unwrap() = Config::get_options();
    }
    // --config and --option can exit immediately after this call.
    reconcile_account_inner(true);
}

#[inline]
pub fn get_option<T: AsRef<str>>(key: T) -> String {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        // IPC updates Config directly in the standalone service.
        if crate::is_server() {
            return Config::get_option(key.as_ref());
        }
        let map = OPTIONS.lock().unwrap();
        if let Some(v) = map.get(key.as_ref()) {
            v.to_owned()
        } else {
            "".to_owned()
        }
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Config::get_option(key.as_ref())
    }
}

#[inline]
pub fn use_texture_render() -> bool {
    #[cfg(target_os = "android")]
    return false;
    #[cfg(target_os = "ios")]
    return false;

    #[cfg(target_os = "macos")]
    return cfg!(feature = "flutter")
        && LocalConfig::get_option(keys::OPTION_TEXTURE_RENDER) == "Y";

    #[cfg(target_os = "linux")]
    return cfg!(feature = "flutter")
        && LocalConfig::get_option(keys::OPTION_TEXTURE_RENDER) != "N";

    #[cfg(target_os = "windows")]
    {
        if !cfg!(feature = "flutter") {
            return false;
        }
        // https://learn.microsoft.com/en-us/windows/win32/sysinfo/targeting-your-application-at-windows-8-1
        #[cfg(debug_assertions)]
        let default_texture = true;
        #[cfg(not(debug_assertions))]
        let default_texture = crate::platform::is_win_10_or_greater();
        if default_texture {
            LocalConfig::get_option(keys::OPTION_TEXTURE_RENDER) != "N"
        } else {
            return LocalConfig::get_option(keys::OPTION_TEXTURE_RENDER) == "Y";
        }
    }
}

#[inline]
pub fn is_option_fixed(key: &str) -> bool {
    config::OVERWRITE_DISPLAY_SETTINGS
        .read()
        .unwrap()
        .contains_key(key)
        || config::OVERWRITE_LOCAL_SETTINGS
            .read()
            .unwrap()
            .contains_key(key)
        || config::OVERWRITE_SETTINGS.read().unwrap().contains_key(key)
}

#[inline]
pub fn get_local_option(key: String) -> String {
    crate::get_local_option(&key)
}

#[inline]
#[cfg(feature = "flutter")]
pub fn get_hard_option(key: String) -> String {
    config::HARD_SETTINGS
        .read()
        .unwrap()
        .get(&key)
        .cloned()
        .unwrap_or_default()
}

#[inline]
pub fn get_builtin_option(key: &str) -> String {
    crate::get_builtin_option(key)
}

// Legacy logins and profile updates have three fields. Flutter also binds the
// peer context. Optional device credentials are consumed here, never in user_info.
struct AccountUpdate(
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<u64>,
);

impl<'de> serde::Deserialize<'de> for AccountUpdate {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error as _, IgnoredAny, SeqAccess, Visitor};

        struct UpdateVisitor;

        impl<'de> Visitor<'de> for UpdateVisitor {
            type Value = AccountUpdate;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an account update with 3, 4 or 6 fields")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<AccountUpdate, A::Error> {
                let missing = || A::Error::custom("missing account field");
                let scope = seq.next_element::<String>()?.ok_or_else(missing)?;
                let token = seq.next_element::<String>()?.ok_or_else(missing)?;
                let user = seq.next_element::<String>()?.ok_or_else(missing)?;
                let Some(context) = seq.next_element::<Option<String>>()? else {
                    return Ok(AccountUpdate(scope, token, user, None, None, None));
                };
                // The two credential slots must arrive together, even when null.
                let Some(ticket) = seq.next_element::<Option<String>>()? else {
                    return Ok(AccountUpdate(scope, token, user, context, None, None));
                };
                let expiry = seq.next_element::<Option<u64>>()?.ok_or_else(missing)?;
                if seq.next_element::<IgnoredAny>()?.is_some() {
                    return Err(A::Error::custom("extra account field"));
                }
                Ok(AccountUpdate(scope, token, user, context, ticket, expiry))
            }
        }

        deserializer
            .deserialize_seq(UpdateVisitor)
            .map_err(|_| D::Error::custom("invalid account update"))
    }
}

#[inline]
pub fn set_local_option(key: String, value: String) {
    match key.as_str() {
        "account-session" | "account-profile" => {
            let before = Config::peer_epoch();
            let Ok(AccountUpdate(scope, token, user, context, ticket, expiry)) =
                serde_json::from_str(&value) else { return };
            let scope = match context {
                Some(context) if checked_peer_scope(&context).is_some() => scope,
                Some(_) => return,
                None if key == "account-profile" => scope,
                None => {
                    let Some(issuer) = legacy_login_issuer(&scope, Config::server_epoch(), before)
                        else { return };
                    issuer
                }
            };
            if scope == account_scope() {
                if key == "account-profile" {
                    LocalConfig::update_account_user(&scope, &token, user);
                } else {
                    let target = ticket.as_ref().and_then(|_| login_target(before));
                    #[cfg(feature = "flutter")]
                    crate::hbbs_http::account::OidcSession::auth_cancel();
                    LocalConfig::save_account_at(scope.clone(), token.clone(), user, before);
                    if let (Some(target), Some(ticket)) = (target, ticket) {
                        if !token.is_empty() && LocalConfig::account_option(&scope, "access_token") == token {
                            target.save(ticket, expiry);
                        }
                    }
                }
            }
            notify_login_change(before);
            return;
        }
        "account-logout" | "access_token" => {
            let before = Config::peer_epoch();
            let result = if key == "account-logout" {
                LocalConfig::sign_out(&value)
            } else if value.is_empty() {
                LocalConfig::clear_other_account("")
            } else {
                Ok(None)
            };
            let removed = match result {
                Ok(value) => value,
                Err(_) => {
                    // The existing bridge is void. Both UIs confirm removal by
                    // re-reading the token before discarding signed-in state.
                    log::error!("Local logout could not be persisted");
                    return;
                }
            };
            if let Some((issuer, token)) = removed {
                #[cfg(feature = "flutter")]
                crate::hbbs_http::account::OidcSession::auth_cancel();
                notify_login_change(before);
                if key == "account-logout" {
                    revoke_login(issuer, token, false);
                }
            }
            return;
        }
        "account-scope" | "account-login-scope" | "account-server" | "user_info" => return,
        _ => {}
    }
    #[cfg(windows)]
    if key == keys::OPTION_ALLOW_UNICODE_INPUT {
        crate::keyboard::client::set_unicode_input_enabled(value == "Y");
    }
    LocalConfig::set_option(key.clone(), value);
}

/// Resolve relative avatar path (e.g. "/avatar/xxx") to absolute URL
/// by prepending the API server address.
pub fn resolve_avatar_url(avatar: String) -> String {
    let avatar = avatar.trim().to_owned();
    if avatar.starts_with('/') {
        let api_server = get_api_server();
        if !api_server.is_empty() {
            return format!("{}{}", api_server.trim_end_matches('/'), avatar);
        }
    }
    avatar
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn get_local_flutter_option(key: String) -> String {
    LocalConfig::get_flutter_option(&key)
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn set_local_flutter_option(key: String, value: String) {
    LocalConfig::set_flutter_option(key, value);
}

#[cfg(feature = "flutter")]
#[inline]
pub fn get_kb_layout_type() -> String {
    LocalConfig::get_kb_layout_type()
}

#[cfg(feature = "flutter")]
#[inline]
pub fn set_kb_layout_type(kb_layout_type: String) {
    LocalConfig::set_kb_layout_type(kb_layout_type);
}

#[inline]
pub fn peer_has_password(id: String) -> bool {
    !PeerConfig::load(&id).password.is_empty()
}

#[inline]
pub fn forget_password(id: String) {
    allow_err!(PeerConfig::forget_password_in(&id, &config::PeerScope::current()));
}

#[inline]
pub fn get_peer_option(id: String, name: String) -> String {
    let c = PeerConfig::load(&id);
    c.options.get(&name).unwrap_or(&"".to_owned()).to_owned()
}

#[inline]
#[cfg(feature = "flutter")]
pub fn get_peer_flutter_option(id: String, name: String) -> String {
    let c = PeerConfig::load(&id);
    c.ui_flutter.get(&name).unwrap_or(&"".to_owned()).to_owned()
}

#[inline]
#[cfg(feature = "flutter")]
pub fn set_peer_flutter_option(id: String, name: String, value: String) {
    let mut c = PeerConfig::load(&id);
    if value.is_empty() {
        c.ui_flutter.remove(&name);
    } else {
        c.ui_flutter.insert(name, value);
    }
    c.store(&id);
}

#[inline]
pub fn set_peer_option(id: String, name: String, value: String) {
    allow_err!(PeerConfig::set_options_in(
        &id,
        &config::PeerScope::current(),
        &[(&name, &value)],
    ));
}

#[inline]
pub fn get_options() -> String {
    let options = {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            OPTIONS.lock().unwrap()
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            Config::get_options()
        }
    };
    let mut m = serde_json::Map::new();
    for (k, v) in options.iter() {
        m.insert(k.into(), v.to_owned().into());
    }
    serde_json::to_string(&m).unwrap_or_default()
}

#[inline]
pub fn test_if_valid_server(host: String, test_with_proxy: bool) -> String {
    hbb_common::socket_client::test_if_valid_server(&host, test_with_proxy)
}

#[inline]
#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn get_sound_inputs() -> Vec<String> {
    let mut a = Vec::new();
    #[cfg(not(target_os = "linux"))]
    {
        fn get_sound_inputs_() -> Vec<String> {
            let mut out = Vec::new();
            use cpal::traits::{DeviceTrait, HostTrait};
            // Do not use `cpal::host_from_id(cpal::HostId::ScreenCaptureKit)` for feature = "screencapturekit"
            // Because we explicitly handle the "System Sound" device.
            let host = cpal::default_host();
            if let Ok(devices) = host.devices() {
                for device in devices {
                    if device.default_input_config().is_err() {
                        continue;
                    }
                    if let Ok(name) = device.name() {
                        out.push(name);
                    }
                }
            }
            out
        }

        let inputs = Arc::new(Mutex::new(Vec::new()));
        let cloned = inputs.clone();
        // can not call below in UI thread, because conflict with sciter sound com initialization
        std::thread::spawn(move || *cloned.lock().unwrap() = get_sound_inputs_())
            .join()
            .ok();
        for name in inputs.lock().unwrap().drain(..) {
            a.push(name);
        }
    }
    #[cfg(target_os = "linux")]
    {
        let inputs: Vec<String> = crate::platform::linux::get_pa_sources()
            .drain(..)
            .map(|x| x.1)
            .collect();

        for name in inputs {
            a.push(name);
        }
    }
    a
}

#[inline]
pub fn set_options(m: HashMap<String, String>) {
    hbb_common::allow_err!(try_set_options(m));
}

pub fn try_set_options(m: HashMap<String, String>) -> hbb_common::ResultType<()> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        // Server changes must come through a dedicated server setter. A
        // difference in a bulk preferences snapshot can mean it is stale.
        ipc::set_options(m.clone())?;
        *OPTIONS.lock().unwrap() = m;
        if option_synced() {
            reconcile_account();
        }
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let epoch = Config::server_epoch();
        crate::trusted_devices::config::set_options(m)?;
        if epoch != Config::server_epoch() {
            reconcile_account();
            #[cfg(target_os = "android")]
            crate::rendezvous_mediator::RendezvousMediator::restart();
            crate::common::test_rendezvous_server();
        }
    }
    Ok(())
}

pub fn set_auth_option(key: String, value: String) -> hbb_common::ResultType<()> {
    if key == keys::OPTION_TRUSTED_DEVICE_EXPIRATION
        && !matches!(value.as_str(), "" | "1" | "7" | "30" | "90" | "0")
    {
        hbb_common::bail!("Invalid trusted-device expiration period");
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let mut options = ipc::get_server_options()?;
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let mut options = Config::get_options();
    if value.is_empty() {
        options.remove(&key);
    } else {
        options.insert(key, value);
    }
    try_set_options(options)
}

#[inline]
pub fn set_option(key: String, value: String) {
    hbb_common::allow_err!(try_set_option(key, value));
}

pub fn try_set_option(key: String, value: String) -> hbb_common::ResultType<()> {
    if key == "2fa"
        || key == keys::OPTION_ENABLE_TRUSTED_DEVICES
        || key == keys::OPTION_TRUSTED_DEVICE_EXPIRATION
    {
        return set_auth_option(key, value);
    }
    if &key == "stop-service" {
        #[cfg(target_os = "macos")]
        {
            let is_stop = value == "Y";
            if is_stop && crate::platform::uninstall_service(true, false) {
                return Ok(());
            }
        }
        #[cfg(any(target_os = "windows", target_os = "linux"))]
        {
            if crate::platform::is_installed() {
                if value == "Y" {
                    if crate::platform::uninstall_service(true, false) {
                        return Ok(());
                    }
                } else {
                    if crate::platform::install_service() {
                        return Ok(());
                    }
                }
                return Ok(());
            }
        }
    } else if &key == "audio-input" {
        #[cfg(not(target_os = "ios"))]
        crate::audio_service::restart();
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        ipc::try_set_option(&key, &value)?;
        refresh_options();
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _nat = crate::CheckTestNatType::new();
        Config::set_option(key, value);
        reconcile_account();
    }
    Ok(())
}

#[inline]
pub fn install_path() -> String {
    #[cfg(windows)]
    return crate::platform::windows::get_install_info().1;
    #[cfg(not(windows))]
    return "".to_owned();
}

#[inline]
pub fn install_options() -> String {
    #[cfg(windows)]
    return crate::platform::windows::get_install_options();
    #[cfg(not(windows))]
    return "{}".to_owned();
}

#[inline]
pub fn get_socks() -> Vec<String> {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let s = ipc::get_socks();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let s = Config::get_socks();
    match s {
        None => Vec::new(),
        Some(s) => {
            let mut v = Vec::new();
            v.push(s.proxy);
            v.push(s.username);
            v.push(s.password);
            v
        }
    }
}

#[inline]
pub fn set_socks(proxy: String, username: String, password: String) {
    let socks = config::Socks5Server {
        proxy,
        username,
        password,
    };
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    ipc::set_socks(socks).ok();
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _nat = crate::CheckTestNatType::new();
        if socks.proxy.is_empty() {
            Config::set_socks(None);
        } else {
            Config::set_socks(Some(socks));
        }
        log::info!("socks updated");
    }
    #[cfg(target_os = "android")]
    {
        crate::RendezvousMediator::restart();
    }
}

#[inline]
#[cfg(feature = "flutter")]
pub fn get_proxy_status() -> bool {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return ipc::get_proxy_status();

    // Currently, only the desktop version has proxy settings.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return false;
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[inline]
pub fn is_installed() -> bool {
    crate::platform::is_installed()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[inline]
pub fn is_installed() -> bool {
    false
}

#[inline]
pub fn is_share_rdp() -> bool {
    #[cfg(windows)]
    return crate::platform::windows::is_share_rdp();
    #[cfg(not(windows))]
    return false;
}

#[inline]
pub fn set_share_rdp(_enable: bool) {
    #[cfg(windows)]
    crate::platform::windows::set_share_rdp(_enable);
}

// Quick packages can have identical version names. Use the build date only
// to break ties. An older release repacked today is still an older release.
#[cfg(any(windows, test))]
fn compare_install_builds(
    installed: (&str, &str),
    package: (&str, &str),
) -> Option<std::cmp::Ordering> {
    fn version(value: &str) -> Option<[u32; 4]> {
        // The EXE installer writes the optional "-N" patch as ".N".
        let mut parts = value.split(['.', '-']);
        let result = [
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next().unwrap_or("0").parse().ok()?,
        ];
        parts.next().is_none().then_some(result)
    }

    let order = version(installed.0)?.cmp(&version(package.0)?);
    if !order.is_eq() {
        return Some(order);
    }
    let date = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").ok();
    Some(date(installed.1)?.cmp(&date(package.1)?))
}

/// Installed EXE relative to this build. An unknown version is not an upgrade signal.
#[cfg(windows)]
pub(crate) fn installed_build_order() -> Option<std::cmp::Ordering> {
    use crate::platform::windows::get_reg;
    compare_install_builds(
        (&get_reg("DisplayVersion"), &get_reg("BuildDate")),
        (crate::VERSION, crate::BUILD_DATE),
    )
}

#[inline]
pub fn is_installed_lower_version() -> bool {
    #[cfg(not(windows))]
    return false;
    #[cfg(windows)]
    {
        // Both the home card and portable launch open the EXE installer only.
        matches!(crate::platform::windows::is_msi_installed(), Ok(false))
            && installed_build_order() == Some(std::cmp::Ordering::Less)
    }
}

#[test]
fn exe_upgrade_requires_a_newer_release_or_build() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let old = ("1.5.5", "2026-12-22 12:00");
    let new = ("1.5.5", "2026-12-22 12:01");
    assert_eq!(compare_install_builds(old, new), Some(Less));
    assert_eq!(compare_install_builds(new, old), Some(Greater));
    assert_eq!(compare_install_builds(new, new), Some(Equal));
    assert_eq!(compare_install_builds(("1.5.10", old.1), new), Some(Greater));
    assert_eq!(compare_install_builds(new, ("1.5.6", old.1)), Some(Less));
    assert_eq!(
        compare_install_builds(("1.5.5.1", new.1), ("1.5.5-1", new.1)),
        Some(Equal)
    );
    assert_eq!(compare_install_builds(("", ""), new), None);
    assert_eq!(compare_install_builds(("1.5.5", ""), new), None);
    assert_eq!(compare_install_builds(("1.5.5", "invalid"), new), None);
}

#[inline]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn get_mouse_time() -> f64 {
    UI_STATUS.lock().unwrap().mouse_time as f64
}

#[inline]
pub fn check_mouse_time() {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let sender = SENDER.lock().unwrap();
        allow_err!(sender.send(ipc::Data::MouseMoveTime(0)));
    }
}

#[inline]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn get_connect_status() -> UiStatus {
    UI_STATUS.lock().unwrap().clone()
}

#[inline]
pub fn temporary_password() -> String {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return password_security::temporary_password();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return TEMPORARY_PASSWD.lock().unwrap().clone();
}

#[inline]
pub fn update_temporary_password() {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    password_security::update_temporary_password();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    allow_err!(ipc::update_temporary_password());
}

#[inline]
pub fn is_permanent_password_set() -> bool {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return Config::has_permanent_password();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let daemon_is_set = ipc::is_permanent_password_set();
        // `daemon_is_set` is authoritative for the return value. Local storage is only used to
        // decide whether we should attempt a sync to clear stale user-side state.
        let local_storage_is_empty = if daemon_is_set {
            true
        } else {
            let (storage, _) = Config::get_local_permanent_password_storage_and_salt();
            storage.is_empty()
        };
        if daemon_is_set || !local_storage_is_empty {
            allow_err!(ipc::sync_permanent_password_storage_from_daemon());
        }
        daemon_is_set
    }
}

#[inline]
pub fn is_local_permanent_password_set() -> bool {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return Config::has_local_permanent_password();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        allow_err!(ipc::sync_permanent_password_storage_from_daemon());
        Config::has_local_permanent_password()
    }
}

pub fn set_permanent_password_with_result(password: String) -> bool {
    if config::Config::is_disable_change_permanent_password() {
        return false;
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        return match crate::trusted_devices::config::set_password(&password) {
            Ok(updated) => updated,
            Err(error) => {
                log::error!("Password change rejected: {error}");
                false
            }
        };
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        match crate::ipc::set_permanent_password_with_ack(password) {
            Ok(ok) => ok,
            Err(err) => {
                log::warn!("Failed to set permanent password via IPC: {err}");
                false
            }
        }
    }
}

#[inline]
pub fn get_peer(id: String) -> PeerConfig {
    PeerConfig::load(&id)
}

#[inline]
pub fn get_fav() -> Vec<String> {
    peer_snapshot()
        .map(|(_, scope)| LocalConfig::get_fav(scope.as_str()))
        .unwrap_or_default()
}

#[inline]
pub fn store_fav(fav: Vec<String>, context: &str) -> bool {
    // Use the validated context throughout the write, even if a switch
    // races the local file update. The epoch is not part of the disk key.
    checked_peer_scope(context).is_some_and(|scope| LocalConfig::set_fav(scope.as_str(), fav))
}

#[inline]
pub fn is_process_trusted(_prompt: bool) -> bool {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::is_process_trusted(_prompt);
    #[cfg(not(target_os = "macos"))]
    return true;
}

#[inline]
pub fn is_can_screen_recording(_prompt: bool) -> bool {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::is_can_screen_recording(_prompt);
    #[cfg(not(target_os = "macos"))]
    return true;
}

#[inline]
pub fn is_installed_daemon(_prompt: bool) -> bool {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::is_installed_daemon(_prompt);
    #[cfg(target_os = "windows")]
    return crate::platform::windows::is_installed_daemon();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    return true;
}

#[inline]
#[cfg(feature = "flutter")]
pub fn is_can_input_monitoring(_prompt: bool) -> bool {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::is_can_input_monitoring(_prompt);
    #[cfg(not(target_os = "macos"))]
    return true;
}

#[inline]
pub fn get_error() -> String {
    #[cfg(target_os = "linux")]
    {
        let dtype = crate::platform::linux::get_display_server();
        if crate::platform::linux::DISPLAY_SERVER_WAYLAND == dtype {
            return crate::server::wayland::common_get_error();
        }
        if dtype != crate::platform::linux::DISPLAY_SERVER_X11 {
            return format!(
                "{} {}, {}",
                crate::client::translate("Unsupported display server".to_owned()),
                dtype,
                crate::client::translate("x11 expected".to_owned()),
            );
        }
    }
    return "".to_owned();
}

#[inline]
pub fn is_login_wayland() -> bool {
    #[cfg(target_os = "linux")]
    return crate::platform::linux::is_login_wayland();
    #[cfg(not(target_os = "linux"))]
    return false;
}

#[inline]
pub fn current_is_wayland() -> bool {
    #[cfg(target_os = "linux")]
    return crate::platform::linux::current_is_wayland();
    #[cfg(not(target_os = "linux"))]
    return false;
}

#[inline]
pub fn get_new_version() -> String {
    SOFTWARE_UPDATE_URL
        .lock()
        .unwrap()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_owned()
}

#[inline]
pub fn get_version() -> String {
    crate::VERSION.to_owned()
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn get_app_name() -> String {
    crate::get_app_name()
}

#[cfg(windows)]
#[inline]
pub fn create_shortcut(id: String, context: &str) -> bool {
    let Some(scope) = checked_peer_scope(context) else {
        return false;
    };
    crate::platform::windows::create_shortcut(&id, scope.as_str()).is_ok()
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn discover() {
    std::thread::spawn(move || {
        allow_err!(crate::lan::discover());
    });
}

#[cfg(feature = "flutter")]
pub(crate) fn peer_to_map(
    id: String,
    p: PeerConfig,
    owner: Option<&crate::client::AuditOwner>,
) -> HashMap<&'static str, String> {
    use hbb_common::sodiumoxide::base64;
    let sync_password = owner.is_some_and(|owner| owner.can_sync_password(&id, &p));
    let mut peer = HashMap::<&str, String>::from_iter([
        ("id", id),
        ("username", p.info.username.clone()),
        ("hostname", p.info.hostname.clone()),
        ("platform", p.info.platform.clone()),
        (
            "alias",
            p.options.get("alias").unwrap_or(&"".to_owned()).to_owned(),
        ),
    ]);
    if sync_password {
        peer.insert("hash", base64::encode(p.password, base64::Variant::Original));
        peer.insert("password_sync_tag", p.password_sync_tag);
    }
    peer
}

#[cfg(feature = "flutter")]
pub fn peer_exists(id: &str) -> bool {
    PeerConfig::exists(id)
}

#[inline]
pub fn get_lan_peers() -> Vec<HashMap<&'static str, String>> {
    config::LanPeers::load()
        .peers
        .iter()
        .map(|peer| {
            HashMap::<&str, String>::from_iter([
                ("id", peer.id.clone()),
                ("username", peer.username.clone()),
                ("hostname", peer.hostname.clone()),
                ("platform", peer.platform.clone()),
            ])
        })
        .collect()
}

#[inline]
pub fn remove_discovered(id: String) {
    let mut peers = config::LanPeers::load().peers;
    peers.retain(|x| x.id != id);
    config::LanPeers::store(&peers);
}

#[inline]
pub fn get_uuid() -> String {
    crate::encode64(hbb_common::get_uuid())
}

// Older Flutter frontends may still call this ABI and poll the job result.
// Fail immediately without touching the identity or the rendezvous server.
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
pub fn change_id(_id: String) {
    *ASYNC_JOB_STATUS.lock().unwrap() = ID_CHANGE_DISABLED.to_owned();
}

#[inline]
#[cfg(not(feature = "flutter"))]
pub fn post_request(url: String, body: String, header: String) {
    *ASYNC_JOB_STATUS.lock().unwrap() = " ".to_owned();
    std::thread::spawn(move || {
        *ASYNC_JOB_STATUS.lock().unwrap() = match crate::post_request_sync(url, body, &header) {
            Err(err) => err.to_string(),
            Ok(text) => text,
        };
    });
}

#[inline]
pub fn get_async_job_status() -> String {
    ASYNC_JOB_STATUS.lock().unwrap().clone()
}

#[inline]
pub fn get_langs() -> String {
    use serde_json::json;
    let hide_cjk = crate::lang::cjk_ui_unavailable();
    let mut x: Vec<(&str, String)> = crate::lang::LANGS
        .iter()
        .filter(|a| !hide_cjk || !crate::lang::is_cjk_lang(a.0))
        .map(|a| (a.0, format!("{} ({})", a.1, a.0)))
        .collect();
    x.sort_by(|a, b| a.0.cmp(b.0));
    json!(x).to_string()
}

// Preserve relative paths for existing configurations and only remove accidental
// surrounding whitespace. Config values are not shell-expanded (for example, `~`).
fn trim_video_save_directory(value: &str) -> Option<&str> {
    let value = value.trim();
    if !value.is_empty() {
        Some(value)
    } else {
        None
    }
}

// A Windows service typically runs with System32 as its working directory, so
// require an absolute path to avoid resolving recordings there unexpectedly.
#[cfg(any(windows, test))]
fn validate_windows_service_video_save_directory(value: &str) -> Option<&str> {
    let value = trim_video_save_directory(value)?;
    if std::path::Path::new(value).is_absolute() {
        Some(value)
    } else {
        None
    }
}

#[inline]
pub fn video_save_directory(root: bool) -> String {
    let appname = crate::get_app_name();
    // ui process can show it correctly Once vidoe process created it.
    let try_create = |path: &std::path::Path| {
        if !path.exists() {
            std::fs::create_dir_all(path).ok();
        }
        if path.exists() {
            path.to_string_lossy().to_string()
        } else {
            "".to_string()
        }
    };

    if root {
        // Currently, only installed windows run as root
        #[cfg(windows)]
        {
            let dir = Config::get_option(OPTION_WINDOWS_SERVICE_VIDEO_SAVE_DIRECTORY);
            if let Some(dir) = validate_windows_service_video_save_directory(&dir) {
                return dir.to_owned();
            }
            if !dir.trim().is_empty() {
                log::warn!(
                    "Ignoring {OPTION_WINDOWS_SERVICE_VIDEO_SAVE_DIRECTORY}: path must be absolute"
                );
            }
            let drive = std::env::var("SystemDrive").unwrap_or("C:".to_owned());
            let dir =
                std::path::PathBuf::from(format!("{drive}\\ProgramData\\{appname}\\recording",));
            return dir.to_string_lossy().to_string();
        }
    }
    // Get directory from config file otherwise --server will use the old value from global var.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let dir = LocalConfig::get_option_from_file(OPTION_VIDEO_SAVE_DIRECTORY);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let dir = LocalConfig::get_option(OPTION_VIDEO_SAVE_DIRECTORY);
    if let Some(dir) = trim_video_save_directory(&dir) {
        return dir.to_owned();
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if let Ok(home) = config::APP_HOME_DIR.read() {
        let mut path = home.to_owned();
        path.push_str(format!("/{appname}/ScreenRecord").as_str());
        let dir = try_create(&std::path::Path::new(&path));
        if !dir.is_empty() {
            return dir;
        }
    }

    if let Some(user) = directories_next::UserDirs::new() {
        if let Some(video_dir) = user.video_dir() {
            let dir = try_create(&video_dir.join(&appname));
            if !dir.is_empty() {
                return dir;
            }
            if video_dir.exists() {
                return video_dir.to_string_lossy().to_string();
            }
        }
        if let Some(desktop_dir) = user.desktop_dir() {
            if desktop_dir.exists() {
                return desktop_dir.to_string_lossy().to_string();
            }
        }
        let home = user.home_dir();
        if home.exists() {
            return home.to_string_lossy().to_string();
        }
    }

    // same order as above
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Some(home) = crate::platform::get_active_user_home() {
        let name = if cfg!(target_os = "macos") {
            "Movies"
        } else {
            "Videos"
        };
        let video_dir = home.join(name);
        let dir = try_create(&video_dir.join(&appname));
        if !dir.is_empty() {
            return dir;
        }
        if video_dir.exists() {
            return video_dir.to_string_lossy().to_string();
        }
        let desktop_dir = home.join("Desktop");
        if desktop_dir.exists() {
            return desktop_dir.to_string_lossy().to_string();
        }
        if home.exists() {
            return home.to_string_lossy().to_string();
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let dir = try_create(&parent.join("videos"));
            if !dir.is_empty() {
                return dir;
            }
            // basically exist
            return parent.to_string_lossy().to_string();
        }
    }
    Default::default()
}

// Read the two endpoints from one settings snapshot. A CLI or service
// update may arrive between any two individual option reads.
pub(crate) fn account_destination() -> (String, String) {
    let endpoints = |options: &HashMap<String, String>| {
        let api = options.get(OPTION_API_SERVER).cloned().unwrap_or_default();
        let custom = options
            .get(OPTION_CUSTOM_RENDEZVOUS_SERVER)
            .cloned()
            .unwrap_or_default();
        (api, custom)
    };
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let (api, custom) = if crate::is_server() {
        endpoints(&Config::get_options())
    } else {
        endpoints(&OPTIONS.lock().unwrap())
    };
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let (api, custom) = endpoints(&Config::get_options());
    resolve_account_destination(api, custom)
}

fn resolve_account_destination(api: String, custom: String) -> (String, String) {
    let api = crate::get_api_server(api, custom.clone());
    let host = crate::get_custom_rendezvous_server(custom);
    let host = if host.is_empty() {
        config::RENDEZVOUS_SERVERS[0]
    } else {
        &host
    };
    let host = hbb_common::socket_client::check_port(host, config::RENDEZVOUS_PORT);
    (api, host.to_ascii_lowercase())
}

pub fn get_api_server() -> String {
    account_destination().0
}

fn scope_for(api: &str, id: &str) -> String {
    if api.is_empty() {
        return String::new();
    }
    serde_json::json!([api, id]).to_string()
}

// The legacy UI returns a three-field login payload. Carry the starting
// generation inside its opaque scope, keeping the persisted issuer stable.
pub(crate) fn login_scope() -> String {
    let server = Config::server_epoch();
    let peer = Config::peer_epoch();
    let issuer = account_scope();
    if issuer.is_empty() || server != Config::server_epoch() || peer != Config::peer_epoch() {
        return String::new();
    }
    serde_json::json!([server, peer, issuer]).to_string()
}

fn legacy_login_issuer(scope: &str, server: u64, peer: u64) -> Option<String> {
    let (started, original, issuer) = serde_json::from_str::<(u64, u64, String)>(scope).ok()?;
    (started == server && original == peer && !issuer.is_empty()).then_some(issuer)
}

pub(crate) fn login_target(before: u64) -> Option<crate::tickets::LoginTarget> {
    peer_snapshot()?;
    let target = crate::tickets::LoginTarget::capture(account_destination().1)?;
    (before == Config::peer_epoch()).then_some(target)
}

pub(crate) fn account_scope() -> String {
    let (api, id) = account_destination();
    scope_for(&api, &id)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
static CONFIRMED_CACHE_FAILURES: AtomicU64 = AtomicU64::new(0);

// A desktop IPC update can temporarily put the UI's account and the native
// peer store on different servers. Do not sync recents during that transition.
pub(crate) fn peer_context() -> String {
    peer_snapshot().map(|(context, _)| context).unwrap_or_default()
}

pub(crate) fn checked_peer_scope(context: &str) -> Option<config::PeerScope> {
    let (current, scope) = peer_snapshot()?;
    (context == current).then_some(scope)
}

fn peer_snapshot() -> Option<(String, config::PeerScope)> {
    let epoch = Config::peer_epoch();
    let scope = config::PeerScope::current();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if scope.as_str() != Config::peer_scope_for(&OPTIONS.lock().unwrap())
        || CONFIRMED_CACHE_FAILURES.load(Ordering::Acquire) != ipc::server_cache_failures()
    {
        return None;
    }
    if epoch != Config::peer_epoch() {
        return None;
    }
    Some((format!("{epoch}:{}", scope.as_str()), scope))
}

// The rendezvous socket is chosen by the service, which can switch
// destinations before the UI receives its next options notification.
pub(crate) fn account_token_matches(server: &str, token: &str) -> bool {
    let (api, id) = account_destination();
    !token.is_empty()
        && !api.is_empty()
        && id.eq_ignore_ascii_case(&hbb_common::socket_client::check_port(
            server,
            config::RENDEZVOUS_PORT,
        ))
        && LocalConfig::account_option(&scope_for(&api, &id), "access_token") == token
}

pub(crate) fn reconcile_account() {
    reconcile_account_inner(false);
}

// Never call this while holding a login, OIDC, IPC or local settings lock.
pub(crate) fn notify_login_change(before: u64) {
    std::env::remove_var("IS_TERMINAL_ADMIN");
    if before == Config::peer_epoch() {
        return;
    }
    #[cfg(windows)]
    crate::port_forward::rdp::retire_old_accounts();
    #[cfg(feature = "flutter")]
    {
        crate::flutter::sessions::retire_old_accounts();
        let _ = crate::flutter::push_global_event(
            crate::flutter::APP_TYPE_MAIN,
            r#"{"name":"peer_scope_changed"}"#.to_owned(),
        );
    }
}

fn reconcile_account_inner(wait_for_logout: bool) {
    let before = Config::peer_epoch();
    let removed = match LocalConfig::clear_other_account(&account_scope()) {
        Ok(value) => value,
        Err(_) => {
            log::error!("Could not remove the previous local login");
            #[cfg(feature = "flutter")]
            {
                crate::hbbs_http::account::OidcSession::auth_cancel();
                let _ = crate::flutter::push_global_event(
                    crate::flutter::APP_TYPE_MAIN,
                    r#"{"name":"account_logout_failed"}"#.to_owned(),
                );
            }
            // A mismatched issuer still cannot read the cached account.
            None
        }
    };
    #[cfg(feature = "flutter")]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NOTIFIED: AtomicU64 = AtomicU64::new(0);
        let epoch = Config::server_epoch();
        if NOTIFIED.swap(epoch, Ordering::AcqRel) != epoch && removed.is_none() {
            let _ = crate::flutter::push_global_event(
                crate::flutter::APP_TYPE_MAIN,
                r#"{"name":"peer_scope_changed"}"#.to_owned(),
            );
        }
    }
    let Some((issuer, token)) = removed else {
        return;
    };
    notify_login_change(before);
    #[cfg(feature = "flutter")]
    {
        crate::hbbs_http::account::OidcSession::auth_cancel();
        let _ = crate::flutter::push_global_event(
            crate::flutter::APP_TYPE_MAIN,
            r#"{"name":"account_invalidated"}"#.to_owned(),
        );
    }
    revoke_login(issuer, token, wait_for_logout);
}

fn revoke_login(issuer: String, token: String, wait_for_logout: bool) {
    if token.is_empty() {
        return;
    }
    let Some(url) = previous_logout_url(&issuer) else {
        return;
    };
    // The status listener runs on Tokio. Keep blocking I/O off its executor.
    if let Ok(worker) = std::thread::Builder::new().spawn(move || {
        if logout_previous_account(url, token).is_err() {
            log::warn!("Could not revoke the previous server session");
        }
    }) {
        if wait_for_logout {
            let _ = worker.join();
        }
    }
}

fn previous_logout_url(issuer: &str) -> Option<url::Url> {
    // Older, unscoped credentials cannot safely be sent to any server.
    let (api, id) = serde_json::from_str::<(String, String)>(issuer).ok()?;
    let mut url = url::Url::parse(&api).ok()?;
    if id.is_empty()
        || !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["api", "logout"]);
    Some(url)
}

fn logout_previous_account(url: url::Url, token: String) -> hbb_common::ResultType<()> {
    // Never redirect credentials or fall back to the newly selected ID
    // server's TCP proxy. Network failure cannot undo local invalidation.
    let mut builder = reqwest::blocking::Client::builder()
        .no_proxy()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(2));
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        builder = builder.use_preconfigured_tls(hbb_common::verifier::client_config(false)?);
    }
    if let Some(conf) = Config::get_socks() {
        builder = builder.proxy(crate::hbbs_http::configured_proxy(&conf)?);
    }
    let response = builder
        .build()?
        .post(url)
        .bearer_auth(token)
        .json(&serde_json::json!({
            "id": Config::get_id(),
            "uuid": crate::encode64(hbb_common::get_uuid()),
        }))
        .send()?;
    if !response.status().is_success() {
        hbb_common::bail!("Logout was not confirmed");
    }
    Ok(())
}

pub enum DeployResult {
    Ok,
    NotEnabled,
    InvalidInput,
    IdTaken(String),
    Error(String),
}

impl DeployResult {
    pub fn message(&self) -> String {
        match self {
            Self::Ok => "".to_owned(),
            Self::NotEnabled => "The server does not require explicit deployment.".to_owned(),
            Self::InvalidInput => "Invalid input.".to_owned(),
            Self::IdTaken(id) => {
                format!(
                    "Id `{}` is already used by another machine on the server.",
                    id
                )
            }
            Self::Error(err) => err.clone(),
        }
    }
}

pub fn deploy_device(token: String, new_id: Option<String>) -> DeployResult {
    if new_id.is_some() {
        return DeployResult::Error(ID_CHANGE_DISABLED.to_owned());
    }
    if Config::no_register_device() {
        return DeployResult::Error("Cannot deploy an unregistrable device!".to_owned());
    }
    let token = token.trim();
    if token.is_empty() {
        return DeployResult::Error("token is required!".to_owned());
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let local_id = Config::get_id();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let local_id = ipc::get_id();
    if local_id.is_empty() {
        return DeployResult::InvalidInput;
    }
    let uuid = crate::encode64(hbb_common::get_uuid());
    let pk = crate::encode64(Config::get_key_pair().1);
    let body = serde_json::json!({
        "id": local_id,
        "uuid": uuid,
        "pk": pk,
    });
    let header = "Authorization: Bearer ".to_owned() + token;
    let url = get_api_server() + "/api/devices/deploy";
    let text = match crate::post_request_sync(url, body.to_string(), &header) {
        Ok(text) => text,
        Err(err) => return DeployResult::Error(format!("Request failed: {}", err)),
    };
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    match parsed["result"].as_str().unwrap_or("") {
        "OK" => {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            if let Err(err) = ipc::notify_deployed() {
                log::warn!("Failed to notify deployed state: {}", err);
            }
            #[cfg(target_os = "android")]
            {
                crate::rendezvous_mediator::NEEDS_DEPLOY
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                crate::rendezvous_mediator::reset_needs_deploy_notification();
                crate::rendezvous_mediator::RendezvousMediator::restart();
            }
            DeployResult::Ok
        }
        "NOT_ENABLED" => DeployResult::NotEnabled,
        "INVALID_INPUT" => DeployResult::InvalidInput,
        "ID_TAKEN" => DeployResult::IdTaken(local_id),
        _ => {
            if text.is_empty() {
                DeployResult::Error("Unknown response.".to_owned())
            } else {
                DeployResult::Error(text)
            }
        }
    }
}

#[inline]
pub fn has_hwcodec() -> bool {
    // Has real hardware codec using gpu
    (cfg!(feature = "hwcodec") && cfg!(not(target_os = "ios"))) || cfg!(feature = "mediacodec")
}

#[inline]
pub fn has_vram() -> bool {
    cfg!(feature = "vram")
}

#[cfg(feature = "flutter")]
#[inline]
pub fn supported_hwdecodings() -> (bool, bool) {
    let decoding =
        scrap::codec::Decoder::supported_decodings(None, use_texture_render(), None, &vec![]);
    #[allow(unused_mut)]
    let (mut h264, mut h265) = (decoding.ability_h264 > 0, decoding.ability_h265 > 0);
    #[cfg(feature = "vram")]
    {
        // supported_decodings check runtime luid
        let vram = scrap::vram::VRamDecoder::possible_available_without_check();
        if vram.0 {
            h264 = true;
        }
        if vram.1 {
            h265 = true;
        }
    }
    (h264, h265)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[inline]
pub fn is_root() -> bool {
    crate::platform::is_root()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[inline]
pub fn is_root() -> bool {
    false
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn check_super_user_permission() -> bool {
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    return crate::platform::check_super_user_permission().unwrap_or(false);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    return true;
}

#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
pub fn check_zombie() {
    let mut deads = Vec::new();
    loop {
        let mut lock = CHILDREN.lock().unwrap();
        let mut n = 0;
        for (id, c) in lock.1.iter_mut() {
            if let Ok(Some(_)) = c.try_wait() {
                deads.push(id.clone());
                n += 1;
            }
        }
        for ref id in deads.drain(..) {
            lock.1.remove(id);
        }
        if n > 0 {
            lock.0 = true;
        }
        drop(lock);
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[inline]
#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
pub fn recent_sessions_updated() -> bool {
    let mut children = CHILDREN.lock().unwrap();
    if children.0 {
        children.0 = false;
        true
    } else {
        false
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios", feature = "flutter")))]
pub fn new_remote(id: String, remote_type: String, force_relay: bool) {
    let mut lock = CHILDREN.lock().unwrap();
    let mut args = vec![format!("--{}", remote_type), id.clone()];
    if force_relay {
        args.push("".to_string()); // password
        args.push("--relay".to_string());
    }
    let key = (id.clone(), remote_type.clone());
    if let Some(c) = lock.1.get_mut(&key) {
        if let Ok(Some(_)) = c.try_wait() {
            lock.1.remove(&key);
        } else {
            if remote_type == "rdp" {
                allow_err!(c.kill());
                std::thread::sleep(std::time::Duration::from_millis(30));
                c.try_wait().ok();
                lock.1.remove(&key);
            } else {
                return;
            }
        }
    }
    match crate::run_me(args) {
        Ok(child) => {
            lock.1.insert(key, child);
        }
        Err(err) => {
            log::error!("Failed to spawn remote: {}", err);
        }
    }
}

// Make sure `SENDER` is inited here.
#[inline]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn start_option_status_sync() {
    let _sender = SENDER.lock().unwrap();
}

// not call directly
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn check_connect_status(reconnect: bool) -> mpsc::UnboundedSender<ipc::Data> {
    let (tx, rx) = mpsc::unbounded_channel::<ipc::Data>();
    std::thread::spawn(move || check_connect_status_(reconnect, rx));
    tx
}

#[cfg(feature = "flutter")]
pub fn account_auth(op: String, id: String, uuid: String, remember_me: bool) {
    let server_epoch = Config::server_epoch();
    let peer_epoch = Config::peer_epoch();
    let (api, host) = account_destination();
    let scope = scope_for(&api, &host);
    account::OidcSession::account_auth(
        api, scope, op, id, uuid, remember_me, server_epoch, peer_epoch,
    );
}

#[cfg(feature = "flutter")]
pub fn account_auth_cancel() {
    account::OidcSession::auth_cancel();
}

#[cfg(feature = "flutter")]
pub fn account_auth_result() -> String {
    serde_json::to_string(&account::OidcSession::get_result()).unwrap_or_default()
}

#[cfg(feature = "flutter")]
pub fn set_user_default_option(key: String, value: String) {
    use hbb_common::config::UserDefaultConfig;
    UserDefaultConfig::load().set(key, value);
}

#[cfg(feature = "flutter")]
pub fn get_user_default_option(key: String) -> String {
    use hbb_common::config::UserDefaultConfig;
    UserDefaultConfig::load().get(&key)
}

pub fn get_fingerprint() -> String {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if Config::get_key_confirmed() {
        return crate::common::pk_to_fingerprint(Config::get_key_pair().1);
    } else {
        return "".to_owned();
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return ipc::get_fingerprint();
}

#[inline]
pub fn get_login_device_info() -> LoginDeviceInfo {
    LoginDeviceInfo {
        // std::env::consts::OS is better than whoami::platform() here.
        os: std::env::consts::OS.to_owned(),
        r#type: "client".to_owned(),
        name: crate::common::hostname(),
    }
}

#[inline]
pub fn get_login_device_info_json() -> String {
    serde_json::to_string(&get_login_device_info()).unwrap_or("{}".to_string())
}

// Return None for an obsolete reply or an unconfirmed server. A failure to
// persist unrelated preferences must not block the initial account_ready.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) fn accept_host_options(
    incoming: HashMap<String, String>,
    first: bool,
    requested_at: (u64, u64),
    retry: &mut bool,
) -> Option<bool> {
    let mut options = OPTIONS.lock().unwrap();
    let (epoch, failures) = requested_at;
    if epoch != Config::server_epoch() || failures != ipc::server_cache_failures() {
        return None;
    }
    // The UI may already match the service while this user's on-disk copy
    // still points elsewhere. Repair it and notify users of the new epoch.
    let changed = *options != incoming || ipc::changes_server(&incoming);
    if first || changed || *retry || failures != CONFIRMED_CACHE_FAILURES.load(Ordering::Acquire) {
        let saved = ipc::cache_ipc_options(incoming.clone(), epoch);
        if saved.is_err() && epoch != Config::server_epoch() {
            return None;
        }
        *retry = saved.is_err();
        if let Err(error) = saved {
            hbb_common::throttled_log!(
                std::time::Duration::from_secs(30), error,
                "Could not save host settings: {error:#}"
            );
        }
        if failures != ipc::server_cache_failures() {
            return None;
        }
    }
    *options = incoming;
    CONFIRMED_CACHE_FAILURES.store(failures, Ordering::Release);
    Some(changed)
}

// notice: avoiding create ipc connection repeatedly,
// because windows named pipe has serious memory leak issue.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
async fn check_connect_status_(reconnect: bool, rx: mpsc::UnboundedReceiver<ipc::Data>) {
    #[cfg(not(feature = "flutter"))]
    let mut key_confirmed = false;
    let mut rx = rx;
    let mut mouse_time = 0;
    #[cfg(feature = "flutter")]
    let mut video_conn_count = 0;
    #[cfg(not(feature = "flutter"))]
    let mut id = "".to_owned();
    let is_cm = crate::common::is_cm();
    let mut retry_cache = false;

    loop {
        if let Ok(mut c) = ipc::connect(1000, "").await {
            let mut timer = crate::idesk_interval(time::interval(time::Duration::from_secs(1)));
            let mut options_request = None;
            loop {
                tokio::select! {
                    res = c.next() => {
                        match res {
                            Err(err) => {
                                log::error!("ipc connection closed: {}", err);
                                if is_cm {
                                    crate::ui_cm_interface::quit_cm();
                                }
                                break;
                            }
                            #[cfg(not(any(target_os = "android", target_os = "ios")))]
                            Ok(Some(ipc::Data::MouseMoveTime(v))) => {
                                mouse_time = v;
                                UI_STATUS.lock().unwrap().mouse_time = v;
                            }
                            Ok(Some(ipc::Data::Options(Some(v)))) => {
                                let first = !option_synced();
                                let Some(sent) = options_request.take() else { continue };
                                let Some(changed) = accept_host_options(v, first, sent, &mut retry_cache)
                                    else { continue };
                                if changed || first {
                                    reconcile_account();
                                }
                                if first {
                                    *OPTION_SYNCED.lock().unwrap() = true;
                                    #[cfg(feature = "flutter")]
                                    let _ = crate::flutter::push_global_event(
                                        crate::flutter::APP_TYPE_MAIN,
                                        r#"{"name":"account_ready"}"#.to_owned(),
                                    );
                                }
                            }
                            Ok(Some(ipc::Data::Config((name, Some(value))))) => {
                                if name == "id" {
                                    #[cfg(not(feature = "flutter"))]
                                    {
                                        id = value;
                                    }
                                } else if name == "temporary-password" {
                                    *TEMPORARY_PASSWD.lock().unwrap() = value;
                                }
                            }
                            #[cfg(feature = "flutter")]
                            Ok(Some(ipc::Data::VideoConnCount(Some(n)))) => {
                                video_conn_count = n;
                            }
                            Ok(Some(ipc::Data::OnlineStatus(Some((mut x, _c))))) => {
                                if x > 0 {
                                    x = 1
                                }
                                #[cfg(not(feature = "flutter"))]
                                {
                                    key_confirmed = _c;
                                }
                                *UI_STATUS.lock().unwrap() = UiStatus {
                                    status_num: x as _,
                                    #[cfg(not(feature = "flutter"))]
                                    key_confirmed: _c,
                                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                                    mouse_time,
                                    #[cfg(not(feature = "flutter"))]
                                    id: id.clone(),
                                    #[cfg(feature = "flutter")]
                                    video_conn_count,
                                };
                            }
                            Ok(Some(ipc::Data::ControlPermissionsRemoteModify(v))) => {
                                *IS_REMOTE_MODIFY_ENABLED_BY_CONTROL_PERMISSIONS.lock().unwrap() = v;
                            }
                            #[cfg(target_os = "windows")]
                            Ok(Some(ipc::Data::FileTransferEnabledState(v))) => {
                                if let Some(enabled) = v {
                                    let mut lock = IS_FILE_TRANSFER_ENABLED.lock().unwrap();
                                    if *lock != v {
                                        clipboard::ContextSend::enable(enabled);
                                        *lock = v;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(data) = rx.recv() => {
                        allow_err!(c.send(&data).await);
                    }
                    _ = timer.tick() => {
                        c.send(&ipc::Data::OnlineStatus(None)).await.ok();
                        // Only one outstanding options request per connection.
                        if options_request.is_none() {
                            let sent = (Config::server_epoch(), ipc::server_cache_failures());
                            if c.send(&ipc::Data::Options(None)).await.is_ok() {
                                options_request = Some(sent);
                            }
                        }
                        c.send(&ipc::Data::Config(("id".to_owned(), None))).await.ok();
                        c.send(&ipc::Data::Config(("temporary-password".to_owned(), None))).await.ok();
                        #[cfg(feature = "flutter")]
                        c.send(&ipc::Data::VideoConnCount(None)).await.ok();
                        c.send(&ipc::Data::ControlPermissionsRemoteModify(None)).await.ok();
                        #[cfg(target_os = "windows")]
                        c.send(&ipc::Data::FileTransferEnabledState(None)).await.ok();
                    }
                }
            }
        }
        if !reconnect {
            OPTIONS
                .lock()
                .unwrap()
                .insert("ipc-closed".to_owned(), "Y".to_owned());
            break;
        }
        *UI_STATUS.lock().unwrap() = UiStatus {
            status_num: -1,
            #[cfg(not(feature = "flutter"))]
            key_confirmed,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            mouse_time,
            #[cfg(not(feature = "flutter"))]
            id: id.clone(),
            #[cfg(feature = "flutter")]
            video_conn_count,
        };
        sleep(1.).await;
    }
}

#[allow(dead_code)]
pub fn option_synced() -> bool {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        OPTION_SYNCED.lock().unwrap().clone()
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        true
    }
}

#[cfg(any(target_os = "android", feature = "flutter"))]
#[cfg(not(any(target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
pub(crate) async fn send_to_cm(data: &ipc::Data) {
    if let Ok(mut c) = ipc::connect(1000, "_cm").await {
        c.send(data).await.ok();
    }
}

// if it's relay id, return id processed, otherwise return original id
pub fn handle_relay_id(id: &str) -> &str {
    if id.ends_with(r"\r") || id.ends_with(r"/r") {
        &id[0..id.len() - 2]
    } else {
        id
    }
}

pub fn support_remove_wallpaper() -> bool {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    return crate::platform::WallPaperRemover::support();
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    return false;
}

pub fn has_valid_2fa() -> bool {
    let raw = get_option("2fa");
    crate::auth_2fa::get_2fa(Some(raw)).is_some()
}

pub fn generate2fa() -> String {
    crate::auth_2fa::generate2fa()
}

pub fn verify2fa(code: String) -> bool {
    let res = crate::auth_2fa::verify2fa(code);
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if res {
        // A 2FA refresh is not an authoritative server switch.
        *OPTIONS.lock().unwrap() = Config::get_options();
    }
    res
}

pub fn has_valid_bot() -> bool {
    crate::auth_2fa::TelegramBot::get().map_or(false, |bot| bot.is_some())
}

pub fn verify_bot(token: String) -> String {
    match crate::auth_2fa::get_chatid_telegram(&token) {
        Err(err) => err.to_string(),
        Ok(None) => {
            "To activate the bot, simply send a message beginning with a forward slash (\"/\") like \"/hello\" to its chat.".to_owned()
        }
        _ => "".to_owned(),
    }
}

pub fn check_hwcodec() {
    #[cfg(feature = "hwcodec")]
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        use std::sync::Once;
        static ONCE: Once = Once::new();

        ONCE.call_once(|| {
            if crate::platform::is_installed() {
                ipc::notify_server_to_check_hwcodec().ok();
                ipc::client_get_hwcodec_config_thread(3);
            } else {
                scrap::hwcodec::start_check_process();
            }
        })
    }
}

#[cfg(feature = "flutter")]
pub fn get_unlock_pin() -> String {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return String::default();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    return ipc::get_unlock_pin();
}

#[cfg(feature = "flutter")]
pub fn set_unlock_pin(pin: String) -> String {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    return String::default();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    match ipc::set_unlock_pin(pin, true) {
        Ok(_) => String::default(),
        Err(err) => err.to_string(),
    }
}

#[cfg(feature = "flutter")]
pub fn max_encrypt_len() -> usize {
    hbb_common::config::ENCRYPT_MAX_LEN
}

pub fn is_remote_modify_enabled_by_control_permissions() -> Option<bool> {
    *IS_REMOTE_MODIFY_ENABLED_BY_CONTROL_PERMISSIONS
        .lock()
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::validate_windows_service_video_save_directory;

    #[test]
    fn login_bridge_keeps_old_payloads_and_separates_tickets_from_profiles() {
        for (payload, context) in [
            (r#"["s","t","u"]"#, None),
            (r#"["s","t","u",null]"#, None),
            (r#"["s","t","u","ctx"]"#, Some("ctx")),
        ] {
            let update: super::AccountUpdate = serde_json::from_str(payload).unwrap();
            assert_eq!((update.0.as_str(), update.1.as_str(), update.2.as_str()), ("s", "t", "u"));
            assert_eq!(update.3.as_deref(), context);
            assert!(update.4.is_none() && update.5.is_none());
        }
        for (payload, context, expiry) in [
            (r#"["s","t","u",null,"credential",123]"#, None, Some(123)),
            (r#"["s","t","u","ctx","credential",123]"#, Some("ctx"), Some(123)),
            (r#"["s","t","u","ctx","credential",null]"#, Some("ctx"), None),
        ] {
            let update: super::AccountUpdate = serde_json::from_str(payload).unwrap();
            assert_eq!(update.2, "u");
            assert_eq!(update.3.as_deref(), context);
            assert_eq!(update.4.as_deref(), Some("credential"));
            assert_eq!(update.5, expiry);
        }
    }

    #[test]
    fn login_bridge_rejects_incomplete_extra_or_mistyped_fields() {
        for payload in [
            r#"{}"#,
            r#"["s","t"]"#,
            r#"["s","t","u",null,"credential"]"#,
            r#"["s","t","u",null,null]"#,
            r#"["s","t","u",null,"credential",123,null]"#,
            r#"[1,"t","u"]"#,
            r#"["s",null,"u"]"#,
            r#"["s","t",{}]"#,
            r#"["s","t","u",false]"#,
            r#"["s","t","u","ctx",123,123]"#,
            r#"["s","t","u",null,"credential",-1]"#,
            r#"["s","t","u",null,"credential","sensitive"]"#,
        ] {
            let err = serde_json::from_str::<super::AccountUpdate>(payload).err().unwrap();
            assert!(!err.to_string().contains("sensitive"));
        }
    }

    #[test]
    fn legacy_login_binds_its_original_epoch_even_after_switching_back() {
        let issuer = super::scope_for("https://api.invalid", "id.invalid");
        let start = serde_json::json!([4, 10, issuer]).to_string();
        assert_eq!(super::legacy_login_issuer(&start, 4, 10), Some(issuer.clone()));
        assert!(super::legacy_login_issuer(&start, 6, 12).is_none());
        assert!(super::legacy_login_issuer(&start, 4, 11).is_none());
        assert!(super::legacy_login_issuer(&issuer, 4, 10).is_none());
    }

    #[test]
    fn account_scope_follows_the_effective_api_and_id_server() {
        let scope = |api: &str, custom: &str| {
            let (api, id) = super::resolve_account_destination(api.into(), custom.into());
            super::scope_for(&api, &id)
        };
        let original = scope("https://api.invalid", "id.invalid");
        assert_eq!(original, scope("https://api.invalid/", "ID.INVALID:21116"));
        assert_ne!(original, scope("https://other.invalid", "id.invalid"));
        assert_ne!(original, scope("https://api.invalid", "id.invalid:31116"));
        assert_ne!(original, scope("https://api.invalid", "other.invalid"));
        assert_ne!(scope("", "first.invalid"), scope("", "second.invalid"));
        assert!(super::scope_for("", "id.invalid").is_empty());
    }

    #[test]
    fn logout_uses_only_the_saved_issuer() {
        let issuer = super::scope_for("https://old.invalid:4443/prefix/", "id.invalid");
        assert_eq!(
            super::previous_logout_url(&issuer).unwrap().as_str(),
            "https://old.invalid:4443/prefix/api/logout"
        );
        for api in ["", "file:///x", "https://u:p@old.invalid", "https://old.invalid/?x=y"] {
            assert!(super::previous_logout_url(&super::scope_for(api, "id.invalid")).is_none());
        }
        assert!(super::previous_logout_url("unscoped").is_none());
    }

    #[test]
    fn deployment_rejects_a_requested_id_before_authentication() {
        for id in ["", "1234567890", "workstation"] {
            let result = super::deploy_device(String::new(), Some(id.to_owned()));
            assert_eq!(result.message(), super::ID_CHANGE_DISABLED);
        }
    }

    #[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
    #[test]
    fn legacy_change_id_call_finishes_with_an_error() {
        super::change_id("workstation".to_owned());
        assert_eq!(super::get_async_job_status(), super::ID_CHANGE_DISABLED);
    }

    #[test]
    fn validate_service_video_save_directory() {
        let absolute = if cfg!(windows) {
            r"C:\recordings"
        } else {
            "/recordings"
        };
        let padded = format!("  {absolute}  ");

        assert_eq!(
            validate_windows_service_video_save_directory(&padded),
            Some(absolute)
        );
        assert_eq!(
            validate_windows_service_video_save_directory("recordings"),
            None
        );
        assert_eq!(
            validate_windows_service_video_save_directory(&format!("\"{absolute}\"")),
            None
        );
        assert_eq!(validate_windows_service_video_save_directory("  "), None);
    }
}
