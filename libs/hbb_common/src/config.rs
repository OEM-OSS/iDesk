use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, RwLock,
    },
    time::{Duration, Instant, SystemTime},
};

use anyhow::{anyhow, Context, Result};
use rand::Rng;
use serde as de;
use serde_derive::{Deserialize, Serialize};
use serde_json;
use sodiumoxide::base64;
use sodiumoxide::crypto::sign;

mod permanent_password;

pub use permanent_password::{
    compute_permanent_password_h1, decode_permanent_password_h1_from_storage,
    decode_preset_password_h1_from_storage, local_permanent_password_storage_is_usable_for_auth,
    preset_permanent_password_storage_is_usable_for_auth, ENCRYPT_MAX_LEN,
};
use permanent_password::{
    decode_permanent_password_h1_from_hashed_storage, decrypt_permanent_password_str_or_original,
    encode_permanent_password_encrypted_storage_from_h1, password_is_empty_or_not_hashed,
    preset_permanent_password_storage_matches_plain, DEFAULT_SALT_LEN, PASSWORD_ENC_VERSION,
};

use crate::{
    compress::{compress, decompress},
    log,
    password_security::{
        decrypt_str_or_original, decrypt_vec_or_original, encrypt_str_or_original,
        encrypt_vec_or_original, symmetric_crypt,
    },
};

pub const RENDEZVOUS_TIMEOUT: u64 = 12_000;
pub const CONNECT_TIMEOUT: u64 = 18_000;
pub const READ_TIMEOUT: u64 = 18_000;
// https://github.com/quic-go/quic-go/issues/525#issuecomment-294531351
// https://datatracker.ietf.org/doc/html/draft-hamilton-early-deployment-quic-00#section-6.10
// 15 seconds is recommended by quic, though oneSIP recommend 25 seconds,
// https://www.onsip.com/voip-resources/voip-fundamentals/what-is-nat-keepalive
pub const REG_INTERVAL: i64 = 15_000;
pub const COMPRESS_LEVEL: i32 = 3;
const SERIAL: i32 = 3;
const CONFIG_STORE_LOG_INTERVAL: Duration = Duration::from_secs(30);

#[cfg(target_os = "macos")]
lazy_static::lazy_static! {
    pub static ref ORG: RwLock<String> = RwLock::new("com.idesk".to_owned());
}

type Size = (i32, i32, i32, i32);
type KeyPair = (Vec<u8>, Vec<u8>);

lazy_static::lazy_static! {
    static ref CONFIG: RwLock<Config> = RwLock::new(Config::load());
    static ref CONFIG2: RwLock<Config2> = RwLock::new(Config2::load());
    static ref LOCAL_CONFIG: RwLock<LocalConfig> = RwLock::new(LocalConfig::load());
    static ref STATUS: RwLock<Status> = RwLock::new(Status::load());
    static ref ONLINE: Mutex<HashMap<String, i64>> = Default::default();
    pub static ref PROD_RENDEZVOUS_SERVER: RwLock<String> = RwLock::new("".to_owned());
    pub static ref EXE_RENDEZVOUS_SERVER: RwLock<String> = Default::default();
    pub static ref APP_NAME: RwLock<String> = RwLock::new("iDesk".to_owned());
    static ref KEY_PAIR: Mutex<Option<KeyPair>> = Default::default();
    static ref USER_DEFAULT_CONFIG: RwLock<(UserDefaultConfig, Instant)> = RwLock::new((UserDefaultConfig::load(), Instant::now()));
    pub static ref NEW_STORED_PEER_CONFIG: Mutex<HashSet<(String, String)>> = Default::default();
    pub static ref DEFAULT_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref OVERWRITE_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref DEFAULT_DISPLAY_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref OVERWRITE_DISPLAY_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref DEFAULT_LOCAL_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref OVERWRITE_LOCAL_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref HARD_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
    pub static ref BUILTIN_SETTINGS: RwLock<HashMap<String, String>> = Default::default();
}

#[cfg(target_os = "android")]
lazy_static::lazy_static! {
    pub static ref ANDROID_RUSTLS_PLATFORM_VERIFIER_INITIALIZED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
}

lazy_static::lazy_static! {
    pub static ref APP_DIR: RwLock<String> = Default::default();
}

#[cfg(any(target_os = "android", target_os = "ios"))]
lazy_static::lazy_static! {
    pub static ref APP_HOME_DIR: RwLock<String> = Default::default();
}

const NUM_CHARS: &[char] = &['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'];

const CHARS: &[char] = &[
    '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j', 'k',
    'm', 'n', 'p', 'q', 'r', 's', 't', 'u', 'v', 'w', 'x', 'y', 'z',
];

const fn non_empty_or<'a>(opt: Option<&'a str>, fallback: &'a str) -> &'a str {
    match opt {
        Some(s) => {
            if s.is_empty() {
                fallback
            } else {
                s
            }
        }
        None => fallback,
    }
}

pub const RENDEZVOUS_SERVERS: &[&str] =
    &[non_empty_or(option_env!("RENDEZVOUS_SERVER"), "idesk.snoss.cc")];
pub const RS_PUB_KEY: &str = non_empty_or(
    option_env!("RS_PUB_KEY"),
    "xthHY3NdLu56iEJTwhLC5BBbUJmNX+3ZO7JIftOYUMk=",
);
pub const API_SERVER: &str = non_empty_or(option_env!("API_SERVER"), "https://idesk.snoss.cc");

#[cfg(windows)]
pub static EXE_API_AND_KEY: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();

pub const RENDEZVOUS_PORT: i32 = 21116;

/// Match only this build's ID endpoint. A different port on the same host
/// may be a separate deployment with its own API and verification key.
pub fn is_bundled_rendezvous_server(server: &str) -> bool {
    let address = crate::socket_client::check_port(server, RENDEZVOUS_PORT);
    RENDEZVOUS_SERVERS.iter().any(|host| {
        !host.is_empty()
            && address.eq_ignore_ascii_case(&crate::socket_client::check_port(host, RENDEZVOUS_PORT))
    })
}

/// The same inference is used for live requests and peer storage.
pub fn default_api_for(host: &str) -> String {
    if host.is_empty() || is_bundled_rendezvous_server(host) {
        return API_SERVER.to_owned();
    }
    let api = crate::socket_client::increase_port(host, -2);
    if api != host {
        return format!("http://{api}");
    }
    let host = if crate::is_ipv6_str(host) && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("http://{}:{}", host, RENDEZVOUS_PORT - 2)
}

// These ports are for client listeners only, separate from the server ports.
pub const DIRECT_ACCESS_PORT: i32 = 21218;
pub const LAN_DISCOVERY_PORT: u16 = 21219;
pub const RELAY_PORT: i32 = 21117;
pub const WS_RENDEZVOUS_PORT: i32 = 21118;
pub const WS_RELAY_PORT: i32 = 21119;

#[inline]
pub fn is_service_ipc_postfix(postfix: &str) -> bool {
    // `_service` is a protected cross-user IPC channel used by the root service.
    //
    // On Linux Wayland, input injection is implemented via uinput in the root service process.
    // The user `--server` process must be able to connect to these uinput IPC channels, so they
    // must share the same IPC parent directory as `_service`.
    postfix == "_service" || postfix.starts_with("_uinput_")
}

// Keep Linux/macOS IPC parent directory rules in one place to avoid drift between
// `ipc_path()` and Unix `ipc_path_for_uid()`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[inline]
fn ipc_parent_dir_for_uid(uid: u32, postfix: &str) -> String {
    let app_name = APP_NAME.read().unwrap().clone();
    if is_service_ipc_postfix(postfix) {
        format!("/tmp/{app_name}-service")
    } else {
        format!("/tmp/{app_name}-{uid}")
    }
}

macro_rules! serde_field_string {
    ($default_func:ident, $de_func:ident, $default_expr:expr) => {
        fn $default_func() -> String {
            $default_expr
        }

        fn $de_func<'de, D>(deserializer: D) -> Result<String, D::Error>
        where
            D: de::Deserializer<'de>,
        {
            let s: String =
                de::Deserialize::deserialize(deserializer).unwrap_or(Self::$default_func());
            if s.is_empty() {
                return Ok(Self::$default_func());
            }
            Ok(s)
        }
    };
}

macro_rules! serde_field_bool {
    ($struct_name: ident, $field_name: literal, $func: ident, $default: literal) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
        pub struct $struct_name {
            #[serde(default = $default, rename = $field_name, deserialize_with = "deserialize_bool")]
            pub v: bool,
        }
        impl Default for $struct_name {
            fn default() -> Self {
                Self { v: Self::$func() }
            }
        }
        impl $struct_name {
            pub fn $func() -> bool {
                UserDefaultConfig::read($field_name) == "Y"
            }
        }
        impl Deref for $struct_name {
            type Target = bool;

            fn deref(&self) -> &Self::Target {
                &self.v
            }
        }
        impl DerefMut for $struct_name {
            fn deref_mut(&mut self) -> &mut Self::Target {
                &mut self.v
            }
        }
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NetworkType {
    Direct,
    ProxySocks,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Config {
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_string"
    )]
    pub id: String, // use
    #[serde(default, deserialize_with = "deserialize_string")]
    enc_id: String, // store
    #[serde(default, deserialize_with = "deserialize_string")]
    password: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    salt: String,
    #[serde(default, deserialize_with = "deserialize_keypair")]
    key_pair: KeyPair, // sk, pk
    #[serde(default, deserialize_with = "deserialize_bool")]
    key_confirmed: bool,
    #[serde(default, deserialize_with = "deserialize_hashmap_string_bool")]
    keys_confirmed: HashMap<String, bool>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize, Clone)]
pub struct Socks5Server {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub proxy: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub username: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub password: String,
}

// more variable configs
#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Config2 {
    #[serde(default, deserialize_with = "deserialize_string")]
    rendezvous_server: String,
    #[serde(default, deserialize_with = "deserialize_i32")]
    nat_type: i32,
    #[serde(default, deserialize_with = "deserialize_i32")]
    serial: i32,
    #[serde(default, deserialize_with = "deserialize_string")]
    unlock_pin: String,
    // Imported by clients that support legacy trusted-device compatibility.
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    trusted_devices: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trusted_devices_v2: Option<toml::Value>,

    #[serde(default)]
    socks: Option<Socks5Server>,

    // the other scalar value must before this
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    pub options: HashMap<String, String>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct Resolution {
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct PeerConfig {
    // Storage identity belongs to the connection, never to the contents of a TOML file.
    #[serde(skip, default = "PeerScope::unbound")]
    pub scope: PeerScope,
    #[serde(default, deserialize_with = "deserialize_vec_u8")]
    pub password: Vec<u8>,
    // A successful forget retires credential snapshots from older sessions.
    // The counter stays local to the peer's storage scope, even after removal.
    #[serde(default)]
    pub password_revision: u64,
    // Optional, non-reusable proof of which login may upload this credential.
    // Older records remain usable locally without granting sync permission.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password_sync_tag: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trusted_device_v2: String,
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size: Size,
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size_ft: Size,
    #[serde(default, deserialize_with = "deserialize_size")]
    pub size_pf: Size,
    #[serde(
        default = "PeerConfig::default_view_style",
        deserialize_with = "PeerConfig::deserialize_view_style",
        skip_serializing_if = "String::is_empty"
    )]
    pub view_style: String,
    // Image scroll style, scrolledge, scrollbar or scroll auto
    #[serde(
        default = "PeerConfig::default_scroll_style",
        deserialize_with = "PeerConfig::deserialize_scroll_style",
        skip_serializing_if = "String::is_empty"
    )]
    pub scroll_style: String,
    #[serde(
        default = "PeerConfig::default_edge_scroll_edge_thickness",
        deserialize_with = "PeerConfig::deserialize_edge_scroll_edge_thickness"
    )]
    pub edge_scroll_edge_thickness: i32,
    #[serde(
        default = "PeerConfig::default_image_quality",
        deserialize_with = "PeerConfig::deserialize_image_quality",
        skip_serializing_if = "String::is_empty"
    )]
    pub image_quality: String,
    #[serde(
        default = "PeerConfig::default_custom_image_quality",
        deserialize_with = "PeerConfig::deserialize_custom_image_quality",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub custom_image_quality: Vec<i32>,
    #[serde(flatten)]
    pub show_remote_cursor: ShowRemoteCursor,
    #[serde(flatten)]
    pub lock_after_session_end: LockAfterSessionEnd,
    #[serde(flatten)]
    pub terminal_persistent: TerminalPersistent,
    #[serde(flatten)]
    pub privacy_mode: PrivacyMode,
    #[serde(flatten)]
    pub allow_swap_key: AllowSwapKey,
    #[serde(default, deserialize_with = "deserialize_vec_i32_string_i32")]
    pub port_forwards: Vec<(i32, String, i32)>,
    #[serde(default, deserialize_with = "deserialize_i32")]
    pub direct_failures: i32,
    #[serde(flatten)]
    pub disable_audio: DisableAudio,
    #[serde(flatten)]
    pub disable_clipboard: DisableClipboard,
    #[serde(flatten)]
    pub enable_file_copy_paste: EnableFileCopyPaste,
    #[serde(flatten)]
    pub show_quality_monitor: ShowQualityMonitor,
    #[serde(flatten)]
    pub follow_remote_cursor: FollowRemoteCursor,
    #[serde(flatten)]
    pub follow_remote_window: FollowRemoteWindow,
    #[serde(
        default = "PeerConfig::default_keyboard_mode",
        deserialize_with = "PeerConfig::deserialize_keyboard_mode",
        skip_serializing_if = "String::is_empty"
    )]
    pub keyboard_mode: String,
    #[serde(flatten)]
    pub view_only: ViewOnly,
    #[serde(flatten)]
    pub show_my_cursor: ShowMyCursor,
    #[serde(flatten)]
    pub sync_init_clipboard: SyncInitClipboard,
    // Mouse wheel or touchpad scroll mode
    #[serde(
        default = "PeerConfig::default_reverse_mouse_wheel",
        deserialize_with = "PeerConfig::deserialize_reverse_mouse_wheel",
        skip_serializing_if = "String::is_empty"
    )]
    pub reverse_mouse_wheel: String,
    #[serde(
        default = "PeerConfig::default_displays_as_individual_windows",
        deserialize_with = "PeerConfig::deserialize_displays_as_individual_windows",
        skip_serializing_if = "String::is_empty"
    )]
    pub displays_as_individual_windows: String,
    #[serde(
        default = "PeerConfig::default_use_all_my_displays_for_the_remote_session",
        deserialize_with = "PeerConfig::deserialize_use_all_my_displays_for_the_remote_session",
        skip_serializing_if = "String::is_empty"
    )]
    pub use_all_my_displays_for_the_remote_session: String,
    #[serde(
        rename = "trackpad-speed",
        default = "PeerConfig::default_trackpad_speed",
        deserialize_with = "PeerConfig::deserialize_trackpad_speed"
    )]
    pub trackpad_speed: i32,

    #[serde(
        default,
        deserialize_with = "deserialize_hashmap_resolutions",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub custom_resolutions: HashMap<String, Resolution>,

    // The other scalar value must before this
    #[serde(
        default,
        deserialize_with = "deserialize_hashmap_string_string",
        skip_serializing_if = "HashMap::is_empty"
    )]
    pub options: HashMap<String, String>, // not use delete to represent default values
    // Various data for flutter ui
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    pub ui_flutter: HashMap<String, String>,
    #[serde(default)]
    pub info: PeerInfoSerde,
    #[serde(default)]
    pub transfer: TransferSerde,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            scope: PeerScope::current(),
            password: Default::default(),
            password_revision: 0,
            password_sync_tag: String::new(),
            trusted_device_v2: Default::default(),
            size: Default::default(),
            size_ft: Default::default(),
            size_pf: Default::default(),
            view_style: Self::default_view_style(),
            scroll_style: Self::default_scroll_style(),
            edge_scroll_edge_thickness: Self::default_edge_scroll_edge_thickness(),
            image_quality: Self::default_image_quality(),
            custom_image_quality: Self::default_custom_image_quality(),
            show_remote_cursor: Default::default(),
            lock_after_session_end: Default::default(),
            terminal_persistent: Default::default(),
            privacy_mode: Default::default(),
            allow_swap_key: Default::default(),
            port_forwards: Default::default(),
            direct_failures: Default::default(),
            disable_audio: Default::default(),
            disable_clipboard: Default::default(),
            enable_file_copy_paste: Default::default(),
            show_quality_monitor: Default::default(),
            follow_remote_cursor: Default::default(),
            follow_remote_window: Default::default(),
            keyboard_mode: Self::default_keyboard_mode(),
            view_only: Default::default(),
            show_my_cursor: Default::default(),
            reverse_mouse_wheel: Self::default_reverse_mouse_wheel(),
            displays_as_individual_windows: Self::default_displays_as_individual_windows(),
            use_all_my_displays_for_the_remote_session:
                Self::default_use_all_my_displays_for_the_remote_session(),
            trackpad_speed: Self::default_trackpad_speed(),
            custom_resolutions: Default::default(),
            options: Self::default_options(),
            ui_flutter: Default::default(),
            info: Default::default(),
            transfer: Default::default(),
            sync_init_clipboard: Default::default(),
        }
    }
}

#[derive(Debug, PartialEq, Default, Serialize, Deserialize, Clone)]
pub struct PeerInfoSerde {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub username: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub hostname: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub platform: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, PartialEq)]
pub struct TransferSerde {
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub write_jobs: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub read_jobs: Vec<String>,
}

#[inline]
pub fn get_online_state() -> i64 {
    *ONLINE.lock().unwrap().values().max().unwrap_or(&0)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn patch(path: PathBuf) -> PathBuf {
    if let Some(_tmp) = path.to_str() {
        #[cfg(windows)]
        return _tmp
            .replace(
                "system32\\config\\systemprofile",
                "ServiceProfiles\\LocalService",
            )
            .into();
        #[cfg(target_os = "macos")]
        return _tmp.replace("Application Support", "Preferences").into();
        #[cfg(target_os = "linux")]
        {
            if _tmp == "/root" {
                if let Ok(user) = crate::sh::run_cmds_trim_newline("whoami") {
                    if user != "root" {
                        let cmd = format!("getent passwd '{}' | awk -F':' '{{print $6}}'", user);
                        if let Ok(output) = crate::sh::run_cmds_trim_newline(&cmd) {
                            return output.into();
                        }
                        return format!("/home/{user}").into();
                    }
                }
            }
        }
    }
    path
}

impl Config2 {
    fn load() -> Config2 {
        let mut config = Config::load_::<Config2>("2");
        let mut store = false;
        if let Some(mut socks) = config.socks {
            let (password, _, store2) =
                decrypt_str_or_original(&socks.password, PASSWORD_ENC_VERSION);
            socks.password = password;
            config.socks = Some(socks);
            store |= store2;
        }
        let (unlock_pin, _, store2) =
            decrypt_str_or_original(&config.unlock_pin, PASSWORD_ENC_VERSION);
        config.unlock_pin = unlock_pin;
        store |= store2;
        if store {
            config.store();
        }
        config
    }

    pub fn file() -> PathBuf {
        Config::file_("2")
    }

    fn store(&self) {
        let stored = match try_load_path_for_store::<Self>(Self::file()) {
            Ok(stored) => stored,
            Err(err) => {
                crate::throttled_log!(
                    CONFIG_STORE_LOG_INTERVAL,
                    error,
                    "Failed to read config2; skipping save: {}",
                    err
                );
                return;
            }
        };
        Config::store_(&self.for_storage(stored), "2");
    }

    fn for_storage(&self, mut stored: Self) -> Self {
        let mut config = self.clone();
        if stored.trusted_devices_v2().is_err() {
            crate::throttled_log!(
                CONFIG_STORE_LOG_INTERVAL,
                warn,
                "Invalid trusted-device grants field; saving settings without V2 trust credentials"
            );
            stored.trusted_devices_v2 = None;
        }
        // Ordinary settings must not restore grants from a stale snapshot.
        config.trusted_devices_v2 = stored.trusted_devices_v2;
        config.trusted_devices = stored.trusted_devices;
        if let Some(mut socks) = config.socks {
            let stored_password = stored
                .socks
                .as_ref()
                .map(|socks| socks.password.as_str())
                .unwrap_or_default();
            socks.password =
                keep_encrypted_storage_if_plaintext_unchanged(&socks.password, stored_password);
            config.socks = Some(socks);
        }
        config.unlock_pin =
            keep_encrypted_storage_if_plaintext_unchanged(&config.unlock_pin, &stored.unlock_pin);
        config
    }

    // Keep the existing file intact on a short write or failed flush. Use the
    // same serializer and file permissions as normal settings writes.
    fn stage(&mut self, path: &Path) -> Result<StagedConfig> {
        let stored = try_load_path::<Self>(path.to_owned())
            .context("Could not read the existing settings")?;
        let config = self.for_storage(stored);
        let temporary = StagedConfig::write(path, &config)?;
        self.trusted_devices = config.trusted_devices;
        self.trusted_devices_v2 = config.trusted_devices_v2;
        Ok(temporary)
    }

    // Called with CONFIG2 locked. No server change is visible until the whole
    // file has been replaced, including to readers watching only the epoch.
    fn apply(&mut self, mut incoming: Self, path: &Path) -> Result<bool> {
        if *self == incoming {
            return Ok(false);
        }
        let staged = incoming.stage(path)?;
        fs::rename(&staged.0, path).context("Could not replace settings")?;
        note_server_change(&self.options, &incoming.options);
        *self = incoming;
        Ok(true)
    }

    pub fn get_trusted_devices_v2() -> crate::ResultType<String> {
        Self::get_trusted_device_stores().map(|(current, _)| current)
    }

    pub fn get_trusted_device_stores() -> crate::ResultType<(String, String)> {
        let _lock = CONFIG2.read().unwrap();
        let config: Self = try_load_path(Self::file())?;
        Ok((config.trusted_devices_v2()?.to_owned(), config.trusted_devices))
    }

    pub fn has_trusted_devices_v2() -> crate::ResultType<bool> {
        let _lock = CONFIG2.read().unwrap();
        let config: Self = try_load_path(Self::file())?;
        // Explicit revocation must also replace malformed grant fields.
        Ok(config
            .trusted_devices_v2
            .as_ref()
            .is_some_and(|value| value.as_str() != Some("")))
    }

    fn trusted_devices_v2(&self) -> crate::ResultType<&str> {
        match &self.trusted_devices_v2 {
            None => Ok(""),
            Some(toml::Value::String(value)) => Ok(value),
            Some(_) => Err(anyhow!("Invalid trusted-device grants field")),
        }
    }

    pub fn set_trusted_devices_v2(value: String) -> crate::ResultType<()> {
        Self {
            trusted_devices_v2: (!value.is_empty()).then(|| toml::Value::String(value)),
            ..Default::default()
        }
        .sync_trusted_devices()
    }

    pub fn sync_trusted_devices(&self) -> crate::ResultType<()> {
        self.trusted_devices_v2()?;
        let mut current = CONFIG2.write().unwrap();
        let mut stored: Self = try_load_path(Self::file())?;
        if stored.trusted_devices != self.trusted_devices
            || stored.trusted_devices_v2 != self.trusted_devices_v2
        {
            stored.trusted_devices.clone_from(&self.trusted_devices);
            stored
                .trusted_devices_v2
                .clone_from(&self.trusted_devices_v2);
            store_path(Self::file(), &stored)?;
        }
        current.trusted_devices = stored.trusted_devices;
        current.trusted_devices_v2 = stored.trusted_devices_v2;
        Ok(())
    }

    pub fn get_for_sync() -> crate::ResultType<Self> {
        let current = CONFIG2.read().unwrap();
        // The login-screen server can share this file with the system service.
        let stored: Self = try_load_path(Self::file())?;
        Ok(Self {
            trusted_devices: stored.trusted_devices,
            trusted_devices_v2: stored.trusted_devices_v2,
            ..current.clone()
        })
    }

    pub fn get() -> Config2 {
        return CONFIG2.read().unwrap().clone();
    }

    pub fn set(cfg: Config2) -> bool {
        Self::set_preserving_keys(cfg, &[]).unwrap_or_else(|err| {
            log::error!("Could not sync settings: {err:#}");
            false
        })
    }

    /// Replaces the configuration while keeping each preserved key's stored value or absence.
    pub fn set_preserving_keys(mut incoming: Self, preserved_keys: &[&str]) -> Result<bool> {
        let mut current = CONFIG2.write().unwrap();
        current.preserve_keys(&mut incoming.options, preserved_keys);
        current.apply(incoming, &Self::file())
    }

    fn preserve_keys(&self, options: &mut HashMap<String, String>, preserved_keys: &[&str]) {
        for &key in preserved_keys {
            if let Some(value) = self.options.get(key) {
                options.insert(key.to_owned(), value.clone());
            } else {
                options.remove(key);
            }
        }
    }
}

struct StagedConfig(PathBuf);

impl StagedConfig {
    fn write(path: &Path, config: &impl serde::Serialize) -> Result<Self> {
        // A writable directory must not bypass a read-only or locked file.
        let mut open = fs::OpenOptions::new();
        open.write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            const GENERIC_WRITE: u32 = 0x4000_0000;
            const DELETE: u32 = 0x0001_0000;
            open.access_mode(GENERIC_WRITE | DELETE);
        }
        match open.open(path) {
            Ok(file) if file.metadata()?.permissions().readonly() => {
                return Err(anyhow!("Settings are read-only"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).context("Could not open settings for writing"),
        }
        let temporary = Self(path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4())));
        store_path(temporary.0.clone(), config).context("Could not write settings")?;
        fs::OpenOptions::new()
            .write(true)
            .open(&temporary.0)?
            .sync_all()
            .context("Could not flush settings")?;
        Ok(temporary)
    }
}

impl Drop for StagedConfig {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn keep_encrypted_storage_if_plaintext_unchanged(plain: &str, stored: &str) -> String {
    let (stored_plain, encrypted, _) = decrypt_str_or_original(stored, PASSWORD_ENC_VERSION);
    if encrypted && stored_plain == plain {
        return stored.to_owned();
    }
    encrypt_str_or_original(plain, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN)
}

fn try_load_path<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
    path: PathBuf,
) -> crate::ResultType<T> {
    match confy::load_path(path) {
        Ok(config) => Ok(config),
        Err(confy::ConfyError::GeneralLoadError(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(T::default())
        }
        Err(confy::ConfyError::BadTomlData(_)) => Err(anyhow!("Invalid configuration file")),
        Err(error) => Err(error.into()),
    }
}

fn try_load_path_for_store<T: serde::Serialize + serde::de::DeserializeOwned + Default>(
    path: PathBuf,
) -> crate::ResultType<T> {
    match confy::load_path(path) {
        Ok(config) => Ok(config),
        Err(error)
            if matches!(&error, confy::ConfyError::BadTomlData(_))
                || matches!(&error, confy::ConfyError::ReadConfigurationFileError(error)
                    if error.kind() == std::io::ErrorKind::InvalidData) =>
        {
            crate::throttled_log!(
                CONFIG_STORE_LOG_INTERVAL,
                warn,
                "Invalid configuration file; saving settings without trust credentials"
            );
            Ok(T::default())
        }
        Err(confy::ConfyError::GeneralLoadError(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(T::default())
        }
        Err(error) => Err(error.into()),
    }
}

pub fn load_path<T: serde::Serialize + serde::de::DeserializeOwned + Default + std::fmt::Debug>(
    file: PathBuf,
) -> T {
    let cfg = match confy::load_path(&file) {
        Ok(config) => config,
        Err(err) => {
            if let confy::ConfyError::GeneralLoadError(err) = &err {
                if err.kind() == std::io::ErrorKind::NotFound {
                    return T::default();
                }
            }
            log::error!("Failed to load config '{}': {}", file.display(), err);
            T::default()
        }
    };
    cfg
}

#[inline]
pub fn store_path<T: serde::Serialize>(path: PathBuf, cfg: T) -> crate::ResultType<()> {
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(confy::store_path_perms(
            path,
            cfg,
            fs::Permissions::from_mode(0o600),
        )?)
    }
    #[cfg(windows)]
    {
        Ok(confy::store_path(path, cfg)?)
    }
}

pub const SERVER_OPTIONS: [&str; 5] = [
    "custom-rendezvous-server",
    "api-server",
    "key",
    "relay-server",
    "websocket-port",
];
static SERVER_EPOCH: AtomicU64 = AtomicU64::new(0);
static ACCOUNT_EPOCH: AtomicU64 = AtomicU64::new(0);

// Update while the write lock is held, so A -> B -> A also invalidates in-flight work.
fn note_server_change(old: &HashMap<String, String>, new: &HashMap<String, String>) {
    if SERVER_OPTIONS.iter().any(|&k| old.get(k) != new.get(k)) {
        SERVER_EPOCH.fetch_add(1, Ordering::AcqRel);
    }
}

impl Config {
    pub fn server_epoch() -> u64 {
        SERVER_EPOCH.load(Ordering::Acquire)
    }

    pub fn server_scope() -> String {
        Self::server_scope_for(&Self::get_options())
    }

    pub fn account_epoch() -> u64 {
        ACCOUNT_EPOCH.load(Ordering::Acquire)
    }

    pub fn peer_epoch() -> u64 {
        Self::server_epoch().wrapping_add(Self::account_epoch())
    }

    pub fn peer_scope() -> String {
        Self::peer_scope_for(&Self::get_options())
    }

    pub fn peer_scope_for(options: &HashMap<String, String>) -> String {
        let server = Self::server_scope_for(options);
        LOCAL_CONFIG.read().unwrap().profile_for(&server)
    }

    // A discovered retry host is not necessarily the configured credential issuer.
    pub fn server_scope_at(host: &str) -> Option<String> {
        let (configured, scope) = Self::server_identity_for(&Self::get_options());
        configured.eq_ignore_ascii_case(host).then_some(scope)
    }

    fn server_scope_for(options: &HashMap<String, String>) -> String {
        Self::server_identity_for(options).1
    }

    fn server_identity_for(options: &HashMap<String, String>) -> (String, String) {
        use sha2::{Digest, Sha256};
        let configured = |k: &str| options.get(k).filter(|v| !v.is_empty()).map(String::as_str);
        let exe = EXE_RENDEZVOUS_SERVER.read().unwrap();
        let prod = PROD_RENDEZVOUS_SERVER.read().unwrap();
        let custom = configured("custom-rendezvous-server");
        let host = custom
            .or_else(|| (!exe.is_empty()).then_some(exe.as_str()))
            .or_else(|| (!prod.is_empty()).then_some(prod.as_str()))
            .unwrap_or(RENDEZVOUS_SERVERS[0]);
        let mut api = configured("api-server").unwrap_or_default().to_owned();
        let mut key = configured("key").unwrap_or_default().to_owned();
        #[cfg(windows)]
        if custom.is_none() {
            if let Some((exe_api, exe_key)) = EXE_API_AND_KEY.get() {
                if api.is_empty() {
                    api.clone_from(exe_api);
                }
                if key.is_empty() {
                    key.clone_from(exe_key);
                }
            }
        }
        if api.is_empty() {
            api = default_api_for(&host.to_ascii_lowercase());
        }
        if key.is_empty() && is_bundled_rendezvous_server(host) {
            key = RS_PUB_KEY.to_owned();
        }
        let host = crate::socket_client::check_port(host, RENDEZVOUS_PORT).to_ascii_lowercase();
        let identity = serde_json::json!([host, api.trim_end_matches('/'), key]);
        (host, format!("{:x}", Sha256::digest(identity.to_string().as_bytes())))
    }

    fn load_<T: serde::Serialize + serde::de::DeserializeOwned + Default + std::fmt::Debug>(
        suffix: &str,
    ) -> T {
        let file = Self::file_(suffix);
        let cfg = load_path(file);
        if suffix.is_empty() {
            log::trace!("{:?}", cfg);
        }
        cfg
    }

    fn store_<T: serde::Serialize>(config: &T, suffix: &str) {
        let file = Self::file_(suffix);
        if let Err(err) = store_path(file, config) {
            log::error!("Failed to store {suffix} config: {err}");
        }
    }

    fn load() -> Config {
        let mut config = Config::load_::<Config>("");
        let mut store = false;
        if let Err(err) = Self::validate_or_decrypt_permanent_password_storage(&mut config) {
            log::error!("Failed to validate or decrypt permanent password storage: {err}");
        }
        let mut id_valid = false;
        let (id, encrypted, store2) = decrypt_str_or_original(&config.enc_id, PASSWORD_ENC_VERSION);
        if encrypted {
            config.id = id;
            id_valid = true;
            store |= store2;
        } else if !config.id.is_empty()
            && config.enc_id.is_empty()
            && !config.key_pair.0.is_empty()
            && !decrypt_str_or_original(&config.id, PASSWORD_ENC_VERSION).1
        {
            // Preserve an existing legacy installation but never provision a
            // fresh profile from a bare plaintext id in a config template.
            id_valid = true;
            store = true;
        }
        if !id_valid {
            log::warn!("ID is invalid, generating new one");
            config.generate_new_id();
            store = true;
        }
        if store {
            config.store();
        }
        config
    }

    fn validate_or_decrypt_permanent_password_storage(config: &mut Config) -> Result<()> {
        if config.password.is_empty() {
            return Ok(());
        }

        if config.password.starts_with(PASSWORD_ENC_VERSION) {
            let (plain, decrypted, should_store) =
                decrypt_str_or_original(&config.password, PASSWORD_ENC_VERSION);
            if decrypted {
                config.password = plain;
                return Ok(());
            }
            if !should_store {
                return Err(anyhow!("Invalid permanent password encrypted hash storage"));
            }
            return Ok(());
        }

        let (decrypted_storage, decrypted, _) =
            decrypt_permanent_password_str_or_original(&config.password);
        if decrypted {
            Self::ensure_permanent_password_hash_salt(config)?;
            if decode_permanent_password_h1_from_hashed_storage(&decrypted_storage).is_some() {
                return Ok(());
            }
            return Err(anyhow!("Invalid permanent password encrypted hash storage"));
        }

        Ok(())
    }

    fn ensure_permanent_password_hash_salt(config: &Config) -> Result<()> {
        if config.salt.is_empty() {
            return Err(anyhow!(
                "Permanent password hash storage requires a non-empty salt"
            ));
        }
        Ok(())
    }

    fn ensure_permanent_password_salt(config: &mut Config) {
        if config.salt.is_empty() {
            config.salt = Config::get_auto_password(DEFAULT_SALT_LEN);
        }
    }

    fn prepare_config_for_store(config: &mut Config) {
        match Self::validate_or_decrypt_permanent_password_storage(config) {
            Ok(_) => {}
            Err(err) => {
                // This path is for unrecoverable permanent-password storage, such as
                // hashed storage without its salt. Keep unrelated config writes working,
                // but handle future transient migration errors separately.
                log::error!(
                    "Clearing invalid permanent password storage before storing config: {err}"
                );
                config.password.clear();
                config.salt.clear();
            }
        }
    }

    fn store(&self) {
        let mut config = self.clone();
        Self::prepare_config_for_store(&mut config);
        if !config.password.is_empty()
            && decode_permanent_password_h1_from_storage(&config.password).is_none()
        {
            let stored = Config::load_::<Config>("");
            config.password =
                keep_encrypted_storage_if_plaintext_unchanged(&config.password, &stored.password);
        }
        let (stored_id, encrypted, _) =
            decrypt_str_or_original(&config.enc_id, PASSWORD_ENC_VERSION);
        if !encrypted || stored_id != config.id {
            config.enc_id =
                encrypt_str_or_original(&config.id, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        }
        config.id = "".to_owned();
        Config::store_(&config, "");
    }

    pub fn file() -> PathBuf {
        Self::file_("")
    }

    fn file_(suffix: &str) -> PathBuf {
        let name = format!("{}{}", *APP_NAME.read().unwrap(), suffix);
        Config::with_extension(Self::path(name))
    }

    pub fn is_empty(&self) -> bool {
        (self.id.is_empty() && self.enc_id.is_empty()) || self.key_pair.0.is_empty()
    }

    /// Get the user's home directory for configuration purposes.
    ///
    /// # Security Note
    /// This function uses `dirs_next::home_dir()` which reads the `$HOME` environment
    /// variable on Unix systems. This is acceptable for user-space operations (config
    /// file storage, logging) where the user may intentionally redirect their home
    /// directory.
    ///
    /// **DO NOT use this function in privileged contexts** (e.g., code executed via
    /// `gtk_sudo` or system services running as root). For privileged operations on
    /// Linux, use `get_home_dir_trusted()` -- a `getpwuid`-based lookup that
    /// bypasses the `$HOME` environment variable and queries the system password
    /// database directly. It lives with the platform code in the client tree.
    ///
    /// Using `$HOME` in privileged contexts creates a confused-deputy vulnerability
    /// where an attacker can manipulate the environment variable to inject malicious
    /// paths into privileged operations.
    pub fn get_home() -> PathBuf {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        return PathBuf::from(APP_HOME_DIR.read().unwrap().as_str());
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            if let Some(path) = dirs_next::home_dir() {
                patch(path)
            } else if let Ok(path) = std::env::current_dir() {
                path
            } else {
                std::env::temp_dir()
            }
        }
    }

    pub fn path<P: AsRef<Path>>(p: P) -> PathBuf {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            let mut path: PathBuf = APP_DIR.read().unwrap().clone().into();
            path.push(p);
            return path;
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            #[cfg(not(target_os = "macos"))]
            let org = "".to_owned();
            #[cfg(target_os = "macos")]
            let org = ORG.read().unwrap().clone();
            // /var/root for root
            if let Some(project) =
                directories_next::ProjectDirs::from("", &org, &APP_NAME.read().unwrap())
            {
                let mut path = patch(project.config_dir().to_path_buf());
                path.push(p);
                return path;
            }
            "".into()
        }
    }

    /// Get the log directory path.
    ///
    /// # Security Note
    /// On macOS, this function uses `dirs_next::home_dir()` which reads the `$HOME`
    /// environment variable. On Linux/Android, it uses `Self::get_home()`.
    /// See [`Self::get_home()`] for security considerations regarding `$HOME` usage.
    #[allow(unreachable_code)]
    pub fn log_path() -> PathBuf {
        #[cfg(target_os = "macos")]
        {
            if let Some(path) = dirs_next::home_dir().as_mut() {
                path.push(format!("Library/Logs/{}", *APP_NAME.read().unwrap()));
                return path.clone();
            }
        }
        #[cfg(target_os = "linux")]
        {
            let mut path = Self::get_home();
            path.push(format!(".local/share/logs/{}", *APP_NAME.read().unwrap()));
            std::fs::create_dir_all(&path).ok();
            return path;
        }
        #[cfg(target_os = "android")]
        {
            let mut path = Self::get_home();
            path.push(format!("{}/Logs", *APP_NAME.read().unwrap()));
            std::fs::create_dir_all(&path).ok();
            return path;
        }
        if let Some(path) = Self::path("").parent() {
            let mut path: PathBuf = path.into();
            path.push("log");
            return path;
        }
        "".into()
    }

    pub fn ipc_path(postfix: &str) -> String {
        #[cfg(windows)]
        {
            // \\ServerName\pipe\PipeName
            // where ServerName is either the name of a remote computer or a period, to specify the local computer.
            // https://docs.microsoft.com/en-us/windows/win32/ipc/pipe-names
            format!(
                "\\\\.\\pipe\\{}\\query{}",
                *APP_NAME.read().unwrap(),
                postfix
            )
        }
        #[cfg(not(windows))]
        {
            #[cfg(target_os = "android")]
            use std::os::unix::fs::PermissionsExt;
            #[cfg(target_os = "android")]
            let mut path: PathBuf =
                format!("{}/{}", *APP_DIR.read().unwrap(), *APP_NAME.read().unwrap()).into();
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            let mut path: PathBuf = {
                let uid = unsafe { libc::geteuid() as u32 };
                ipc_parent_dir_for_uid(uid, postfix).into()
            };
            #[cfg(not(any(target_os = "android", target_os = "linux", target_os = "macos")))]
            let mut path: PathBuf = format!("/tmp/{}", *APP_NAME.read().unwrap()).into();
            // Android stores IPC sockets under app-controlled directories. Create the IPC parent
            // dir and enforce the expected mode here. On other Unix platforms, `ipc_path()` is
            // intentionally side-effect free (no mkdir/chmod); callers should enforce directory and
            // socket permissions at the IPC server boundary.
            #[cfg(target_os = "android")]
            {
                fs::create_dir_all(&path).ok();
                let path_mode = if is_service_ipc_postfix(postfix) {
                    0o0711
                } else {
                    0o0700
                };
                fs::set_permissions(&path, fs::Permissions::from_mode(path_mode)).ok();
            }
            path.push(format!("ipc{postfix}"));
            path.to_str().unwrap_or("").to_owned()
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn ipc_path_for_uid(uid: u32, postfix: &str) -> String {
        let parent = ipc_parent_dir_for_uid(uid, postfix);
        format!("{parent}/ipc{postfix}")
    }

    pub fn icon_path() -> PathBuf {
        let mut path = Self::path("icons");
        if fs::create_dir_all(&path).is_err() {
            path = std::env::temp_dir();
        }
        path
    }

    #[inline]
    pub fn get_any_listen_addr(is_ipv4: bool) -> SocketAddr {
        if is_ipv4 {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
        } else {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
        }
    }

    pub fn get_rendezvous_server() -> String {
        let servers = Self::get_rendezvous_servers();
        let cached = CONFIG2.read().unwrap().rendezvous_server.clone();
        Self::select_rendezvous_server(&servers, &cached)
    }

    // Latency measurements can outlive a server change. Never reuse a
    // cached host outside the current list, including after a reset.
    fn select_rendezvous_server(servers: &[String], cached: &str) -> String {
        let mut addresses = servers
            .iter()
            .map(|s| crate::socket_client::check_port(s, RENDEZVOUS_PORT));
        let first = addresses.next().unwrap_or_default();
        if servers.len() <= 1 || cached.is_empty() {
            return first;
        }
        let cached = crate::socket_client::check_port(cached, RENDEZVOUS_PORT);
        addresses
            .find(|s| s.eq_ignore_ascii_case(&cached))
            .unwrap_or(first)
    }

    pub fn get_rendezvous_servers() -> Vec<String> {
        // An explicit ID server is the entire retry list, even when offline.
        let s = Self::get_option("custom-rendezvous-server");
        if !s.is_empty() {
            return vec![s];
        }
        let s = EXE_RENDEZVOUS_SERVER.read().unwrap().clone();
        if !s.is_empty() {
            return vec![s];
        }
        let s = PROD_RENDEZVOUS_SERVER.read().unwrap().clone();
        if !s.is_empty() {
            return vec![s];
        }
        let serial_obsolute = CONFIG2.read().unwrap().serial > SERIAL;
        if serial_obsolute {
            let ss: Vec<String> = Self::get_option("rendezvous-servers")
                .split(',')
                .filter(|x| x.contains('.'))
                .map(|x| x.to_owned())
                .collect();
            if !ss.is_empty() {
                return ss;
            }
        }
        return RENDEZVOUS_SERVERS.iter().map(|x| x.to_string()).collect();
    }

    pub fn reset_online() {
        *ONLINE.lock().unwrap() = Default::default();
    }

    pub fn update_latency(host: &str, latency: i64) {
        ONLINE.lock().unwrap().insert(host.to_owned(), latency);
        let mut host = "".to_owned();
        let mut delay = i64::MAX;
        for (tmp_host, tmp_delay) in ONLINE.lock().unwrap().iter() {
            if tmp_delay > &0 && tmp_delay < &delay {
                delay = *tmp_delay;
                host = tmp_host.to_string();
            }
        }
        if !host.is_empty() {
            let mut config = CONFIG2.write().unwrap();
            if host != config.rendezvous_server {
                log::debug!("Update rendezvous_server in config to {}", host);
                log::debug!("{:?}", *ONLINE.lock().unwrap());
                config.rendezvous_server = host;
                config.store();
            }
        }
    }

    /// Mirror the ID read from the running service, including an automatic
    /// reassignment after a collision. This is not an IPC write handler.
    pub fn sync_id_from_service(id: &str) {
        if id.is_empty() {
            return;
        }
        let mut config = CONFIG.write().unwrap();
        if id == config.id {
            return;
        }
        config.key_confirmed = false;
        config.keys_confirmed.clear();
        config.id = id.into();
        config.store();
    }

    pub fn set_nat_type(nat_type: i32) {
        let mut config = CONFIG2.write().unwrap();
        if nat_type == config.nat_type {
            return;
        }
        config.nat_type = nat_type;
        config.store();
    }

    pub fn get_nat_type() -> i32 {
        CONFIG2.read().unwrap().nat_type
    }

    pub fn set_serial(serial: i32) {
        let mut config = CONFIG2.write().unwrap();
        if serial == config.serial {
            return;
        }
        config.serial = serial;
        config.store();
    }

    pub fn get_serial() -> i32 {
        std::cmp::max(CONFIG2.read().unwrap().serial, SERIAL)
    }

    fn generate_new_id(&mut self) {
        // Device names and signed client settings never select a local ID.
        let mut rng = rand::thread_rng();
        loop {
            let next = rng.gen_range(1_000_000_000..2_000_000_000).to_string();
            if next != self.id {
                self.id = next;
                self.key_confirmed = false;
                self.keys_confirmed.clear();
                break;
            }
        }
    }

    pub fn get_auto_password(length: usize) -> String {
        Self::get_auto_password_with_chars(length, CHARS)
    }

    pub fn get_auto_numeric_password(length: usize) -> String {
        Self::get_auto_password_with_chars(length, NUM_CHARS)
    }

    fn get_auto_password_with_chars(length: usize, chars: &[char]) -> String {
        let mut rng = rand::thread_rng();
        (0..length)
            .map(|_| chars[rng.gen::<usize>() % chars.len()])
            .collect()
    }

    pub fn get_key_confirmed() -> bool {
        CONFIG.read().unwrap().key_confirmed
    }

    pub fn set_key_confirmed(v: bool) {
        let mut config = CONFIG.write().unwrap();
        if config.key_confirmed == v {
            return;
        }
        config.key_confirmed = v;
        if !v {
            config.keys_confirmed = Default::default();
        }
        config.store();
    }

    pub fn get_host_key_confirmed(host: &str) -> bool {
        matches!(CONFIG.read().unwrap().keys_confirmed.get(host), Some(true))
    }

    pub fn set_host_key_confirmed(host: &str, v: bool) {
        if Self::get_host_key_confirmed(host) == v {
            return;
        }
        let mut config = CONFIG.write().unwrap();
        config.keys_confirmed.insert(host.to_owned(), v);
        config.store();
    }

    pub fn get_key_pair() -> KeyPair {
        // lock here to make sure no gen_keypair more than once
        // no use of CONFIG directly here to ensure no recursive calling in Config::load because of password dec which calling this function
        let mut lock = KEY_PAIR.lock().unwrap();
        if let Some(p) = lock.as_ref() {
            return p.clone();
        }
        let mut config = Config::load_::<Config>("");
        if config.key_pair.0.is_empty() {
            log::info!("Generated new keypair for id: {}", config.id);
            let (pk, sk) = sign::gen_keypair();
            let key_pair = (sk.0.to_vec(), pk.0.into());
            config.key_pair = key_pair.clone();
            std::thread::spawn(|| {
                let mut config = CONFIG.write().unwrap();
                config.key_pair = key_pair;
                config.store();
            });
        }
        *lock = Some(config.key_pair.clone());
        config.key_pair
    }

    pub fn get_cached_pk() -> Option<Vec<u8>> {
        KEY_PAIR.lock().unwrap().clone().map(|k| k.1)
    }

    /// Get existing key pair without generating a new one.
    /// Returns None if no key pair exists in cache or config file.
    pub fn get_existing_key_pair() -> Option<KeyPair> {
        let mut lock = KEY_PAIR.lock().unwrap();
        if let Some(p) = lock.as_ref() {
            return Some(p.clone());
        }

        // IMPORTANT: this path is called while holding KEY_PAIR lock.
        // Config::load_ must remain a raw conf load/deserialize path and must never
        // call decrypt_* / symmetric_crypt (directly or indirectly), otherwise this
        // can re-enter key loading and deadlock.
        let config = Config::load_::<Config>("");
        if !config.key_pair.0.is_empty() {
            *lock = Some(config.key_pair.clone());
            Some(config.key_pair)
        } else {
            None
        }
    }

    pub fn no_register_device() -> bool {
        BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_REGISTER_DEVICE)
            .map(|v| v == "N")
            .unwrap_or(false)
    }

    pub fn is_disable_change_permanent_password() -> bool {
        BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_DISABLE_CHANGE_PERMANENT_PASSWORD)
            .map(|v| v == "Y")
            .unwrap_or(false)
    }

    pub fn is_disable_unlock_pin() -> bool {
        BUILTIN_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_DISABLE_UNLOCK_PIN)
            .map(|v| v == "Y")
            .unwrap_or(false)
    }

    pub fn get_id() -> String {
        let id = CONFIG.read().unwrap().id.clone();
        if !id.is_empty() {
            return id;
        }
        let mut config = CONFIG.write().unwrap();
        if config.id.is_empty() {
            config.generate_new_id();
            config.store();
        }
        config.id.clone()
    }

    pub fn get_id_or(b: String) -> String {
        let a = CONFIG.read().unwrap().id.clone();
        if a.is_empty() {
            b
        } else {
            a
        }
    }

    pub fn get_options() -> HashMap<String, String> {
        let mut res = DEFAULT_SETTINGS.read().unwrap().clone();
        res.extend(CONFIG2.read().unwrap().options.clone());
        res.extend(OVERWRITE_SETTINGS.read().unwrap().clone());
        res
    }

    #[inline]
    fn purify_options(v: &mut HashMap<String, String>) {
        v.retain(|k, v| is_option_can_save(&OVERWRITE_SETTINGS, k, &DEFAULT_SETTINGS, v));
    }

    pub fn set_options(v: HashMap<String, String>) {
        if let Err(err) = Self::set_options_preserving_keys(v, &[]) {
            log::error!("Could not save settings: {err:#}");
        }
    }

    /// Apply only the supplied policy keys. The epoch check and merge must share
    /// the server settings write lock so a concurrent switch cannot be undone.
    pub fn apply_option_patch_if_current(epoch: u64, patch: HashMap<String, String>) -> bool {
        let mut changes = HashMap::new();
        for (key, value) in patch {
            if SERVER_OPTIONS.contains(&key.as_str()) {
                return false;
            }
            let keep = is_option_can_save(&OVERWRITE_SETTINGS, &key, &DEFAULT_SETTINGS, &value)
                && (!value.is_empty()
                    || DEFAULT_SETTINGS.read().unwrap().get(&key).map_or(false, |v| !v.is_empty()));
            changes.insert(key, keep.then_some(value));
        }
        let mut current = CONFIG2.write().unwrap();
        if Self::server_epoch() != epoch {
            return false;
        }
        let mut changed = false;
        for (key, value) in changes {
            if current.options.get(&key) == value.as_ref() {
                continue;
            }
            changed = true;
            if let Some(value) = value {
                current.options.insert(key, value);
            } else {
                current.options.remove(&key);
            }
        }
        if changed {
            current.store();
        }
        true
    }

    /// Replaces the options while keeping each preserved key's stored value or absence.
    pub fn set_options_preserving_keys(
        options: HashMap<String, String>,
        preserved_keys: &[&str],
    ) -> Result<()> {
        Self::set_options_at_epoch(options, preserved_keys, None)
    }

    /// Compare the IPC request generation and apply its reply under one lock.
    pub fn set_options_at_epoch(
        mut options: HashMap<String, String>,
        preserved_keys: &[&str],
        expected_epoch: Option<u64>,
    ) -> Result<()> {
        Self::purify_options(&mut options);
        let mut current = CONFIG2.write().unwrap();
        if expected_epoch.is_some_and(|epoch| epoch != Self::server_epoch()) {
            return Err(anyhow!("Server settings changed while reading host options"));
        }
        current.preserve_keys(&mut options, preserved_keys);
        if current.options == options {
            return Ok(());
        }
        let incoming = Config2 {
            options,
            ..current.clone()
        };
        current.apply(incoming, &Config2::file())?;
        Ok(())
    }

    /// Check the local user copy before asking a separate host to switch.
    /// Never install this probe after IPC: credentials may change in between.
    pub fn check_server_options_store(mut options: HashMap<String, String>) -> Result<()> {
        Self::purify_options(&mut options);
        let current = CONFIG2.read().unwrap();
        if SERVER_OPTIONS
            .iter()
            .any(|&k| current.options.get(k) != options.get(k))
        {
            let mut incoming = Config2 {
                options,
                ..current.clone()
            };
            incoming.stage(&Config2::file())?;
        }
        Ok(())
    }

    pub fn get_option(k: &str) -> String {
        get_or(
            &OVERWRITE_SETTINGS,
            &CONFIG2.read().unwrap().options,
            &DEFAULT_SETTINGS,
            k,
        )
        .unwrap_or_default()
    }

    pub fn get_bool_option(k: &str) -> bool {
        option2bool(k, &Self::get_option(k))
    }

    pub fn set_option(k: String, v: String) {
        let keep =
            !v.is_empty() && is_option_can_save(&OVERWRITE_SETTINGS, &k, &DEFAULT_SETTINGS, &v);
        let mut config = CONFIG2.write().unwrap();
        if config.options.get(&k) == keep.then_some(&v) {
            return;
        }
        let server = SERVER_OPTIONS.contains(&k.as_str());
        let update = |options: &mut HashMap<String, String>| {
            if keep {
                options.insert(k, v);
            } else {
                options.remove(&k);
            }
        };
        if server {
            let mut incoming = config.clone();
            update(&mut incoming.options);
            if let Err(err) = config.apply(incoming, &Config2::file()) {
                log::error!("Could not save server setting: {err:#}");
            }
        } else {
            update(&mut config.options);
            config.store();
        }
    }

    pub fn update_id() {
        let mut config = CONFIG.write().unwrap();
        config.generate_new_id();
        config.store();
        log::info!("Generated a new device ID after a registration conflict");
    }

    /// Sets the local permanent password.
    ///
    /// Returns `true` when the password is accepted or already matches the effective
    /// preset password. Returns `false` when changing the password is disabled or
    /// the new password cannot be prepared for storage.
    pub fn set_permanent_password(password: &str) -> bool {
        if Self::is_disable_change_permanent_password() {
            return false;
        }
        let (preset_storage, preset_salt) = Self::get_preset_password_storage_and_salt();
        if preset_permanent_password_storage_matches_plain(&preset_storage, &preset_salt, password)
        {
            if CONFIG.read().unwrap().password.is_empty() {
                return true;
            }
        }

        let mut config = CONFIG.write().unwrap();

        let stored = if password.is_empty() {
            Some(String::new())
        } else {
            Self::compute_permanent_password_storage_for_update(&mut config, password)
        };
        let Some(stored) = stored else {
            log::error!("Failed to compute permanent password storage; refusing update");
            return false;
        };
        if stored == config.password {
            return true;
        }
        config.password = stored;
        config.store();
        true
    }

    fn compute_permanent_password_storage_for_update(
        config: &mut Config,
        password: &str,
    ) -> Option<String> {
        // Keep salt stable for user-initiated permanent password updates.
        // Salt should only change when service->user sync updates storage and salt as a pair.
        Self::ensure_permanent_password_salt(config);
        let h1 = compute_permanent_password_h1(password, &config.salt);
        encode_permanent_password_encrypted_storage_from_h1(&h1)
    }

    /// Returns the locally persisted permanent password storage and salt (NOT the hard/preset one).
    ///
    /// This function is side-effect free:
    /// - It does NOT call `get_salt()` (which may auto-generate salt).
    /// - It returns a consistent snapshot under a single lock.
    pub fn get_local_permanent_password_storage_and_salt() -> (String, String) {
        let config = CONFIG.read().unwrap();
        (config.password.clone(), config.salt.clone())
    }

    /// Persist permanent password storage and salt from service->user config sync.
    pub fn set_permanent_password_storage_for_sync(
        storage: &str,
        salt: &str,
    ) -> crate::ResultType<bool> {
        let mut config = CONFIG.write().unwrap();
        if !Self::apply_permanent_password_storage_for_sync(&mut config, storage, salt)? {
            return Ok(false);
        }

        config.store();
        Ok(true)
    }

    fn apply_permanent_password_storage_for_sync(
        config: &mut Config,
        storage: &str,
        salt: &str,
    ) -> Result<bool> {
        if storage.is_empty() {
            if config.password.is_empty() && (salt.is_empty() || config.salt == salt) {
                return Ok(false);
            }
            config.password.clear();
            if !salt.is_empty() {
                config.salt = salt.to_owned();
            }
            return Ok(true);
        }
        if salt.is_empty() {
            return Err(anyhow!(
                "Refusing to persist permanent password storage without salt"
            ));
        }
        if decode_permanent_password_h1_from_storage(storage).is_none() {
            log::error!("Rejecting non-current permanent password storage sync payload");
            return Err(anyhow!("Invalid permanent password storage sync payload"));
        }
        if config.password == storage && config.salt == salt {
            return Ok(false);
        }

        config.password = storage.to_owned();
        config.salt = salt.to_owned();
        Ok(true)
    }

    pub fn has_permanent_password() -> bool {
        let (local_storage, local_salt) = Self::get_local_permanent_password_storage_and_salt();
        if !local_storage.is_empty() {
            return local_permanent_password_storage_is_usable_for_auth(
                &local_storage,
                &local_salt,
            );
        }
        Self::has_usable_preset_password()
    }

    fn has_usable_preset_password() -> bool {
        let (preset_storage, preset_salt) = Self::get_preset_password_storage_and_salt();
        preset_permanent_password_storage_is_usable_for_auth(&preset_storage, &preset_salt)
    }

    pub fn is_using_preset_password() -> bool {
        let (local_storage, _) = Self::get_local_permanent_password_storage_and_salt();
        local_storage.is_empty() && Self::has_usable_preset_password()
    }

    pub fn get_preset_password_storage_and_salt() -> (String, String) {
        let hard_settings = HARD_SETTINGS.read().unwrap();
        let storage = hard_settings.get("password").cloned().unwrap_or_default();
        let salt = hard_settings.get("salt").cloned().unwrap_or_default();
        (storage, salt)
    }

    pub fn get_effective_permanent_password_salt() -> String {
        let (local_storage, local_salt) = Self::get_local_permanent_password_storage_and_salt();
        if !local_storage.is_empty() {
            if local_permanent_password_storage_is_usable_for_auth(&local_storage, &local_salt) {
                return Self::get_salt();
            }
            return String::new();
        }
        let (preset_storage, preset_salt) = Self::get_preset_password_storage_and_salt();
        if !preset_salt.is_empty() {
            if preset_permanent_password_storage_is_usable_for_auth(&preset_storage, &preset_salt) {
                return preset_salt;
            }
            return String::new();
        }
        Self::get_salt()
    }

    pub fn has_local_permanent_password() -> bool {
        let (local_storage, local_salt) = Self::get_local_permanent_password_storage_and_salt();
        local_permanent_password_storage_is_usable_for_auth(&local_storage, &local_salt)
    }

    // This shouldn't happen under normal circumstances because the salt
    // should be automatically generated when migrating to hash storage.
    // Actually, it is better to avoid calling set_salt at all.
    pub fn set_salt(salt: &str) {
        let mut config = CONFIG.write().unwrap();
        if salt == config.salt {
            return;
        }
        if !password_is_empty_or_not_hashed(&config.password) {
            if config.salt.is_empty() {
                log::warn!("Salt is empty but permanent password is hashed and salt is empty");
            } else {
                log::error!("Refusing to set salt because permanent password is hashed");
                return;
            }
        }
        config.salt = salt.into();
        config.store();
    }

    pub fn get_salt() -> String {
        let config = CONFIG.read().unwrap();
        let mut salt = config.salt.clone();
        if salt.is_empty() {
            drop(config);
            salt = Config::get_auto_password(DEFAULT_SALT_LEN);
            Config::set_salt(&salt);
        }
        salt
    }

    pub fn set_socks(socks: Option<Socks5Server>) {
        if OVERWRITE_SETTINGS
            .read()
            .unwrap()
            .contains_key(keys::OPTION_PROXY_URL)
        {
            return;
        }

        let mut config = CONFIG2.write().unwrap();
        if config.socks == socks {
            return;
        }
        if config.socks.is_none() {
            let equal_to_default = |key: &str, value: &str| {
                DEFAULT_SETTINGS
                    .read()
                    .unwrap()
                    .get(key)
                    .map_or(false, |x| *x == value)
            };
            let contains_url = DEFAULT_SETTINGS
                .read()
                .unwrap()
                .get(keys::OPTION_PROXY_URL)
                .is_some();
            let url = equal_to_default(
                keys::OPTION_PROXY_URL,
                &socks.clone().unwrap_or_default().proxy,
            );
            let username = equal_to_default(
                keys::OPTION_PROXY_USERNAME,
                &socks.clone().unwrap_or_default().username,
            );
            let password = equal_to_default(
                keys::OPTION_PROXY_PASSWORD,
                &socks.clone().unwrap_or_default().password,
            );
            if contains_url && url && username && password {
                return;
            }
        }
        config.socks = socks;
        config.store();
    }

    #[inline]
    fn get_socks_from_custom_client_advanced_settings(
        settings: &HashMap<String, String>,
    ) -> Option<Socks5Server> {
        let url = settings.get(keys::OPTION_PROXY_URL)?;
        Some(Socks5Server {
            proxy: url.to_owned(),
            username: settings
                .get(keys::OPTION_PROXY_USERNAME)
                .map(|x| x.to_string())
                .unwrap_or_default(),
            password: settings
                .get(keys::OPTION_PROXY_PASSWORD)
                .map(|x| x.to_string())
                .unwrap_or_default(),
        })
    }

    pub fn get_socks() -> Option<Socks5Server> {
        Self::get_socks_from_custom_client_advanced_settings(&OVERWRITE_SETTINGS.read().unwrap())
            .or(CONFIG2.read().unwrap().socks.clone())
            .or(Self::get_socks_from_custom_client_advanced_settings(
                &DEFAULT_SETTINGS.read().unwrap(),
            ))
    }

    #[inline]
    pub fn is_proxy() -> bool {
        Self::get_network_type() != NetworkType::Direct
    }

    pub fn get_network_type() -> NetworkType {
        if OVERWRITE_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_PROXY_URL)
            .is_some()
        {
            return NetworkType::ProxySocks;
        }
        if CONFIG2.read().unwrap().socks.is_some() {
            return NetworkType::ProxySocks;
        }
        if DEFAULT_SETTINGS
            .read()
            .unwrap()
            .get(keys::OPTION_PROXY_URL)
            .is_some()
        {
            return NetworkType::ProxySocks;
        }
        NetworkType::Direct
    }

    pub fn get_unlock_pin() -> String {
        if Self::is_disable_unlock_pin() {
            return String::new();
        }
        CONFIG2.read().unwrap().unlock_pin.clone()
    }

    pub fn set_unlock_pin(pin: &str) {
        if Self::is_disable_unlock_pin() {
            return;
        }
        let mut config = CONFIG2.write().unwrap();
        if pin == config.unlock_pin {
            return;
        }
        config.unlock_pin = pin.to_string();
        config.store();
    }

    pub fn get() -> Config {
        return CONFIG.read().unwrap().clone();
    }

    fn preserve_identity(&mut self, current: &Self) {
        self.id.clone_from(&current.id);
        self.enc_id.clone_from(&current.enc_id);
        self.key_pair.clone_from(&current.key_pair);
        self.key_confirmed = current.key_confirmed;
        self.keys_confirmed.clone_from(&current.keys_confirmed);
    }

    /// An installer may carry a saved portable identity into a new service
    /// profile. Later imports must keep the service's existing registration.
    pub fn for_install_import(mut self, current: &Self) -> Option<Self> {
        // An auto-generated ID can already exist before the first key pair.
        if !current.id.is_empty() || !current.enc_id.is_empty() {
            self.preserve_identity(current);
        } else {
            let (id, saved, _) = decrypt_str_or_original(&self.enc_id, PASSWORD_ENC_VERSION);
            if !self.id.is_empty() || !saved || id.is_empty() || self.is_empty() {
                return None;
            }
        }
        Some(self)
    }

    /// A GUI can sync settings but cannot replace the host's ID or its keys.
    /// Check under the write lock so a stale sync cannot undo collision recovery.
    pub fn set_from_ipc(mut incoming: Self) -> Result<bool> {
        let mut current = CONFIG.write().unwrap();
        if incoming.id != current.id {
            return Err(anyhow!("Cannot replace the local device ID over IPC"));
        }
        incoming.preserve_identity(&current);
        if *current == incoming {
            return Ok(false);
        }
        *current = incoming;
        current.store();
        Ok(true)
    }

    pub fn set(cfg: Config) -> bool {
        let mut lock = CONFIG.write().unwrap();
        if *lock == cfg {
            return false;
        }
        *lock = cfg;
        lock.store();
        // Drop CONFIG lock before acquiring KEY_PAIR lock to avoid potential deadlock.
        #[cfg(target_os = "macos")]
        let new_key_pair = lock.key_pair.clone();
        drop(lock);
        #[cfg(target_os = "macos")]
        Self::invalidate_key_pair_cache_if_changed(&new_key_pair);
        true
    }

    /// Invalidate KEY_PAIR cache if it differs from the new key_pair.
    /// Use None to invalidate the cache instead of Some(key_pair).
    /// If we use Some with an empty key_pair, get_key_pair() would always return
    /// the empty key_pair from cache without regenerating.
    /// By clearing the cache, get_key_pair() will reload and regenerate if needed.
    #[cfg(target_os = "macos")]
    fn invalidate_key_pair_cache_if_changed(new_key_pair: &KeyPair) {
        let mut key_pair_cache = KEY_PAIR.lock().unwrap();
        if let Some(cached) = key_pair_cache.as_ref() {
            if cached != new_key_pair {
                *key_pair_cache = None;
                log::info!("key pair cache invalidated");
            }
        }
    }

    fn with_extension(path: PathBuf) -> PathBuf {
        let ext = path.extension();
        if let Some(ext) = ext {
            let ext = format!("{}.toml", ext.to_string_lossy());
            path.with_extension(ext)
        } else {
            path.with_extension("toml")
        }
    }
}

const PEERS: &str = "peers";
static PEER_CONFIG_WRITE_LOCK: Mutex<()> = Mutex::new(());

// Deleting a recent entry must not make revision-zero login windows current
// again. Only keep a counter, outside the list of peer TOML files.
#[derive(Default, Serialize, Deserialize)]
struct RemovedPeerRevision {
    password_revision: u64,
}

impl RemovedPeerRevision {
    fn path(peer: &Path) -> PathBuf {
        use sha2::{Digest, Sha256};
        let name = peer.file_name().unwrap_or_default().to_string_lossy();
        peer.with_file_name(format!(".{:x}.rev", Sha256::digest(name.as_bytes())))
    }
}

/// Only anonymous legacy profiles share explicit destinations. An unqualified ID
/// only identifies a peer within one server. Old unscoped IDs stay on disk but
/// cannot safely be assigned to whichever server happens to be selected now.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerScope(String);

impl PeerScope {
    // Deserializing a file (including inside the peer write lock) must not
    // consult the live options. load_in binds the observed path after decoding.
    fn unbound() -> Self {
        Self("unbound".to_owned())
    }

    pub fn current() -> Self {
        Self(Config::peer_scope())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_server_id(id: &str) -> bool {
        !id.is_empty()
            && !id.contains('@')
            && (!id.contains(['.', ':']) || !(crate::is_ip_str(id) || crate::is_domain_port_str(id)))
    }

    fn directory(&self) -> PathBuf {
        Config::path(PEERS).join(&self.0)
    }

    fn path(&self, id: &str) -> PathBuf {
        let dir = if self.0.starts_with("acct-") || Self::is_server_id(id) {
            self.directory()
        } else {
            Config::path(PEERS)
        };
        let name = if id.contains(['<', '>', ':', '/', '\\', '|', '?', '*']) {
            format!("base64_{}", base64::encode(id, base64::Variant::Original))
        } else {
            id.to_string()
        };
        Config::with_extension(dir.join(name))
    }
}

impl PeerConfig {
    pub fn load(id: &str) -> PeerConfig {
        Self::load_in(id, &PeerScope::current())
    }

    pub fn load_in(id: &str, scope: &PeerScope) -> PeerConfig {
        Self::read_in(id, scope, true)
    }

    fn read_stored(path: &Path) -> Result<Self> {
        match confy::load_path(path) {
            Ok(config) => Ok(config),
            Err(confy::ConfyError::GeneralLoadError(e))
                if e.kind() == std::io::ErrorKind::NotFound =>
            {
                let removed: RemovedPeerRevision = try_load_path(RemovedPeerRevision::path(path))?;
                Ok(Self {
                    password_revision: removed.password_revision,
                    ..Default::default()
                })
            }
            Err(confy::ConfyError::BadTomlData(_)) => Err(anyhow!("Invalid peer settings")),
            Err(err) => Err(err.into()),
        }
    }

    fn read_in(id: &str, scope: &PeerScope, migrate_credentials: bool) -> PeerConfig {
        let _lock = CONFIG.read().unwrap();
        let stored = {
            let _write = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
            Self::read_stored(&scope.path(id))
        };
        match stored {
            Ok(config) => {
                let mut config: PeerConfig = config;
                config.scope = scope.clone();
                let mut store = false;
                let (password, _, store2) =
                    decrypt_vec_or_original(&config.password, PASSWORD_ENC_VERSION);
                config.password = password;
                store = store || store2;
                for opt in ["rdp_password", "os-username", "os-password"] {
                    if let Some(v) = config.options.get_mut(opt) {
                        let (encrypted, _, store2) =
                            decrypt_str_or_original(v, PASSWORD_ENC_VERSION);
                        *v = encrypted;
                        store = store || store2;
                    }
                }
                if migrate_credentials && store {
                    if let Err(err) = config.store_(id) {
                        log::error!("Failed to migrate peer settings: {}", err);
                    }
                }
                // Credentials must not reach general-purpose peer settings or UI data.
                config.trusted_device_v2.clear();
                config
            }
            Err(err) => {
                log::error!("Failed to load peer config '{}': {}", id, err);
                Self {
                    scope: scope.clone(),
                    // Fail closed on an unreadable record or removal marker.
                    // This sentinel is outside the TOML integer range.
                    password_revision: u64::MAX,
                    ..Default::default()
                }
            }
        }
    }

    pub fn store(&self, id: &str) {
        if let Err(err) = self.try_store(id) {
            log::error!("Failed to store peer settings: {}", err);
        }
    }

    pub fn try_store(&self, id: &str) -> Result<()> {
        let _lock = CONFIG.read().unwrap();
        self.store_(id)
    }

    fn store_(&self, id: &str) -> Result<()> {
        let mut config = self.clone();
        config.password =
            encrypt_vec_or_original(&config.password, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        for opt in ["rdp_password", "os-username", "os-password"] {
            if let Some(v) = config.options.get_mut(opt) {
                *v = encrypt_str_or_original(v, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN)
            }
        }
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let path = self.scope.path(id);
        // A malformed peer record cannot safely be treated as revision zero.
        let stored = Self::read_stored(&path)?;
        if stored.password_revision != self.password_revision {
            return Err(anyhow!("Peer credentials changed during save"));
        }
        config.trusted_device_v2 = stored.trusted_device_v2;
        config.commit_locked(id, &path)
    }

    // Edit only the requested fields of the latest on-disk record. Do not
    // decrypt/re-encrypt unrelated secrets, or repair an unreadable record.
    fn edit_card(
        id: &str,
        scope: &PeerScope,
        edit: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let path = scope.path(id);
        let mut stored = Self::read_stored(&path)?;
        stored.scope = scope.clone();
        edit(&mut stored)?;
        stored.commit_locked(id, &path)
    }

    // Called under PEER_CONFIG_WRITE_LOCK with credentials in storage form.
    fn commit_locked(&self, id: &str, path: &Path) -> Result<()> {
        self.replace_stored(path)?;
        NEW_STORED_PEER_CONFIG.lock().unwrap().insert((self.scope.0.clone(), id.to_owned()));
        Ok(())
    }

    fn replace_stored(&self, path: &Path) -> Result<()> {
        let staged = StagedConfig::write(path, self)?;
        fs::rename(&staged.0, path).context("Could not replace peer settings")?;
        if self.password_revision != 0 {
            // The replacement now carries the counter. A leftover marker is
            // harmless if cleanup fails, since the peer file takes priority.
            let _ = fs::remove_file(RemovedPeerRevision::path(path));
        }
        Ok(())
    }

    pub fn set_options_in(id: &str, scope: &PeerScope, options: &[(&str, &str)]) -> Result<()> {
        Self::edit_card(id, scope, |stored| {
            for &(key, value) in options {
                if value.is_empty() {
                    stored.options.remove(key);
                    continue;
                }
                let value = if matches!(key, "rdp_password" | "os-username" | "os-password") {
                    let encoded = encrypt_str_or_original(value, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
                    let (plain, encrypted, _) = decrypt_str_or_original(&encoded, PASSWORD_ENC_VERSION);
                    if !encrypted || plain != value {
                        return Err(anyhow!("Could not protect peer setting"));
                    }
                    encoded
                } else {
                    value.to_owned()
                };
                stored.options.insert(key.to_owned(), value);
            }
            Ok(())
        })
    }

    pub fn forget_password_in(id: &str, scope: &PeerScope) -> Result<()> {
        Self::edit_card(id, scope, |stored| {
            stored.password.clear();
            stored.password_sync_tag.clear();
            stored.password_revision = stored.password_revision.checked_add(1)
                .ok_or_else(|| anyhow!("Invalid peer credential revision"))?;
            Ok(())
        })
    }

    /// Update only the consent bit on disk, retaining encrypted fields and any
    /// newer settings. The session cache must not claim a failed write succeeded.
    pub fn set_wayland_keyboard_consent(
        &mut self,
        id: &str,
        allowed: bool,
    ) -> crate::ResultType<()> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let path = self.scope.path(id);
        let mut stored = Self::read_stored(&path)?;
        let update = |config: &mut Self| {
            let key = keys::OPTION_ALLOW_WAYLAND_KEYBOARD;
            if allowed {
                config.options.insert(key.to_owned(), "Y".to_owned());
            } else {
                config.options.remove(key);
            }
        };
        update(&mut stored);
        stored.replace_stored(&path)?;
        update(self);
        Ok(())
    }

    pub fn get_trusted_device_v2(id: &str) -> crate::ResultType<String> {
        Self::get_trusted_device_in(id, &PeerScope::current())
    }

    pub fn get_trusted_device_in(id: &str, scope: &PeerScope) -> crate::ResultType<String> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let config = Self::read_stored(&scope.path(id))?;
        Ok(config.trusted_device_v2)
    }

    pub fn set_trusted_device_v2(
        id: &str,
        value: String,
        info: PeerInfoSerde,
    ) -> crate::ResultType<()> {
        Self::set_trusted_device_in(id, &PeerScope::current(), value, info)
    }

    pub fn set_trusted_device_in(
        id: &str,
        scope: &PeerScope,
        value: String,
        info: PeerInfoSerde,
    ) -> crate::ResultType<()> {
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        let path = scope.path(id);
        let mut config = Self::read_stored(&path)?;
        config.trusted_device_v2 = value;
        config.info = info;
        config.replace_stored(&path)
    }

    pub fn remove(id: &str) {
        Self::remove_in(id, &PeerScope::current());
    }

    pub fn remove_in(id: &str, scope: &PeerScope) -> bool {
        let path = scope.path(id);
        let _lock = PEER_CONFIG_WRITE_LOCK.lock().unwrap();
        if let Err(err) = Self::retain_forgotten_revision(&path) {
            log::error!("Could not preserve forgotten peer state: {}", err);
            return false;
        }
        match fs::remove_file(path) {
            Ok(()) => true,
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    fn retain_forgotten_revision(path: &Path) -> Result<()> {
        // Ordinary removals still leave no files behind. Removing an already
        // absent record must not discard an existing removal marker.
        let stored: Self = try_load_path(path.to_owned())?;
        if stored.password_revision == 0 {
            return Ok(());
        }
        let next = RemovedPeerRevision {
            password_revision: stored.password_revision.checked_add(1)
                .ok_or_else(|| anyhow!("Invalid peer credential revision"))?,
        };
        let marker = RemovedPeerRevision::path(path);
        let staged = StagedConfig::write(&marker, &next)?;
        fs::rename(&staged.0, marker).context("Could not retain peer credential revision")?;
        Ok(())
    }

    pub fn path(id: &str) -> PathBuf {
        PeerScope::current().path(id)
    }

    // The number of peers to load in the first round when showing the peers card list in the main window.
    // When there're too many peers, loading all of them at once will take a long time.
    // We can load them in two rouds, the first round loads the first 100 peers, and the second round loads the rest.
    // Then the UI will show the first 100 peers first, and the rest will be loaded and shown later.
    pub const BATCH_LOADING_COUNT: usize = 100;

    pub fn get_vec_id_modified_time_path(
        id_filters: &Option<Vec<String>>,
    ) -> Vec<(String, SystemTime, PathBuf)> {
        let scope = PeerScope::current();
        let mut files = Vec::new();
        let mut directories = vec![scope.directory()];
        if !scope.as_str().starts_with("acct-") {
            directories.push(Config::path(PEERS));
        }
        for dir in directories {
            let Ok(peers) = dir.read_dir() else { continue };
            let matches = peers
                .filter_map(|res| match res {
                    Ok(res) => {
                        let p = res.path();
                        if p.is_file()
                            && p.extension().map(|p| p.to_str().unwrap_or("")) == Some("toml")
                        {
                            Some(p)
                        } else {
                            None
                        }
                    }
                    _ => None,
                })
                .map(|p| {
                    let id = p
                        .file_stem()
                        .map(|p| p.to_str().unwrap_or(""))
                        .unwrap_or("")
                        .to_owned();

                    let id_decoded_string = if id.starts_with("base64_") && id.len() != 7 {
                        let id_decoded =
                            base64::decode(&id[7..], base64::Variant::Original).unwrap_or_default();
                        String::from_utf8_lossy(&id_decoded).as_ref().to_owned()
                    } else {
                        id
                    };
                    (id_decoded_string, p)
                })
                .filter(|(id, p)| {
                    if *p != scope.path(id) {
                        return false;
                    }
                    let Some(filters) = id_filters else {
                        return true;
                    };
                    filters.contains(id)
                })
                .map(|(id, p)| {
                    let t = crate::get_modified_time(&p);
                    (id, t, p)
                });
            files.extend(matches);
        }
        files.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        files
    }

    #[inline]
    async fn preload_file_async(path: PathBuf) {
        let _ = tokio::fs::File::open(path).await;
    }

    #[tokio::main(flavor = "current_thread")]
    async fn preload_peers_async() {
        let now = std::time::Instant::now();
        let vec_id_modified_time_path = Self::get_vec_id_modified_time_path(&None);
        let total_count = vec_id_modified_time_path.len();
        let mut futs = vec![];
        for (_, _, path) in vec_id_modified_time_path.into_iter() {
            futs.push(Self::preload_file_async(path));
            if futs.len() >= Self::BATCH_LOADING_COUNT {
                let first_load_start = std::time::Instant::now();
                futures::future::join_all(futs).await;
                if first_load_start.elapsed().as_millis() < 10 {
                    // No need to preload the rest if the first load is fast.
                    return;
                }
                futs = vec![];
            }
        }
        if !futs.is_empty() {
            futures::future::join_all(futs).await;
        }
        log::info!(
            "Preload peers done in {:?}, batch_count: {}, total: {}",
            now.elapsed(),
            Self::BATCH_LOADING_COUNT,
            total_count
        );
    }

    // We have to preload all peers in a background thread.
    // Because we find that opening files the first time after the system (Windows) booting will be very slow, up to 200~400ms.
    // The reason is that the Windows has "Microsoft Defender Antivirus Service" running in the background, which will scan the file when it's opened the first time.
    // So we have to preload all peers in a background thread to avoid the delay when opening the file the first time.
    // We can temporarily stop "Microsoft Defender Antivirus Service" or add the fold to the white list, to verify this. But don't do this in the release version.
    pub fn preload_peers() {
        std::thread::spawn(|| {
            Self::preload_peers_async();
        });
    }

    pub fn peers(id_filters: Option<Vec<String>>) -> Vec<(String, SystemTime, PeerConfig)> {
        let vec_id_modified_time_path = Self::get_vec_id_modified_time_path(&id_filters);
        Self::batch_peers(
            &vec_id_modified_time_path,
            0,
            Some(vec_id_modified_time_path.len()),
        )
        .0
    }

    pub fn batch_peers(
        all: &Vec<(String, SystemTime, PathBuf)>,
        from: usize,
        to: Option<usize>,
    ) -> (Vec<(String, SystemTime, PeerConfig)>, usize) {
        if from >= all.len() {
            return (vec![], 0);
        }

        let to = match to {
            Some(to) => to.min(all.len()),
            None => (from + Self::BATCH_LOADING_COUNT).min(all.len()),
        };

        // to <= from is unexpected, but we can just return an empty vec in this case.
        if to <= from {
            return (vec![], from);
        }

        let scope = PeerScope::current();
        // Listing must be read-only. A peer can have preferences before the first
        // connection, and a read error also produces an empty platform.
        let peers: Vec<_> = all[from..to]
            .iter()
            .filter(|(id, _, p)| *p == scope.path(id))
            .filter_map(|(id, t, _)| {
                let peer = Self::read_in(id, &scope, false);
                (!peer.info.platform.is_empty()).then(|| (id.clone(), *t, peer))
            })
            .collect();
        (peers, to)
    }

    pub fn exists(id: &str) -> bool {
        Self::path(id).exists()
    }

    serde_field_string!(
        default_view_style,
        deserialize_view_style,
        UserDefaultConfig::read(keys::OPTION_VIEW_STYLE)
    );
    serde_field_string!(
        default_keyboard_mode,
        deserialize_keyboard_mode,
        if cfg!(any(target_os = "android", target_os = "ios")) {
            // Mobile clients cannot encode physical keyboard events in Legacy mode.
            // The `keyboard-mode` display setting is unsupported on mobile controllers.
            String::new()
        } else {
            UserDefaultConfig::read(keys::OPTION_KEYBOARD_MODE)
        }
    );
    serde_field_string!(
        default_scroll_style,
        deserialize_scroll_style,
        UserDefaultConfig::read(keys::OPTION_SCROLL_STYLE)
    );
    serde_field_string!(
        default_image_quality,
        deserialize_image_quality,
        UserDefaultConfig::read(keys::OPTION_IMAGE_QUALITY)
    );
    serde_field_string!(
        default_reverse_mouse_wheel,
        deserialize_reverse_mouse_wheel,
        UserDefaultConfig::read(keys::OPTION_REVERSE_MOUSE_WHEEL)
    );
    serde_field_string!(
        default_displays_as_individual_windows,
        deserialize_displays_as_individual_windows,
        UserDefaultConfig::read(keys::OPTION_DISPLAYS_AS_INDIVIDUAL_WINDOWS)
    );
    serde_field_string!(
        default_use_all_my_displays_for_the_remote_session,
        deserialize_use_all_my_displays_for_the_remote_session,
        UserDefaultConfig::read(keys::OPTION_USE_ALL_MY_DISPLAYS_FOR_THE_REMOTE_SESSION)
    );

    fn default_custom_image_quality() -> Vec<i32> {
        let f: f64 = UserDefaultConfig::read(keys::OPTION_CUSTOM_IMAGE_QUALITY)
            .parse()
            .unwrap_or(50.0);
        vec![f as _]
    }

    fn deserialize_custom_image_quality<'de, D>(deserializer: D) -> Result<Vec<i32>, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        let v: Vec<i32> = de::Deserialize::deserialize(deserializer)?;
        if v.len() == 1 && v[0] >= 10 && v[0] <= 0xFFF {
            Ok(v)
        } else {
            Ok(Self::default_custom_image_quality())
        }
    }

    fn default_options() -> HashMap<String, String> {
        let mut mp: HashMap<String, String> = Default::default();
        let _ = [
            keys::OPTION_CODEC_PREFERENCE,
            keys::OPTION_CUSTOM_FPS,
            keys::OPTION_ZOOM_CURSOR,
            keys::OPTION_I444,
            keys::OPTION_SWAP_LEFT_RIGHT_MOUSE,
            keys::OPTION_COLLAPSE_TOOLBAR,
        ]
        .map(|key| {
            mp.insert(key.to_owned(), UserDefaultConfig::read(key));
        });
        mp
    }

    fn default_trackpad_speed() -> i32 {
        UserDefaultConfig::read(keys::OPTION_TRACKPAD_SPEED)
            .parse()
            .unwrap_or(100)
    }

    fn deserialize_trackpad_speed<'de, D>(deserializer: D) -> Result<i32, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        let v: i32 = de::Deserialize::deserialize(deserializer)?;
        if v >= 10 && v <= 1000 {
            Ok(v)
        } else {
            Ok(Self::default_trackpad_speed())
        }
    }

    fn default_edge_scroll_edge_thickness() -> i32 {
        UserDefaultConfig::read(keys::OPTION_EDGE_SCROLL_EDGE_THICKNESS)
            .parse()
            .unwrap_or(100)
    }

    fn deserialize_edge_scroll_edge_thickness<'de, D>(deserializer: D) -> Result<i32, D::Error>
    where
        D: de::Deserializer<'de>,
    {
        let v: i32 = de::Deserialize::deserialize(deserializer)?;
        if v >= 20 && v <= 150 {
            Ok(v)
        } else {
            Ok(Self::default_edge_scroll_edge_thickness())
        }
    }
}

serde_field_bool!(
    ShowRemoteCursor,
    "show_remote_cursor",
    default_show_remote_cursor,
    "ShowRemoteCursor::default_show_remote_cursor"
);
serde_field_bool!(
    FollowRemoteCursor,
    "follow_remote_cursor",
    default_follow_remote_cursor,
    "FollowRemoteCursor::default_follow_remote_cursor"
);

serde_field_bool!(
    FollowRemoteWindow,
    "follow_remote_window",
    default_follow_remote_window,
    "FollowRemoteWindow::default_follow_remote_window"
);
serde_field_bool!(
    ShowQualityMonitor,
    "show_quality_monitor",
    default_show_quality_monitor,
    "ShowQualityMonitor::default_show_quality_monitor"
);
serde_field_bool!(
    DisableAudio,
    "disable_audio",
    default_disable_audio,
    "DisableAudio::default_disable_audio"
);
serde_field_bool!(
    EnableFileCopyPaste,
    "enable-file-copy-paste",
    default_enable_file_copy_paste,
    "EnableFileCopyPaste::default_enable_file_copy_paste"
);
serde_field_bool!(
    DisableClipboard,
    "disable_clipboard",
    default_disable_clipboard,
    "DisableClipboard::default_disable_clipboard"
);
serde_field_bool!(
    LockAfterSessionEnd,
    "lock_after_session_end",
    default_lock_after_session_end,
    "LockAfterSessionEnd::default_lock_after_session_end"
);
serde_field_bool!(
    TerminalPersistent,
    "terminal-persistent",
    default_terminal_persistent,
    "TerminalPersistent::default_terminal_persistent"
);
serde_field_bool!(
    PrivacyMode,
    "privacy_mode",
    default_privacy_mode,
    "PrivacyMode::default_privacy_mode"
);

serde_field_bool!(
    AllowSwapKey,
    "allow_swap_key",
    default_allow_swap_key,
    "AllowSwapKey::default_allow_swap_key"
);

serde_field_bool!(
    ViewOnly,
    "view_only",
    default_view_only,
    "ViewOnly::default_view_only"
);

serde_field_bool!(
    ShowMyCursor,
    "show_my_cursor",
    default_show_my_cursor,
    "ShowMyCursor::default_show_my_cursor"
);

serde_field_bool!(
    SyncInitClipboard,
    "sync-init-clipboard",
    default_sync_init_clipboard,
    "SyncInitClipboard::default_sync_init_clipboard"
);

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct LocalConfig {
    #[serde(default, deserialize_with = "deserialize_string")]
    remote_id: String, // legacy, only explicit destinations have an unambiguous owner
    #[serde(default, deserialize_with = "deserialize_string")]
    kb_layout_type: String,
    #[serde(default, deserialize_with = "deserialize_size")]
    size: Size,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub fav: Vec<String>,
    // confy uses TOML 0.5: keep scalar and array values above all tables.
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    server_remote_ids: HashMap<String, String>,
    #[serde(default, deserialize_with = "deserialize_server_favorites")]
    server_favorites: HashMap<String, Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    options: HashMap<String, String>,
    // Various data for flutter ui
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    ui_flutter: HashMap<String, String>,
}

impl LocalConfig {
    const LOGIN_KEYS: [&'static str; 4] = ["account-scope", "account-server", "access_token", "user_info"];

    fn account_matches(&self, scope: &str) -> bool {
        !scope.is_empty()
            && self.options.get("account-scope").map(String::as_str) == Some(scope)
            && self.options.get("access_token").is_some_and(|s| !s.is_empty())
    }

    fn account_matches_on(&self, scope: &str, server: &str) -> bool {
        self.account_matches(scope)
            && self.options.get("account-server").map(String::as_str) == Some(server)
    }

    fn same_login(&self, other: &Self) -> bool {
        Self::LOGIN_KEYS.iter().all(|k| self.options.get(*k) == other.options.get(*k))
    }

    // Anonymous users keep the existing server directory. A display name or a
    // reusable database row number is never an identity. On an older console a
    // token change intentionally starts a new, isolated profile.
    fn profile_for(&self, server: &str) -> String {
        use sha2::{Digest, Sha256};
        let scope = self.options.get("account-scope").map(String::as_str).unwrap_or_default();
        if !self.account_matches_on(scope, server) {
            return server.to_owned();
        }
        let uid = self.options.get("user_info")
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .and_then(|user| uuid::Uuid::parse_str(user.get("account_uid")?.as_str()?).ok())
            .filter(|id| !id.is_nil());
        let mut hash = Sha256::new();
        hash.update(b"idesk/account/v1\0");
        hash.update(server.as_bytes());
        if let Some(id) = uid {
            hash.update(b"\0uid\0");
            hash.update(id.as_bytes());
        } else {
            hash.update(b"\0session\0");
            hash.update(self.options["access_token"].as_bytes());
        }
        format!("acct-{:x}", hash.finalize())
    }

    pub fn account_option(scope: &str, key: &str) -> String {
        let server = Config::server_scope();
        let config = LOCAL_CONFIG.read().unwrap();
        if config.account_matches_on(scope, &server) {
            return config.options.get(key).cloned().unwrap_or_default();
        }
        String::new()
    }

    // Commit one login snapshot. Ordinary settings writes cannot resurrect a
    // session retired in another window. Never log a login body or token.
    fn write_replacing(&self, previous: &Self) -> Result<()> {
        let path = Config::file_("_local");
        let staged = StagedConfig::write(&path, self)?;
        let disk: Self = try_load_path_for_store(path.clone())?;
        if !previous.same_login(&disk) {
            return Err(anyhow!("Local account changed in another process"));
        }
        fs::rename(&staged.0, path)?;
        Ok(())
    }

    pub fn save_account_at(scope: String, token: String, user: String, expected_epoch: u64) {
        if scope.is_empty() || token.is_empty() {
            return;
        }
        let server = Config::server_scope();
        // Serialize the epoch check and login replacement with config changes.
        let _settings = CONFIG2.read().unwrap();
        let mut config = LOCAL_CONFIG.write().unwrap();
        if Config::peer_epoch() != expected_epoch {
            return;
        }
        let mut next = config.clone();
        next.options.insert("account-scope".into(), scope);
        next.options.insert("account-server".into(), server.clone());
        next.options.insert("access_token".into(), token);
        next.options.insert("user_info".into(), user);
        if config.same_login(&next) || next.write_replacing(&config).is_err() {
            return;
        }
        if config.profile_for(&server) != next.profile_for(&server)
            || config.options.get("access_token") != next.options.get("access_token")
        {
            config.remove_session_cache();
            ACCOUNT_EPOCH.fetch_add(1, Ordering::AcqRel);
        }
        *config = next;
    }

    pub fn update_account_user(scope: &str, token: &str, user: String) {
        let server = Config::server_scope();
        let mut config = LOCAL_CONFIG.write().unwrap();
        if config.account_matches_on(scope, &server)
            && config.options.get("access_token").map(String::as_str) == Some(token)
            && config.options.get("user_info") != Some(&user)
        {
            let mut next = config.clone();
            next.options.insert("user_info".into(), user);
            if next.write_replacing(&config).is_ok() {
                if config.profile_for(&server) != next.profile_for(&server) {
                    config.remove_session_cache();
                    ACCOUNT_EPOCH.fetch_add(1, Ordering::AcqRel);
                }
                *config = next;
            }
        }
    }

    fn remove_session_cache(&self) {
        if let Some(server) = self.options.get("account-server") {
            let profile = self.profile_for(server);
            if profile.starts_with("acct-") {
                for kind in ["ab", "group"] {
                    fs::remove_file(account_cache_path(kind, &profile)).ok();
                }
            }
        }
    }

    pub fn clear_other_account(scope: &str) -> Result<Option<(String, String)>> {
        Self::clear_login(scope, None)
    }

    pub fn sign_out(token: &str) -> Result<Option<(String, String)>> {
        Self::clear_login("", Some(token))
    }

    fn clear_login(scope: &str, expected: Option<&str>) -> Result<Option<(String, String)>> {
        let server = Config::server_scope();
        let mut config = LOCAL_CONFIG.write().unwrap();
        if config.account_matches_on(scope, &server)
            || !Self::LOGIN_KEYS.iter().any(|k| config.options.contains_key(*k))
            || expected.is_some_and(|value| config.options.get("access_token").map(String::as_str) != Some(value))
        {
            return Ok(None);
        }
        let disk: Self = try_load_path(Config::file_("_local"))?;
        let removed = config.clear_persisted_login(disk, Self::write_replacing)?;
        ACCOUNT_EPOCH.fetch_add(1, Ordering::AcqRel);
        Ok(Some(removed))
    }

    fn clear_persisted_login(
        &mut self,
        disk: Self,
        persist: impl FnOnce(&Self, &Self) -> Result<()>,
    ) -> Result<(String, String)> {
        // A profile refresh may have changed user_info in another window.
        // Keep its other settings, and never delete a newer account's token.
        let same = ["access_token", "account-scope", "account-server"]
            .iter()
            .all(|key| self.options.get(*key) == disk.options.get(*key));
        let mut removed = (String::new(), String::new());
        if same {
            let mut next = disk.clone();
            for key in Self::LOGIN_KEYS {
                next.options.remove(key);
            }
            persist(&next, &disk).context("Local logout could not be persisted")?;
            self.remove_session_cache();
            removed.0 = self.options.get("account-scope").cloned().unwrap_or_default();
            removed.1 = self.options.get("access_token").cloned().unwrap_or_default();
        }
        for key in Self::LOGIN_KEYS {
            self.options.remove(key);
        }
        Ok(removed)
    }

    fn load() -> LocalConfig {
        Config::load_::<LocalConfig>("_local")
    }

    fn store(&self) {
        if self.write_replacing(self).is_err() {
            log::warn!("Could not save local settings for this account");
        }
    }

    pub fn get_kb_layout_type() -> String {
        LOCAL_CONFIG.read().unwrap().kb_layout_type.clone()
    }

    pub fn set_kb_layout_type(kb_layout_type: String) {
        let mut config = LOCAL_CONFIG.write().unwrap();
        config.kb_layout_type = kb_layout_type;
        config.store();
    }

    pub fn get_size() -> Size {
        LOCAL_CONFIG.read().unwrap().size
    }

    pub fn set_size(x: i32, y: i32, w: i32, h: i32) {
        let mut config = LOCAL_CONFIG.write().unwrap();
        let size = (x, y, w, h);
        if size == config.size || size.2 < 300 || size.3 < 300 {
            return;
        }
        config.size = size;
        config.store();
    }

    fn remote_id_for(&self, scope: &str) -> String {
        if scope.is_empty() {
            return String::new();
        }
        self.server_remote_ids.get(scope).cloned().unwrap_or_else(|| {
            if scope.starts_with("acct-") || PeerScope::is_server_id(&self.remote_id) {
                String::new()
            } else {
                self.remote_id.clone()
            }
        })
    }

    pub fn set_remote_id_in(remote_id: &str, scope: &str) {
        if scope.is_empty() {
            return;
        }
        let mut config = LOCAL_CONFIG.write().unwrap();
        if config.server_remote_ids.get(scope).map(String::as_str) != Some(remote_id) {
            config.server_remote_ids.insert(scope.to_owned(), remote_id.to_owned());
            config.store();
        }
    }

    pub fn set_remote_id(remote_id: &str) {
        Self::set_remote_id_in(remote_id, &Config::peer_scope());
    }

    pub fn get_remote_id() -> String {
        let scope = Config::peer_scope();
        LOCAL_CONFIG.read().unwrap().remote_id_for(&scope)
    }

    // Old unqualified IDs have no reliable owner. Keep them in the old field
    // for recovery, but only explicit destinations are shared between servers.
    fn favorites_for(&self, scope: &str) -> Vec<String> {
        let mut favorites = self.server_favorites.get(scope).cloned().unwrap_or_default();
        if !scope.starts_with("acct-") {
            favorites.extend(self.fav.iter().filter(|id| !PeerScope::is_server_id(id)).cloned());
        }
        favorites
    }

    fn replace_favorites(&mut self, scope: &str, favorites: Vec<String>) {
        if scope.starts_with("acct-") {
            if favorites.is_empty() {
                self.server_favorites.remove(scope);
            } else {
                self.server_favorites.insert(scope.to_owned(), favorites);
            }
            return;
        }
        let (ids, explicit): (Vec<_>, Vec<_>) = favorites
            .into_iter()
            .partition(|id| PeerScope::is_server_id(id));
        self.fav.retain(|id| PeerScope::is_server_id(id));
        self.fav.extend(explicit);
        if ids.is_empty() {
            self.server_favorites.remove(scope);
        } else {
            self.server_favorites.insert(scope.to_owned(), ids);
        }
    }

    pub fn has_legacy_favorites() -> bool {
        if Config::peer_scope().starts_with("acct-") {
            return false;
        }
        let local = LOCAL_CONFIG.read().unwrap();
        local.fav.iter().any(|id| {
            PeerScope::is_server_id(id)
                && !local.server_favorites.iter().any(|(scope, ids)| !scope.starts_with("acct-") && ids.contains(id))
        })
    }

    pub fn set_fav(scope: &str, favorites: Vec<String>) -> bool {
        let mut local = LOCAL_CONFIG.write().unwrap();
        let mut next = local.clone();
        next.replace_favorites(scope, favorites);
        if next.fav == local.fav && next.server_favorites == local.server_favorites {
            return true;
        }
        if let Err(err) = next.write_replacing(&local) {
            log::error!("Failed to store favorites: {err}");
            return false;
        }
        *local = next;
        true
    }

    pub fn get_fav(scope: &str) -> Vec<String> {
        LOCAL_CONFIG.read().unwrap().favorites_for(scope)
    }

    pub fn get_option(k: &str) -> String {
        get_or(
            &OVERWRITE_LOCAL_SETTINGS,
            &LOCAL_CONFIG.read().unwrap().options,
            &DEFAULT_LOCAL_SETTINGS,
            k,
        )
        .unwrap_or_default()
    }

    // Usually get_option should be used.
    pub fn get_option_from_file(k: &str) -> String {
        get_or(
            &OVERWRITE_LOCAL_SETTINGS,
            &Self::load().options,
            &DEFAULT_LOCAL_SETTINGS,
            k,
        )
        .unwrap_or_default()
    }

    pub fn get_bool_option(k: &str) -> bool {
        option2bool(k, &Self::get_option(k))
    }

    pub fn set_option(k: String, v: String) {
        if !is_option_can_save(&OVERWRITE_LOCAL_SETTINGS, &k, &DEFAULT_LOCAL_SETTINGS, &v) {
            let mut config = LOCAL_CONFIG.write().unwrap();
            if config.options.remove(&k).is_some() {
                config.store();
            }
            return;
        }
        let mut config = LOCAL_CONFIG.write().unwrap();
        // The custom client will explictly set "default" as the default language.
        let is_custom_client_default_lang = k == keys::OPTION_LANGUAGE && v == "default";
        if is_custom_client_default_lang {
            config.options.insert(k, "".to_owned());
            config.store();
            return;
        }
        let v2 = if v.is_empty() { None } else { Some(&v) };
        if v2 != config.options.get(&k) {
            if v2.is_none() {
                config.options.remove(&k);
            } else {
                config.options.insert(k, v);
            }
            config.store();
        }
    }

    fn flutter_key(k: &str) -> String {
        if k == "current-ab-name" {
            let profile = Config::peer_scope();
            if profile.starts_with("acct-") {
                return format!("{k}-{profile}");
            }
        }
        k.to_owned()
    }

    pub fn get_flutter_option(k: &str) -> String {
        let key = Self::flutter_key(k);
        if key != k {
            if let Some(fixed) = OVERWRITE_LOCAL_SETTINGS.read().unwrap().get(k) {
                return fixed.clone();
            }
        }
        get_or(
            &OVERWRITE_LOCAL_SETTINGS,
            &LOCAL_CONFIG.read().unwrap().ui_flutter,
            &DEFAULT_LOCAL_SETTINGS,
            &key,
        )
        .unwrap_or_default()
    }

    pub fn set_flutter_option(k: String, v: String) {
        let k = Self::flutter_key(&k);
        let mut config = LOCAL_CONFIG.write().unwrap();
        let v2 = if v.is_empty() { None } else { Some(&v) };
        if v2 != config.ui_flutter.get(&k) {
            if v2.is_none() {
                config.ui_flutter.remove(&k);
            } else {
                config.ui_flutter.insert(k, v);
            }
            config.store();
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct DiscoveryPeer {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub username: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub hostname: String,
    #[serde(default, deserialize_with = "deserialize_string")]
    pub platform: String,
    #[serde(default, deserialize_with = "deserialize_bool")]
    pub online: bool,
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    pub ip_mac: HashMap<String, String>,
}

impl DiscoveryPeer {
    pub fn is_same_peer(&self, other: &DiscoveryPeer) -> bool {
        self.id == other.id && self.username == other.username
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct LanPeers {
    #[serde(default, deserialize_with = "deserialize_vec_discoverypeer")]
    pub peers: Vec<DiscoveryPeer>,
}

impl LanPeers {
    pub fn load() -> LanPeers {
        let _lock = CONFIG.read().unwrap();
        match confy::load_path(Config::file_("_lan_peers")) {
            Ok(peers) => peers,
            Err(err) => {
                log::error!("Failed to load lan peers: {}", err);
                Default::default()
            }
        }
    }

    pub fn store(peers: &[DiscoveryPeer]) {
        let f = LanPeers {
            peers: peers.to_owned(),
        };
        if let Err(err) = store_path(Config::file_("_lan_peers"), f) {
            log::error!("Failed to store lan peers: {}", err);
        }
    }

    pub fn modify_time() -> crate::ResultType<u64> {
        let p = Config::file_("_lan_peers");
        Ok(fs::metadata(p)?
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_millis() as _)
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct UserDefaultConfig {
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    options: HashMap<String, String>,
}

impl UserDefaultConfig {
    fn read(key: &str) -> String {
        let mut cfg = USER_DEFAULT_CONFIG.write().unwrap();
        // we do so, because default config may changed in another process, but we don't sync it
        // but no need to read every time, give a small interval to avoid too many redundant read waste
        if cfg.1.elapsed() > Duration::from_secs(1) {
            *cfg = (Self::load(), Instant::now());
        }
        cfg.0.get(key)
    }

    pub fn load() -> UserDefaultConfig {
        Config::load_::<UserDefaultConfig>("_default")
    }

    #[inline]
    fn store(&self) {
        Config::store_(self, "_default");
    }

    pub fn get(&self, key: &str) -> String {
        match key {
            #[cfg(any(target_os = "android", target_os = "ios"))]
            keys::OPTION_VIEW_STYLE => self.get_string(key, "adaptive", vec!["original"]),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            keys::OPTION_VIEW_STYLE => self.get_string(key, "original", vec!["adaptive"]),
            keys::OPTION_KEYBOARD_MODE => {
                self.get_string(key, "map", vec!["legacy", "translate"])
            }
            keys::OPTION_SCROLL_STYLE => {
                self.get_string(key, "scrollauto", vec!["scrolledge", "scrollbar"])
            }
            keys::OPTION_IMAGE_QUALITY => {
                self.get_string(key, "balanced", vec!["best", "low", "custom"])
            }
            keys::OPTION_CODEC_PREFERENCE => {
                self.get_string(key, "auto", vec!["vp8", "vp9", "av1", "h264", "h265"])
            }
            keys::OPTION_CUSTOM_IMAGE_QUALITY => self.get_num_string(key, 50.0, 10.0, 0xFFF as f64),
            keys::OPTION_CUSTOM_FPS => self.get_num_string(key, 30.0, 5.0, 120.0),
            keys::OPTION_ENABLE_FILE_COPY_PASTE => self.get_string(key, "Y", vec!["", "N"]),
            keys::OPTION_EDGE_SCROLL_EDGE_THICKNESS => self.get_num_string(key, 100, 20, 150),
            keys::OPTION_TRACKPAD_SPEED => self.get_num_string(key, 100, 10, 1000),
            _ => self
                .get_after(key)
                .map(|v| v.to_string())
                .unwrap_or_default(),
        }
    }

    pub fn set(&mut self, key: String, value: String) {
        if !is_option_can_save(
            &OVERWRITE_DISPLAY_SETTINGS,
            &key,
            &DEFAULT_DISPLAY_SETTINGS,
            &value,
        ) {
            if self.options.remove(&key).is_some() {
                self.store();
            }
            return;
        }
        if value.is_empty() {
            self.options.remove(&key);
        } else {
            self.options.insert(key, value);
        }
        self.store();
    }

    #[inline]
    fn get_string(&self, key: &str, default: &str, others: Vec<&str>) -> String {
        match self.get_after(key) {
            Some(option) => {
                if others.contains(&option.as_str()) {
                    option.to_owned()
                } else {
                    default.to_owned()
                }
            }
            None => default.to_owned(),
        }
    }

    #[inline]
    fn get_num_string<T>(&self, key: &str, default: T, min: T, max: T) -> String
    where
        T: ToString + std::str::FromStr + std::cmp::PartialOrd + std::marker::Copy,
    {
        match self.get_after(key) {
            Some(option) => {
                let v: T = option.parse().unwrap_or(default);
                if v >= min && v <= max {
                    v.to_string()
                } else {
                    default.to_string()
                }
            }
            None => default.to_string(),
        }
    }

    fn get_after(&self, k: &str) -> Option<String> {
        get_or(
            &OVERWRITE_DISPLAY_SETTINGS,
            &self.options,
            &DEFAULT_DISPLAY_SETTINGS,
            k,
        )
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct AbPeer {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub hash: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub username: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub hostname: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub platform: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub alias: String,
    #[serde(
        default,
        rename = "forceAlwaysRelay",
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub force_always_relay: String,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub tags: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct AbEntry {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub guid: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_vec_abpeer")]
    pub peers: Vec<AbPeer>,
    #[serde(default, deserialize_with = "deserialize_vec_string")]
    pub tags: Vec<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub tag_colors: String,
}

impl AbEntry {
    pub fn personal(&self) -> bool {
        self.personal
            .unwrap_or_else(|| self.name == "My address book" || self.name == "Legacy address book")
    }
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Ab {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub account_scope: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub access_token: String,
    #[serde(default, deserialize_with = "deserialize_vec_abentry")]
    pub ab_entries: Vec<AbEntry>,
}

// The issuer and token in a queued Flutter write must still describe the
// active login, both before encryption and at publication.
#[derive(Deserialize)]
struct CacheOwner {
    account_scope: String,
    access_token: String,
}

fn account_cache_path(kind: &str, profile: &str) -> PathBuf {
    let name = format!("{}_{}_{}", *APP_NAME.read().unwrap(), kind, profile);
    Config::path(name)
}

fn cache_matches(config: &LocalConfig, server: &str, owner: &CacheOwner) -> bool {
    config.account_matches_on(&owner.account_scope, server)
        && config.options.get("access_token") == Some(&owner.access_token)
}

fn store_account_cache(kind: &str, json: String) -> Result<()> {
    let owner: CacheOwner = serde_json::from_str(&json)?;
    let server = Config::server_scope();
    let epoch = Config::peer_epoch();
    let profile = {
        let config = LOCAL_CONFIG.read().unwrap();
        if !cache_matches(&config, &server, &owner) {
            return Err(anyhow!("Account cache owner changed"));
        }
        config.profile_for(&server)
    };
    if json.len() > 64 * 1024 * 1024 {
        return Err(anyhow!("Invalid account cache size"));
    }
    let data = compress(json.as_bytes());
    if data.is_empty() || data.len() > 64 * 1024 * 1024 {
        return Err(anyhow!("Invalid account cache size"));
    }
    let data = symmetric_crypt(&data, true).map_err(|_| anyhow!("Could not encrypt account cache"))?;
    let path = account_cache_path(kind, &profile);
    let staged = StagedConfig(path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4())));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&staged.0)?;
    file.write_all(&data)?;
    file.sync_all()?;
    drop(file);
    let config = LOCAL_CONFIG.read().unwrap();
    if epoch != Config::peer_epoch() || !cache_matches(&config, &server, &owner) {
        return Err(anyhow!("Stale account cache"));
    }
    fs::rename(&staged.0, path)?;
    Ok(())
}

fn load_account_cache<T: serde::de::DeserializeOwned>(kind: &str) -> Option<T> {
    let epoch = Config::peer_epoch();
    let server = Config::server_scope();
    let profile = LOCAL_CONFIG.read().unwrap().profile_for(&server);
    if !profile.starts_with("acct-") {
        return None;
    }
    let path = account_cache_path(kind, &profile);
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > 65 * 1024 * 1024 {
        return None;
    }
    let mut data = Vec::new();
    file.take(65 * 1024 * 1024).read_to_end(&mut data).ok()?;
    let json = decompress(&symmetric_crypt(&data, false).ok()?);
    let owner: CacheOwner = serde_json::from_slice(&json).ok()?;
    let value = serde_json::from_slice(&json).ok()?;
    let config = LOCAL_CONFIG.read().unwrap();
    (epoch == Config::peer_epoch() && cache_matches(&config, &server, &owner)).then_some(value)
}

fn remove_account_cache(kind: &str) {
    let server = Config::server_scope();
    let config = LOCAL_CONFIG.read().unwrap();
    let profile = config.profile_for(&server);
    if profile.starts_with("acct-") {
        fs::remove_file(account_cache_path(kind, &profile)).ok();
    }
}

impl Ab {
    pub fn store(json: String) -> Result<()> {
        store_account_cache("ab", json)
    }

    pub fn load() -> Ab {
        load_account_cache("ab").unwrap_or_default()
    }

    pub fn remove() {
        remove_account_cache("ab");
    }
}

// use default value when field type is wrong
macro_rules! deserialize_default {
    ($func_name:ident, $return_type:ty) => {
        fn $func_name<'de, D>(deserializer: D) -> Result<$return_type, D::Error>
        where
            D: de::Deserializer<'de>,
        {
            Ok(de::Deserialize::deserialize(deserializer).unwrap_or_default())
        }
    };
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct GroupPeer {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub id: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub username: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub hostname: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub platform: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub login_name: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct GroupUser {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub name: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub display_name: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct DeviceGroup {
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub name: String,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Group {
    #[serde(default, deserialize_with = "deserialize_string")]
    pub account_scope: String,
    #[serde(
        default,
        deserialize_with = "deserialize_string",
        skip_serializing_if = "String::is_empty"
    )]
    pub access_token: String,
    #[serde(default, deserialize_with = "deserialize_vec_groupuser")]
    pub users: Vec<GroupUser>,
    #[serde(default, deserialize_with = "deserialize_vec_grouppeer")]
    pub peers: Vec<GroupPeer>,
    #[serde(default, deserialize_with = "deserialize_vec_devicegroup")]
    pub device_groups: Vec<DeviceGroup>,
}

impl Group {
    pub fn store(json: String) {
        let _ = store_account_cache("group", json);
    }

    pub fn load() -> Self {
        load_account_cache("group").unwrap_or_default()
    }

    pub fn remove() {
        remove_account_cache("group");
    }
}

deserialize_default!(deserialize_string, String);
deserialize_default!(deserialize_bool, bool);
deserialize_default!(deserialize_i32, i32);
deserialize_default!(deserialize_vec_u8, Vec<u8>);
deserialize_default!(deserialize_vec_string, Vec<String>);
deserialize_default!(deserialize_server_favorites, HashMap<String, Vec<String>>);
deserialize_default!(deserialize_vec_i32_string_i32, Vec<(i32, String, i32)>);
deserialize_default!(deserialize_vec_discoverypeer, Vec<DiscoveryPeer>);
deserialize_default!(deserialize_vec_abpeer, Vec<AbPeer>);
deserialize_default!(deserialize_vec_abentry, Vec<AbEntry>);
deserialize_default!(deserialize_vec_groupuser, Vec<GroupUser>);
deserialize_default!(deserialize_vec_grouppeer, Vec<GroupPeer>);
deserialize_default!(deserialize_vec_devicegroup, Vec<DeviceGroup>);
deserialize_default!(deserialize_keypair, KeyPair);
deserialize_default!(deserialize_size, Size);
deserialize_default!(deserialize_hashmap_string_string, HashMap<String, String>);
deserialize_default!(deserialize_hashmap_string_bool,  HashMap<String, bool>);
deserialize_default!(deserialize_hashmap_resolutions, HashMap<String, Resolution>);

#[inline]
fn get_or(
    a: &RwLock<HashMap<String, String>>,
    b: &HashMap<String, String>,
    c: &RwLock<HashMap<String, String>>,
    k: &str,
) -> Option<String> {
    a.read()
        .unwrap()
        .get(k)
        .or(b.get(k))
        .or(c.read().unwrap().get(k))
        .cloned()
}

#[inline]
fn is_option_can_save(
    overwrite: &RwLock<HashMap<String, String>>,
    k: &str,
    defaults: &RwLock<HashMap<String, String>>,
    v: &str,
) -> bool {
    if overwrite.read().unwrap().contains_key(k)
        || defaults.read().unwrap().get(k).map_or(false, |x| x == v)
    {
        return false;
    }
    true
}

#[inline]
pub fn is_incoming_only() -> bool {
    HARD_SETTINGS
        .read()
        .unwrap()
        .get("conn-type")
        .map_or(false, |x| x == ("incoming"))
}

#[inline]
pub fn is_outgoing_only() -> bool {
    HARD_SETTINGS
        .read()
        .unwrap()
        .get("conn-type")
        .map_or(false, |x| x == ("outgoing"))
}

#[inline]
fn is_some_hard_opton(name: &str) -> bool {
    HARD_SETTINGS
        .read()
        .unwrap()
        .get(name)
        .map_or(false, |x| x == ("Y"))
}

#[inline]
pub fn is_disable_tcp_listen() -> bool {
    is_some_hard_opton("disable-tcp-listen")
}

#[inline]
pub fn is_disable_settings() -> bool {
    is_some_hard_opton("disable-settings")
}

#[inline]
pub fn is_disable_ab() -> bool {
    is_some_hard_opton("disable-ab")
}

#[inline]
pub fn is_disable_account() -> bool {
    is_some_hard_opton("disable-account")
}

#[inline]
pub fn is_disable_installation() -> bool {
    is_some_hard_opton("disable-installation")
}

// This function must be kept the same as the one in flutter and sciter code.
// flutter: flutter/lib/common.dart -> option2bool()
// sciter: Does not have the function, but it should be kept the same.
pub fn option2bool(option: &str, value: &str) -> bool {
    if option.starts_with("enable-") {
        value != "N"
    } else if option.starts_with("allow-")
        || option == "stop-service"
        || option == keys::OPTION_DIRECT_SERVER
        || option == "force-always-relay"
    {
        value == "Y"
    } else {
        value != "N"
    }
}

pub fn use_ws() -> bool {
    let option = keys::OPTION_ALLOW_WEBSOCKET;
    option2bool(option, &Config::get_option(option))
}

pub fn allow_insecure_tls_fallback() -> bool {
    let option = keys::OPTION_ALLOW_INSECURE_TLS_FALLBACK;
    option2bool(option, &Config::get_option(option))
}

pub mod keys {
    // Only the keys hbb_common itself references.
    pub const OPTION_COLLAPSE_TOOLBAR: &str = "collapse_toolbar";
    pub const OPTION_ZOOM_CURSOR: &str = "zoom-cursor";
    pub const OPTION_ENABLE_FILE_COPY_PASTE: &str = "enable-file-copy-paste";
    pub const OPTION_I444: &str = "i444";
    pub const OPTION_REVERSE_MOUSE_WHEEL: &str = "reverse_mouse_wheel";
    pub const OPTION_SWAP_LEFT_RIGHT_MOUSE: &str = "swap-left-right-mouse";
    pub const OPTION_DISPLAYS_AS_INDIVIDUAL_WINDOWS: &str = "displays_as_individual_windows";
    pub const OPTION_USE_ALL_MY_DISPLAYS_FOR_THE_REMOTE_SESSION: &str =
        "use_all_my_displays_for_the_remote_session";
    pub const OPTION_VIEW_STYLE: &str = "view_style";
    pub const OPTION_KEYBOARD_MODE: &str = "keyboard_mode";
    pub const OPTION_SCROLL_STYLE: &str = "scroll_style";
    pub const OPTION_EDGE_SCROLL_EDGE_THICKNESS: &str = "edge-scroll-edge-thickness";
    pub const OPTION_IMAGE_QUALITY: &str = "image_quality";
    pub const OPTION_CUSTOM_IMAGE_QUALITY: &str = "custom_image_quality";
    pub const OPTION_CUSTOM_FPS: &str = "custom-fps";
    pub const OPTION_CODEC_PREFERENCE: &str = "codec-preference";
    pub const OPTION_LANGUAGE: &str = "lang";
    pub const OPTION_ALLOW_NUMERNIC_ONE_TIME_PASSWORD: &str = "allow-numeric-one-time-password";
    pub const OPTION_DIRECT_SERVER: &str = "direct-server";
    pub const OPTION_ALLOW_WEBSOCKET: &str = "allow-websocket";
    pub const OPTION_ALLOW_WAYLAND_KEYBOARD: &str = "allow-wayland-keyboard";
    pub const OPTION_WEBSOCKET_PORT: &str = "websocket-port";
    pub const OPTION_TRACKPAD_SPEED: &str = "trackpad-speed";
    pub const OPTION_REGISTER_DEVICE: &str = "register-device";
    pub const OPTION_RELAY_SERVER: &str = "relay-server";
    pub const OPTION_ICE_SERVERS: &str = "ice-servers";
    pub const OPTION_ALLOW_INSECURE_TLS_FALLBACK: &str = "allow-insecure-tls-fallback";
    pub const OPTION_ALLOW_WEBRTC_CC: &str = "allow-webrtc-congestion-control";
    pub const OPTION_ALLOW_HOSTNAME_AS_ID: &str = "allow-hostname-as-id";
    pub const OPTION_DISABLE_CHANGE_PERMANENT_PASSWORD: &str = "disable-change-permanent-password";
    pub const OPTION_DISABLE_CHANGE_ID: &str = "disable-change-id";
    pub const OPTION_DISABLE_UNLOCK_PIN: &str = "disable-unlock-pin";

    // proxy settings
    // The following options are not real keys, they are just used for custom client advanced settings.
    // The real keys are in Config2::socks.
    pub const OPTION_PROXY_URL: &str = "proxy-url";
    pub const OPTION_PROXY_USERNAME: &str = "proxy-username";
    pub const OPTION_PROXY_PASSWORD: &str = "proxy-password";
}

pub fn common_load<
    T: serde::Serialize + serde::de::DeserializeOwned + Default + std::fmt::Debug,
>(
    suffix: &str,
) -> T {
    Config::load_::<T>(suffix)
}

pub fn common_store<T: serde::Serialize>(config: &T, suffix: &str) {
    Config::store_(config, suffix);
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct Status {
    #[serde(default, deserialize_with = "deserialize_hashmap_string_string")]
    values: HashMap<String, String>,
}

impl Status {
    fn load() -> Status {
        Config::load_::<Status>("_status")
    }

    fn store(&self) {
        Config::store_(self, "_status");
    }

    pub fn get(k: &str) -> String {
        STATUS
            .read()
            .unwrap()
            .values
            .get(k)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set(k: &str, v: String) {
        if Self::get(k) == v {
            return;
        }

        let mut st = STATUS.write().unwrap();
        st.values.insert(k.to_owned(), v);
        st.store();
    }
}

#[cfg(test)]
mod tests {
    use super::{permanent_password::PERMANENT_PASSWORD_ENC_VERSION, *};

    #[test]
    fn server_remote_ids_round_trip_with_local_settings() {
        // Exercise the production confy serializer, not the newer direct toml dependency.
        let file = StagedConfig(std::env::temp_dir().join(format!(
            "idesk-local-{}.toml", uuid::Uuid::new_v4()
        )));
        let mut local = LocalConfig::default();
        local.kb_layout_type = "layout".into();
        local.fav.push("123456@host".into());
        local.options.insert("theme".into(), "dark".into());
        for scope in ["server-a", "server-b"] {
            local.server_remote_ids.insert(scope.into(), "123456".into());
            local.server_favorites.insert(scope.into(), vec!["654321".into()]);
        }
        store_path(file.0.clone(), &local).unwrap();
        let saved: LocalConfig = confy::load_path(&file.0).unwrap();
        assert_eq!(saved.server_remote_ids, local.server_remote_ids);
        assert_eq!(saved.server_favorites, local.server_favorites);
        assert_eq!(saved.options, local.options);
        assert_eq!(saved.fav, local.fav);
        assert_eq!(saved.kb_layout_type, local.kb_layout_type);
    }

    #[test]
    fn last_remote_id_never_adopts_unscoped_numbers() {
        let mut local = LocalConfig::default();
        local.remote_id = "999999".into();
        assert!(local.remote_id_for("a").is_empty());
        local.server_remote_ids.insert("a".into(), "111111".into());
        assert!(local.remote_id_for("b").is_empty());
        local.server_remote_ids.insert("b".into(), "222222".into());
        assert_eq!(local.remote_id_for("a"), "111111");
        assert_eq!(local.remote_id_for("b"), "222222");
        local.remote_id = "123456@host".into();
        assert_eq!(local.remote_id_for("c"), "123456@host");
        assert!(local.remote_id_for("").is_empty());
    }

    #[test]
    fn peer_history_uses_effective_server_identity() {
        let scope = |host: &str, api: &str, key: &str| {
            PeerScope(Config::peer_scope_for(&HashMap::from([
                ("custom-rendezvous-server".into(), host.to_owned()),
                ("api-server".into(), api.to_owned()),
                ("key".into(), key.to_owned()),
            ])))
        };
        let a = scope("a.invalid", "", "one");
        let b = scope("b.invalid", "", "one");
        assert_eq!(a, scope("A.invalid:21116", "", "one"));
        assert_eq!(a, scope("A.invalid:21116", "http://a.invalid:21114/", "one"));
        assert_ne!(a, scope("a.invalid", "", "two"));
        assert_ne!(a, scope("a.invalid", "https://api.invalid", "one"));
        assert_ne!(a.path("1234567890"), b.path("1234567890"));
        assert_ne!(a.path("1234567890"), Config::path("peers/1234567890.toml"));
        for id in ["1234567890@a.invalid", "192.0.2.1", "host.invalid:21218"] {
            assert!(!PeerScope::is_server_id(id));
            assert_eq!(a.path(id), b.path(id));
        }
    }

    #[test]
    fn favorites_keep_unowned_ids_and_share_only_explicit_destinations() {
        let mut local: LocalConfig = toml::from_str(
            r#"fav = ["100", "192.0.2.1", "101@a.invalid", "host.invalid:21218"]"#,
        ).unwrap();
        let explicit = vec!["192.0.2.1", "101@a.invalid", "host.invalid:21218"];
        assert_eq!(local.favorites_for("a"), explicit);
        let mut saved = local.favorites_for("a");
        saved.push("100".into());
        saved.push("custom-id".into());
        local.replace_favorites("a", saved);
        assert_eq!(local.favorites_for("b"), explicit);
        local.replace_favorites("b", vec!["100".into(), "192.0.2.1".into()]);
        let mut reloaded: LocalConfig = toml::from_str(&toml::to_string(&local).unwrap()).unwrap();
        assert_eq!(reloaded.favorites_for("b"), ["100", "192.0.2.1"]);
        reloaded.replace_favorites("b", vec!["192.0.2.1".into()]);
        assert_eq!(reloaded.favorites_for("b"), ["192.0.2.1"]);
        assert_eq!(reloaded.favorites_for("a"), ["100", "custom-id", "192.0.2.1"]);
        assert_eq!(reloaded.fav, ["100", "192.0.2.1"]);
    }

    #[test]
    fn address_book_cache_keeps_explicit_kind_and_relay_preference() {
        let legacy: AbEntry = serde_json::from_str(r#"{"name":"My address book"}"#).unwrap();
        assert!(legacy.personal());
        let shared: AbEntry = serde_json::from_str(
            r#"{"name":"My address book","personal":false,"peers":[{"forceAlwaysRelay":"Y"}]}"#,
        ).unwrap();
        let stored = serde_json::to_string(&shared).unwrap();
        let reloaded: AbEntry = serde_json::from_str(&stored).unwrap();
        assert!(!reloaded.personal());
        assert_eq!(reloaded.peers[0].force_always_relay, "Y");
    }

    #[test]
    fn late_peer_write_stays_on_its_original_server() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = format!("scope-test-{}", rand::random::<u64>());
        let a = PeerScope("test-a".into());
        let b = PeerScope("test-b".into());
        let mut first = PeerConfig::load_in(&id, &a);
        let mut second = PeerConfig::load_in(&id, &b);
        second.password = vec![2; 32];
        second.store(&id);
        first.password = vec![1; 32];
        first.store(&id);
        assert_eq!(PeerConfig::load_in(&id, &a).password, first.password);
        assert_eq!(PeerConfig::load_in(&id, &b).password, second.password);
        assert!(PeerConfig::remove_in(&id, &a));
        assert!(!a.path(&id).exists());
        assert!(!RemovedPeerRevision::path(&a.path(&id)).exists());
        assert_eq!(PeerConfig::load_in(&id, &b).password, second.password);
        fs::remove_file(b.path(&id)).unwrap();
    }

    #[test]
    fn card_edits_preserve_other_fields_and_only_publish_commits() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = format!("card-test-{}", rand::random::<u64>());
        let scope = PeerScope("card-test".into());
        let path = scope.path(&id);
        let mut cfg = PeerConfig::load_in(&id, &scope);
        cfg.password = vec![3; 32];
        cfg.try_store(&id).unwrap();
        PeerConfig::set_trusted_device_in(&id, &scope, "grant".into(), Default::default()).unwrap();
        let rdp = [("rdp_port", "3390"), ("rdp_username", "test"), ("rdp_password", "example")];
        PeerConfig::set_options_in(&id, &scope, &rdp).unwrap();
        assert!(NEW_STORED_PEER_CONFIG.lock().unwrap().remove(&(scope.0.clone(), id.clone())));
        let saved = PeerConfig::load_in(&id, &scope);
        for (key, value) in rdp {
            assert_eq!(saved.options[key], value);
        }
        assert_eq!(saved.password, cfg.password);
        assert_eq!(PeerConfig::get_trusted_device_in(&id, &scope).unwrap(), "grant");
        let before = fs::read(&path).unwrap();
        let oversize = "x".repeat(ENCRYPT_MAX_LEN + 1);
        let invalid = [("rdp_port", "4000"), ("rdp_password", oversize.as_str())];
        assert!(PeerConfig::set_options_in(&id, &scope, &invalid).is_err());
        let permissions = fs::metadata(&path).unwrap().permissions();
        let mut readonly = permissions.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly).unwrap();
        let clear = PeerConfig::forget_password_in(&id, &scope);
        fs::set_permissions(&path, permissions).unwrap();
        assert!(clear.is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::write(&path, "invalid = [").unwrap();
        assert!(PeerConfig::set_options_in(&id, &scope, &[("alias", "other")]).is_err());
        assert!(PeerConfig::forget_password_in(&id, &scope).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "invalid = [");
        assert!(!NEW_STORED_PEER_CONFIG.lock().unwrap().contains(&(scope.0.clone(), id.clone())));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn forgotten_password_rejects_stale_snapshots_only_in_its_scope() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = format!("forget-test-{}", rand::random::<u64>());
        let a = PeerScope("forget-a".into());
        let b = PeerScope("forget-b".into());
        let mut old = PeerConfig::load_in(&id, &a);
        old.password = vec![1; 32];
        old.password_sync_tag = "previous".into();
        old.try_store(&id).unwrap();
        assert_eq!(PeerConfig::load_in(&id, &a).password_sync_tag, "previous");
        let mut other = PeerConfig::load_in(&id, &b);
        other.password = vec![2; 32];
        other.try_store(&id).unwrap();
        PeerConfig::forget_password_in(&id, &a).unwrap();
        NEW_STORED_PEER_CONFIG.lock().unwrap().remove(&(a.0.clone(), id.clone()));
        assert!(old.try_store(&id).is_err());
        assert!(!NEW_STORED_PEER_CONFIG.lock().unwrap().contains(&(a.0.clone(), id.clone())));
        let mut fresh = PeerConfig::load_in(&id, &a);
        assert!(fresh.password.is_empty());
        assert!(fresh.password_sync_tag.is_empty());
        assert_ne!(fresh.password_revision, old.password_revision);
        fresh.password = vec![3; 32];
        fresh.try_store(&id).unwrap();
        assert!(old.try_store(&id).is_err());
        assert_eq!(PeerConfig::load_in(&id, &a).password, fresh.password);
        assert_eq!(PeerConfig::load_in(&id, &b).password, other.password);
        fs::remove_file(a.path(&id)).unwrap();
        fs::remove_file(b.path(&id)).unwrap();
    }

    #[test]
    fn removing_a_forgotten_peer_retains_only_its_scoped_revision() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = format!("remove-test-{}", rand::random::<u64>());
        let a = PeerScope("removed-a".into());
        let b = PeerScope("removed-b".into());
        let path = a.path(&id);
        let marker = RemovedPeerRevision::path(&path);
        let mut original = PeerConfig::load_in(&id, &a);
        original.password = vec![1; 32];
        original.options.insert("alias".into(), "old name".into());
        original.try_store(&id).unwrap();
        PeerConfig::forget_password_in(&id, &a).unwrap();
        let cleared = PeerConfig::load_in(&id, &a);

        // No way to save the counter: keep the original record intact.
        fs::create_dir(&marker).unwrap();
        assert!(!PeerConfig::remove_in(&id, &a));
        assert!(path.is_file());
        fs::remove_dir(&marker).unwrap();
        assert!(PeerConfig::remove_in(&id, &a));
        assert!(PeerConfig::remove_in(&id, &a));
        assert!(!path.exists());
        assert!(!marker.file_name().unwrap().to_string_lossy().contains(&id));
        let data = fs::read_to_string(&marker).unwrap();
        assert_eq!(data.trim(), "password_revision = 2");
        let removed = PeerConfig::load_in(&id, &a);
        assert!(removed.password.is_empty());
        assert_ne!(removed.options.get("alias").map(String::as_str), Some("old name"));
        assert!(removed.password_revision > cleared.password_revision);
        assert_eq!(PeerConfig::load_in(&id, &b).password_revision, 0);
        assert!(original.try_store(&id).is_err());
        assert!(cleared.try_store(&id).is_err());

        fs::write(&marker, "invalid = [").unwrap();
        assert_ne!(PeerConfig::load_in(&id, &a).password_revision, 0);
        assert!(original.try_store(&id).is_err());
        fs::write(&marker, data).unwrap();
        PeerConfig::set_options_in(&id, &a, &[("alias", "new name")]).unwrap();
        assert!(!marker.exists());
        assert_eq!(PeerConfig::load_in(&id, &a).password_revision, removed.password_revision);
        assert!(original.try_store(&id).is_err());

        // The trusted-device path can be the first write of a new session.
        assert!(PeerConfig::remove_in(&id, &a));
        PeerConfig::set_trusted_device_in(&id, &a, "grant".into(), Default::default()).unwrap();
        assert!(!marker.exists());
        let mut fresh = PeerConfig::load_in(&id, &a);
        assert!(fresh.password_revision > removed.password_revision);
        fresh.password = vec![3; 32];
        fresh.try_store(&id).unwrap();
        assert!(removed.try_store(&id).is_err());
        assert_eq!(PeerConfig::load_in(&id, &a).password, fresh.password);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn wayland_consent_follows_the_session_and_only_caches_successful_writes() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let id = format!("wayland-test-{}", rand::random::<u64>());
        let a = PeerScope("test-a".into());
        let b = PeerScope("test-b".into());
        let mut first = PeerConfig::load_in(&id, &a);
        let mut second = PeerConfig::load_in(&id, &b);
        let key = keys::OPTION_ALLOW_WAYLAND_KEYBOARD;
        PeerConfig::set_trusted_device_in(&id, &a, "token".into(), Default::default()).unwrap();
        first.set_wayland_keyboard_consent(&id, true).unwrap();
        assert_eq!(first.options[key], "Y");
        assert_eq!(PeerConfig::load_in(&id, &a).options[key], "Y");
        assert!(!PeerConfig::load_in(&id, &b).options.contains_key(key));
        second.set_wayland_keyboard_consent(&id, true).unwrap();
        first.set_wayland_keyboard_consent(&id, false).unwrap();
        assert!(!first.options.contains_key(key));
        assert!(!PeerConfig::load_in(&id, &a).options.contains_key(key));
        assert_eq!(PeerConfig::get_trusted_device_in(&id, &a).unwrap(), "token");
        assert_eq!(PeerConfig::load_in(&id, &b).options[key], "Y");
        fs::write(b.path(&id), "invalid = [").unwrap();
        assert!(second.set_wayland_keyboard_consent(&id, false).is_err());
        assert_eq!(second.options[key], "Y");
        assert_eq!(fs::read_to_string(b.path(&id)).unwrap(), "invalid = [");
        fs::remove_file(a.path(&id)).unwrap();
        fs::remove_file(b.path(&id)).unwrap();
    }

    fn test_profile(server: &str, uid: &str, token: &str) -> LocalConfig {
        let mut config = LocalConfig::default();
        config.options.insert("account-scope".into(), "issuer".into());
        config.options.insert("account-server".into(), server.into());
        config.options.insert("access_token".into(), token.into());
        config.options.insert("user_info".into(),
            serde_json::json!({"name": "same-name", "account_uid": uid}).to_string());
        config
    }

    #[test]
    fn bundled_key_is_part_of_the_account_scope() {
        let mut options = HashMap::from([
            ("custom-rendezvous-server".to_owned(), RENDEZVOUS_SERVERS[0].to_owned()),
            ("api-server".to_owned(), API_SERVER.to_owned()),
        ]);
        let original = Config::server_scope_for(&options);
        options.insert("key".into(), RS_PUB_KEY.to_owned());
        assert_eq!(original, Config::server_scope_for(&options));
        options.insert("key".into(), format!("{RS_PUB_KEY}-changed"));
        assert_ne!(original, Config::server_scope_for(&options));
    }

    #[test]
    fn profile_is_stable_for_an_identity_but_never_based_on_a_display_name() {
        let id = uuid::Uuid::new_v4().to_string();
        let a = test_profile("root", &id, "first");
        let personal = a.profile_for("root");
        assert!(personal.starts_with("acct-"));
        assert_eq!(personal, test_profile("root", &id.to_uppercase(), "second").profile_for("root"));
        assert_ne!(personal, test_profile("other", &id, "first").profile_for("other"));
        assert_eq!(a.profile_for("other"), "other");
        assert_ne!(personal, test_profile("root", &uuid::Uuid::new_v4().to_string(), "first").profile_for("root"));
        assert_ne!(test_profile("root", "", "first").profile_for("root"),
                   test_profile("root", "", "second").profile_for("root"));
        let mut logged_out = a.clone();
        logged_out.options.remove("access_token");
        assert_eq!(logged_out.profile_for("root"), "root");
        let owner = CacheOwner { account_scope: "issuer".into(), access_token: "first".into() };
        assert!(cache_matches(&a, "root", &owner));
        assert!(!cache_matches(&a, "other", &owner));
        assert!(!cache_matches(&logged_out, "root", &owner));
        assert!(!cache_matches(&test_profile("root", &id, "second"), "root", &owner));
    }

    #[test]
    fn account_switch_isolates_passwords_cards_and_explicit_destinations_from_anonymous() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let server = uuid::Uuid::new_v4().to_string();
        let mut local = test_profile(&server, &uuid::Uuid::new_v4().to_string(), "a");
        let a = PeerScope(local.profile_for(&server));
        let b = PeerScope(test_profile(&server, &uuid::Uuid::new_v4().to_string(), "b").profile_for(&server));
        let anonymous = PeerScope(server);
        let id = format!("account-test-{}", uuid::Uuid::new_v4());
        local.remote_id = "192.0.2.7".into();
        local.fav = vec![local.remote_id.clone()];
        local.replace_favorites(a.as_str(), vec![id.clone(), "192.0.2.8".into()]);
        local.server_remote_ids.insert(a.as_str().into(), id.clone());
        assert!(local.favorites_for(b.as_str()).is_empty());
        assert!(local.remote_id_for(b.as_str()).is_empty());
        assert_eq!(local.favorites_for(anonymous.as_str()), ["192.0.2.7"]);
        assert_eq!(local.remote_id_for(anonymous.as_str()), "192.0.2.7");
        assert_eq!(local.favorites_for(a.as_str()), [id.as_str(), "192.0.2.8"]);
        for peer in [id.as_str(), "192.0.2.1", "host.invalid:21218", "123@a.invalid"] {
            assert_ne!(a.path(peer), b.path(peer));
            assert_ne!(a.path(peer), anonymous.path(peer));
        }
        let mut first = PeerConfig::load_in(&id, &a);
        first.password = vec![42; 32];
        first.options.insert("alias".into(), "private".into());
        first.store(&id);
        for profile in [&b, &anonymous] {
            let other = PeerConfig::load_in(&id, profile);
            assert!(other.password.is_empty() && !other.options.contains_key("alias"));
        }
        assert_eq!(PeerConfig::load_in(&id, &a).password, first.password);
        fs::remove_file(a.path(&id)).unwrap();
    }

    #[test]
    fn failed_logout_is_retryable_and_does_not_revoke_a_replacement() {
        let mut current = LocalConfig::default();
        current.options.insert("access_token".into(), "original".into());
        let mut disk = current.clone();
        disk.options.insert("user_info".into(), "refreshed".into());
        let error = current.clear_persisted_login(disk.clone(), |next, previous| {
            assert!(!next.options.contains_key("access_token"));
            assert_eq!(previous.options["user_info"], "refreshed");
            Err(anyhow::anyhow!("read-only"))
        });
        assert!(error.is_err());
        assert_eq!(current.options["access_token"], "original");
        let mut other = current.clone();
        other.options.insert("access_token".into(), "replacement".into());
        let mut stale = current.clone();
        assert_eq!(stale.clear_persisted_login(other, |_, _| panic!("newer login")).unwrap().1, "");
        assert_eq!(current.clear_persisted_login(disk, |_, _| Ok(())).unwrap().1, "original");
        assert!(!current.options.contains_key("access_token"));
    }

    #[test]
    fn local_account_requires_a_matching_issuer_and_a_token() {
        let mut cfg = LocalConfig::default();
        cfg.options.insert("access_token".into(), "example".into());
        // A legacy token cannot be attributed to the server of a new build.
        assert!(!cfg.account_matches("server-a"));
        cfg.options.insert("account-scope".into(), "server-a".into());
        assert!(cfg.account_matches("server-a"));
        assert!(!cfg.account_matches("server-b"));
        assert!(!cfg.account_matches(""));
        cfg.options.remove("access_token");
        assert!(!cfg.account_matches("server-a"));
    }

    #[test]
    fn rendezvous_cache_stays_within_the_current_server_list() {
        let custom = "custom.invalid:32116";
        let bundled = RENDEZVOUS_SERVERS[0];
        assert_eq!(
            Config::select_rendezvous_server(&[custom.into()], bundled),
            custom
        );
        assert_eq!(
            Config::select_rendezvous_server(&[bundled.into()], custom),
            crate::socket_client::check_port(bundled, RENDEZVOUS_PORT)
        );
        let pool = ["first.invalid".into(), "second.invalid".into()];
        assert_eq!(
            Config::select_rendezvous_server(&pool, custom),
            "first.invalid:21116"
        );
        assert_eq!(
            Config::select_rendezvous_server(&pool, "SECOND.invalid:21116"),
            "second.invalid:21116"
        );
    }

    static CONFIG_STATE_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct ConfigStateTestGuard {
        original_config: Config,
        original_hard_settings: HashMap<String, String>,
    }

    struct ConfigFileRestoreGuard {
        path: PathBuf,
        original_content: Option<Vec<u8>>,
    }

    impl ConfigStateTestGuard {
        fn new(config: Config, hard_settings: HashMap<String, String>) -> Self {
            let original_config = Config::get();
            let original_hard_settings = HARD_SETTINGS.read().unwrap().clone();
            *CONFIG.write().unwrap() = config;
            *HARD_SETTINGS.write().unwrap() = hard_settings;
            Self {
                original_config,
                original_hard_settings,
            }
        }
    }

    impl Drop for ConfigStateTestGuard {
        fn drop(&mut self) {
            *CONFIG.write().unwrap() = self.original_config.clone();
            *HARD_SETTINGS.write().unwrap() = self.original_hard_settings.clone();
        }
    }

    impl ConfigFileRestoreGuard {
        fn new(path: PathBuf) -> Self {
            let original_content = fs::read(&path).ok();
            Self {
                path,
                original_content,
            }
        }
    }

    impl Drop for ConfigFileRestoreGuard {
        fn drop(&mut self) {
            if let Some(content) = &self.original_content {
                if let Some(parent) = self.path.parent() {
                    fs::create_dir_all(parent).ok();
                }
                fs::write(&self.path, content).ok();
            } else {
                fs::remove_file(&self.path).ok();
            }
        }
    }

    fn with_config_and_hard_settings<R>(
        config: Config,
        hard_settings: HashMap<String, String>,
        test: impl FnOnce() -> R,
    ) -> R {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let _state_guard = ConfigStateTestGuard::new(config, hard_settings);
        test()
    }

    #[test]
    fn automatic_ids_are_stable_until_a_collision() {
        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            let _restore = ConfigFileRestoreGuard::new(Config::file());
            let initial = Config::get_id();
            assert_eq!(initial.len(), 10);
            assert!(initial.bytes().all(|b| b.is_ascii_digit()));
            assert_eq!(Config::get_id(), initial);
            Config::set_key_confirmed(true);
            Config::set_host_key_confirmed("test", true);
            let stale = Config::get();
            Config::update_id();
            let next = Config::get_id();
            assert_ne!(next, initial);
            assert_eq!(next.len(), 10);
            assert!(next.bytes().all(|b| b.is_ascii_digit()));
            assert!(!Config::get_key_confirmed());
            assert!(!Config::get_host_key_confirmed("test"));
            assert!(Config::set_from_ipc(stale).is_err());
            assert_eq!(Config::get_id(), next);
        });
    }

    #[test]
    fn installation_carries_a_saved_identity_only_into_a_new_profile() {
        let mut source = Config::default();
        source.key_pair = (vec![1], vec![2]);
        source.id = "workstation".into();
        assert!(source.clone().for_install_import(&Config::default()).is_none());
        source.id.clear();
        source.enc_id =
            encrypt_str_or_original("1234567890", PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        assert_eq!(
            source.clone().for_install_import(&Config::default()).unwrap(),
            source
        );
        let mut installed = Config::default();
        installed.enc_id = "existing".into();
        assert_eq!(source.clone().for_install_import(&installed).unwrap(), installed);
        installed.enc_id.clear();
        installed.id = "legacy-name".into();
        installed.key_pair = (vec![3], vec![4]);
        installed.key_confirmed = true;
        let imported = source.for_install_import(&installed).unwrap();
        assert_eq!(imported, installed);
    }

    #[test]
    fn test_serialize() {
        let cfg: Config = Default::default();
        let res = toml::to_string_pretty(&cfg);
        assert!(res.is_ok());
        let cfg: PeerConfig = Default::default();
        let res = toml::to_string_pretty(&cfg);
        assert!(res.is_ok());
    }

    #[test]
    fn test_hbbs_00_hashed_preset_password_storage_matches_plain_with_salt() {
        let salt = "salt123";
        let h1 = compute_permanent_password_h1("p@ssw0rd", salt);
        let storage = "00".to_owned() + &base64::encode(h1, base64::Variant::Original);
        let hard_settings = HashMap::from([
            ("password".to_owned(), storage),
            ("salt".to_owned(), salt.to_owned()),
        ]);

        with_config_and_hard_settings(Config::default(), hard_settings, || {
            assert!(Config::has_permanent_password());
            assert!(Config::has_usable_preset_password());
            assert!(Config::is_using_preset_password());
            assert_eq!(Config::get_effective_permanent_password_salt(), salt);
        });
    }

    #[test]
    fn test_legacy_plain_preset_password_with_00_hash_shape_without_salt_keeps_old_behavior() {
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        let storage = "00".to_owned() + &base64::encode(h1, base64::Variant::Original);
        let hard_settings = HashMap::from([("password".to_owned(), storage.clone())]);

        let mut config = Config::default();
        config.salt = "local1".to_owned();

        with_config_and_hard_settings(config, hard_settings, || {
            assert!(Config::has_permanent_password());
            assert!(Config::has_usable_preset_password());
            assert!(Config::is_using_preset_password());
            assert_eq!(Config::get_effective_permanent_password_salt(), "local1");
        });
    }

    #[test]
    fn test_local_hashed_permanent_password_without_salt_is_not_reported_as_set() {
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        let mut config = Config::default();
        config.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();

        with_config_and_hard_settings(config, HashMap::new(), || {
            assert!(!Config::has_permanent_password());
            assert!(!Config::has_local_permanent_password());
            assert!(!Config::is_using_preset_password());
        });
    }

    #[test]
    fn test_invalid_local_hashed_password_does_not_generate_effective_salt() {
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        let mut config = Config::default();
        config.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();

        with_config_and_hard_settings(config, HashMap::new(), || {
            assert_eq!(Config::get_effective_permanent_password_salt(), "");
            assert_eq!(
                Config::get_local_permanent_password_storage_and_salt().1,
                ""
            );
        });
    }

    #[test]
    fn test_legacy_plain_preset_password_uses_local_salt_for_challenge() {
        let mut config = Config::default();
        config.salt = "local1".to_owned();
        let hard_settings = HashMap::from([("password".to_owned(), "legacy-password".to_owned())]);

        with_config_and_hard_settings(config, hard_settings, || {
            assert_eq!(Config::get_effective_permanent_password_salt(), "local1");
            assert!(Config::has_permanent_password());
            assert!(Config::is_using_preset_password());
        });
    }

    #[test]
    fn test_malformed_preset_password_with_salt_is_not_usable() {
        for storage in ["01secret", "00not-a-valid-hash"] {
            let hard_settings = HashMap::from([
                ("password".to_owned(), storage.to_owned()),
                ("salt".to_owned(), "preset-salt".to_owned()),
            ]);

            with_config_and_hard_settings(Config::default(), hard_settings, || {
                assert_eq!(Config::get_effective_permanent_password_salt(), "");
                assert_eq!(
                    Config::get_local_permanent_password_storage_and_salt().1,
                    ""
                );
                assert!(!Config::has_permanent_password());
                assert!(!Config::is_using_preset_password());
            });
        }
    }

    #[test]
    fn test_validate_or_decrypt_keeps_plaintext_permanent_password_unchanged() {
        let mut cfg = Config::default();
        cfg.password = "p@ssw0rd".to_owned();
        cfg.salt = "".to_owned();
        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();
        assert_eq!(cfg.password, "p@ssw0rd");
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_validate_or_decrypt_decrypts_00_permanent_password_without_forcing_store() {
        let mut cfg = Config::default();
        let legacy_storage =
            encrypt_str_or_original("legacy-secret", PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        cfg.password = legacy_storage;
        cfg.salt = "".to_owned();
        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();
        assert_eq!(cfg.password, "legacy-secret");
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_validate_or_decrypt_rejects_corrupted_00_permanent_password_storage() {
        let legacy_storage =
            encrypt_str_or_original("legacy-secret", PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        let mut invalid_payload = base64::decode(
            &legacy_storage.as_bytes()[PASSWORD_ENC_VERSION.len()..],
            base64::Variant::Original,
        )
        .unwrap();
        *invalid_payload.last_mut().unwrap() ^= 1;

        let mut cfg = Config::default();
        cfg.password = PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(invalid_payload, base64::Variant::Original);
        cfg.salt = "salt123".to_owned();

        assert!(Config::validate_or_decrypt_permanent_password_storage(&mut cfg).is_err());
    }

    #[test]
    fn test_validate_or_decrypt_rejects_encrypted_hashed_permanent_password_without_salt() {
        let mut cfg = Config::default();
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        cfg.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        let original_password = cfg.password.clone();

        assert!(Config::validate_or_decrypt_permanent_password_storage(&mut cfg).is_err());
        assert_eq!(cfg.password, original_password);
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_set_does_not_validate_or_decrypt_permanent_password_storage_in_memory() {
        let mut cfg = Config::default();
        let invalid_payload =
            crate::password_security::symmetric_crypt(b"not-a-hash", true).unwrap();
        let invalid_storage = PERMANENT_PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(invalid_payload, base64::Variant::Original);
        cfg.password = invalid_storage.clone();
        cfg.id = "123456789".to_owned();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let updated = Config::get();
            assert_eq!(updated.password, invalid_storage);
            assert!(updated.salt.is_empty());
            assert_eq!(updated.id, "123456789");
        });
    }

    #[test]
    fn test_store_keeps_existing_enc_id_when_id_is_unchanged() {
        let mut cfg = Config::default();
        cfg.id = "123456789".to_owned();
        cfg.enc_id = encrypt_str_or_original(&cfg.id, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        let original_enc_id = cfg.enc_id.clone();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            assert_eq!(Config::load().enc_id, original_enc_id);
            assert_eq!(Config::get().id, "123456789");
        });
    }

    #[test]
    fn test_store_rewrites_enc_id_when_id_changes() {
        let original_id = "123456789";
        let updated_id = "987654321";
        let mut cfg = Config::default();
        cfg.id = updated_id.to_owned();
        let original_enc_id =
            encrypt_str_or_original(original_id, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        cfg.enc_id = original_enc_id.clone();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let stored = Config::load().enc_id;
            let (stored_id, encrypted, _) = decrypt_str_or_original(&stored, PASSWORD_ENC_VERSION);
            assert_ne!(stored, original_enc_id);
            assert!(encrypted);
            assert_eq!(stored_id, updated_id);
            assert_eq!(Config::get().id, updated_id);
        });
    }

    #[test]
    fn server_settings_are_published_only_after_a_successful_replace() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("idesk-settings-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("settings.toml");
        let mut current = Config2::default();
        current
            .options
            .insert("api-server".into(), "https://old.invalid".into());
        let original = current.clone();
        let mut next = current.clone();
        next.options
            .insert("api-server".into(), "https://new.invalid".into());
        next.trusted_devices_v2 = Some(toml::Value::String("stale".into()));

        // Never turn an unreadable file into an empty set of credentials.
        let damaged = b"[options";
        fs::write(&path, damaged).unwrap();
        assert!(current.apply(next.clone(), &path).is_err());
        assert_eq!(current, original);
        assert_eq!(fs::read(&path).unwrap(), damaged.as_slice());

        let mut saved = original.clone();
        saved.trusted_devices_v2 = Some(toml::Value::String("newer-grant".into()));
        store_path(path.clone(), &saved).unwrap();
        let saved_bytes = fs::read(&path).unwrap();
        let permissions = fs::metadata(&path).unwrap().permissions();
        let mut read_only = permissions.clone();
        read_only.set_readonly(true);
        fs::set_permissions(&path, read_only).unwrap();
        assert!(!current.apply(original.clone(), &path).unwrap());
        assert!(current.apply(next.clone(), &path).is_err());
        fs::set_permissions(&path, permissions).unwrap();
        assert_eq!(current, original);
        assert_eq!(fs::read(&path).unwrap(), saved_bytes);

        // Dropping an uncommitted probe must leave no files or visible changes.
        drop(next.clone().stage(&path).unwrap());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read(&path).unwrap(), saved_bytes);
        assert!(current.apply(next.clone(), &path).unwrap());
        let reloaded = try_load_path::<Config2>(path.clone()).unwrap();
        assert_eq!(current.options, next.options);
        assert_eq!(current.trusted_devices_v2, saved.trusted_devices_v2);
        assert_eq!(reloaded.options, next.options);
        assert_eq!(reloaded.trusted_devices_v2, saved.trusted_devices_v2);
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn test_config2_store_keeps_existing_unlock_pin_when_pin_is_unchanged() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let _file_guard = ConfigFileRestoreGuard::new(Config::file_("2"));
        let pin = "123456";
        let original_unlock_pin =
            encrypt_str_or_original(pin, PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);
        let mut cfg = Config2 {
            unlock_pin: original_unlock_pin.clone(),
            ..Default::default()
        };
        Config::store_(&cfg, "2");
        let (unlock_pin, decrypted, _) =
            decrypt_str_or_original(&cfg.unlock_pin, PASSWORD_ENC_VERSION);
        assert!(decrypted);
        cfg.unlock_pin = unlock_pin;
        cfg.nat_type = 1;

        cfg.store();

        let stored = Config::load_::<Config2>("2");
        assert_eq!(stored.unlock_pin, original_unlock_pin);
    }

    #[test]
    fn test_set_does_not_convert_plaintext_permanent_password_to_storage_format_in_memory() {
        let mut cfg = Config::default();
        cfg.password = "legacy-secret".to_owned();
        cfg.salt = "".to_owned();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let updated = Config::get();
            assert!(!updated.password.starts_with(PASSWORD_ENC_VERSION));
            assert_eq!(updated.password, "legacy-secret");
            assert!(updated.salt.is_empty());
        });
    }

    #[test]
    fn test_set_keeps_plaintext_permanent_password_with_current_prefix_in_memory() {
        let mut cfg = Config::default();
        cfg.password = "01legacy-secret".to_owned();
        cfg.salt = "".to_owned();

        with_config_and_hard_settings(Config::default(), HashMap::new(), || {
            assert!(Config::set(cfg));

            let updated = Config::get();
            assert_eq!(updated.password, "01legacy-secret");
            assert!(updated.salt.is_empty());
        });
    }

    #[test]
    fn test_validate_or_decrypt_keeps_plaintext_permanent_password_with_current_prefix_and_long_base64(
    ) {
        let mut cfg = Config::default();
        let plain = "01".to_owned() + &base64::encode([42u8; 24], base64::Variant::Original);
        cfg.password = plain.clone();
        cfg.salt = "".to_owned();

        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();
        assert_eq!(cfg.password, plain);
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_permanent_password_sync_treats_same_encrypted_hash_as_unchanged() {
        let mut cfg = Config::default();
        cfg.salt = "salt123".to_owned();
        let h1 = compute_permanent_password_h1("p@ssw0rd", &cfg.salt);
        let encrypted_hash_storage =
            encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        cfg.password = encrypted_hash_storage.clone();
        Config::validate_or_decrypt_permanent_password_storage(&mut cfg).unwrap();

        assert!(!Config::apply_permanent_password_storage_for_sync(
            &mut cfg,
            &encrypted_hash_storage,
            "salt123"
        )
        .unwrap());
    }

    #[test]
    fn test_permanent_password_sync_stores_incoming_encrypted_hash_when_local_empty() {
        let salt = "salt123";
        let h1 = compute_permanent_password_h1("p@ssw0rd", salt);
        let incoming = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        let mut cfg = Config::default();

        assert!(
            Config::apply_permanent_password_storage_for_sync(&mut cfg, &incoming, salt).unwrap()
        );
        assert_eq!(cfg.password, incoming);
        assert_eq!(cfg.salt, salt);
    }

    #[test]
    fn test_permanent_password_sync_rejects_non_current_storage_payloads() {
        let invalid_payload = vec![42u8; sodiumoxide::crypto::secretbox::MACBYTES + 1];
        let invalid_storage = PERMANENT_PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(invalid_payload, base64::Variant::Original);
        let encrypted_legacy_plaintext =
            encrypt_str_or_original("legacy-secret", PASSWORD_ENC_VERSION, ENCRYPT_MAX_LEN);

        let encrypted = crate::password_security::symmetric_crypt(b"not-a-hash", true).unwrap();
        let encrypted_non_hash = PERMANENT_PASSWORD_ENC_VERSION.to_owned()
            + &base64::encode(encrypted, base64::Variant::Original);
        for storage in [
            "00secret",
            &encrypted_legacy_plaintext,
            &invalid_storage,
            "01invalid",
            &encrypted_non_hash,
        ] {
            let mut cfg = Config::default();
            assert!(Config::apply_permanent_password_storage_for_sync(
                &mut cfg, storage, "salt123"
            )
            .is_err());
            assert!(cfg.password.is_empty());
            assert!(cfg.salt.is_empty());
        }

        let mut cfg = Config::default();
        cfg.password = invalid_storage.clone();
        cfg.salt = "salt123".to_owned();
        assert!(Config::apply_permanent_password_storage_for_sync(
            &mut cfg,
            &invalid_storage,
            "salt123"
        )
        .is_err());
        assert_eq!(cfg.password, invalid_storage);
        assert_eq!(cfg.salt, "salt123");
    }

    #[test]
    fn test_permanent_password_sync_rejects_non_empty_storage_without_salt() {
        let mut cfg = Config::default();
        let h1 = compute_permanent_password_h1("p@ssw0rd", "salt123");
        let incoming = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();

        assert!(
            Config::apply_permanent_password_storage_for_sync(&mut cfg, &incoming, "").is_err()
        );
        assert!(cfg.password.is_empty());
        assert!(cfg.salt.is_empty());
    }

    #[test]
    fn test_permanent_password_sync_empty_storage_clears_existing_password() {
        let salt = "salt123";
        let h1 = compute_permanent_password_h1("p@ssw0rd", salt);
        let mut cfg = Config::default();
        cfg.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        cfg.salt = salt.to_owned();

        assert!(Config::apply_permanent_password_storage_for_sync(&mut cfg, "", "").unwrap());
        assert!(cfg.password.is_empty());
        assert_eq!(cfg.salt, salt);
    }

    #[test]
    fn test_permanent_password_sync_empty_storage_uses_incoming_salt() {
        let old_salt = "old-salt";
        let h1 = compute_permanent_password_h1("p@ssw0rd", old_salt);
        let mut cfg = Config::default();
        cfg.password = encode_permanent_password_encrypted_storage_from_h1(&h1).unwrap();
        cfg.salt = old_salt.to_owned();

        assert!(
            Config::apply_permanent_password_storage_for_sync(&mut cfg, "", "new-salt").unwrap()
        );
        assert!(cfg.password.is_empty());
        assert_eq!(cfg.salt, "new-salt");
    }

    #[test]
    fn preserves_multiple_option_keys() {
        let mut stored = Config2::default();
        stored.options.insert("present".into(), "local".into());
        let mut incoming = HashMap::from([
            ("present".into(), "replacement".into()),
            ("absent".into(), "new".into()),
            ("editable".into(), "changed".into()),
        ]);
        stored.preserve_keys(&mut incoming, &["present", "absent"]);
        assert_eq!(incoming["present"], "local");
        assert!(!incoming.contains_key("absent"));
        assert_eq!(incoming["editable"], "changed");
    }

    #[test]
    fn test_overwrite_settings() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        DEFAULT_SETTINGS
            .write()
            .unwrap()
            .insert("b".to_string(), "a".to_string());
        DEFAULT_SETTINGS
            .write()
            .unwrap()
            .insert("c".to_string(), "a".to_string());
        CONFIG2
            .write()
            .unwrap()
            .options
            .insert("a".to_string(), "b".to_string());
        CONFIG2
            .write()
            .unwrap()
            .options
            .insert("b".to_string(), "b".to_string());
        OVERWRITE_SETTINGS
            .write()
            .unwrap()
            .insert("b".to_string(), "c".to_string());
        OVERWRITE_SETTINGS
            .write()
            .unwrap()
            .insert("c".to_string(), "f".to_string());
        OVERWRITE_SETTINGS
            .write()
            .unwrap()
            .insert("d".to_string(), "c".to_string());
        let mut res: HashMap<String, String> = Default::default();
        res.insert("b".to_owned(), "c".to_string());
        res.insert("d".to_owned(), "c".to_string());
        res.insert("c".to_owned(), "a".to_string());
        Config::purify_options(&mut res);
        assert!(res.len() == 0);
        res.insert("b".to_owned(), "c".to_string());
        res.insert("d".to_owned(), "c".to_string());
        res.insert("c".to_owned(), "a".to_string());
        res.insert("f".to_owned(), "a".to_string());
        Config::purify_options(&mut res);
        assert!(res.len() == 1);
        res.insert("b".to_owned(), "c".to_string());
        res.insert("d".to_owned(), "c".to_string());
        res.insert("c".to_owned(), "a".to_string());
        res.insert("f".to_owned(), "a".to_string());
        res.insert("e".to_owned(), "d".to_string());
        Config::purify_options(&mut res);
        assert!(res.len() == 2);
        res.insert("b".to_owned(), "c".to_string());
        res.insert("d".to_owned(), "c".to_string());
        res.insert("c".to_owned(), "a".to_string());
        res.insert("f".to_owned(), "a".to_string());
        res.insert("c".to_owned(), "d".to_string());
        res.insert("d".to_owned(), "cc".to_string());
        Config::purify_options(&mut res);
        DEFAULT_SETTINGS
            .write()
            .unwrap()
            .insert("f".to_string(), "c".to_string());
        Config::purify_options(&mut res);
        assert!(res.len() == 2);
        DEFAULT_SETTINGS
            .write()
            .unwrap()
            .insert("f".to_string(), "a".to_string());
        Config::purify_options(&mut res);
        assert!(res.len() == 1);
        let res = Config::get_options();
        assert!(res["a"] == "b");
        assert!(res["c"] == "f");
        assert!(res["b"] == "c");
        assert!(res["d"] == "c");
        assert!(Config::get_option("a") == "b");
        assert!(Config::get_option("c") == "f");
        assert!(Config::get_option("b") == "c");
        assert!(Config::get_option("d") == "c");
        DEFAULT_SETTINGS.write().unwrap().clear();
        OVERWRITE_SETTINGS.write().unwrap().clear();
        CONFIG2.write().unwrap().options.clear();

        DEFAULT_LOCAL_SETTINGS
            .write()
            .unwrap()
            .insert("b".to_string(), "a".to_string());
        DEFAULT_LOCAL_SETTINGS
            .write()
            .unwrap()
            .insert("c".to_string(), "a".to_string());
        LOCAL_CONFIG
            .write()
            .unwrap()
            .options
            .insert("a".to_string(), "b".to_string());
        LOCAL_CONFIG
            .write()
            .unwrap()
            .options
            .insert("b".to_string(), "b".to_string());
        OVERWRITE_LOCAL_SETTINGS
            .write()
            .unwrap()
            .insert("b".to_string(), "c".to_string());
        OVERWRITE_LOCAL_SETTINGS
            .write()
            .unwrap()
            .insert("d".to_string(), "c".to_string());
        assert!(LocalConfig::get_option("a") == "b");
        assert!(LocalConfig::get_option("c") == "a");
        assert!(LocalConfig::get_option("b") == "c");
        assert!(LocalConfig::get_option("d") == "c");
        DEFAULT_LOCAL_SETTINGS.write().unwrap().clear();
        OVERWRITE_LOCAL_SETTINGS.write().unwrap().clear();
        LOCAL_CONFIG.write().unwrap().options.clear();

        DEFAULT_DISPLAY_SETTINGS
            .write()
            .unwrap()
            .insert("b".to_string(), "a".to_string());
        DEFAULT_DISPLAY_SETTINGS
            .write()
            .unwrap()
            .insert("c".to_string(), "a".to_string());
        USER_DEFAULT_CONFIG
            .write()
            .unwrap()
            .0
            .options
            .insert("a".to_string(), "b".to_string());
        USER_DEFAULT_CONFIG
            .write()
            .unwrap()
            .0
            .options
            .insert("b".to_string(), "b".to_string());
        OVERWRITE_DISPLAY_SETTINGS
            .write()
            .unwrap()
            .insert("b".to_string(), "c".to_string());
        OVERWRITE_DISPLAY_SETTINGS
            .write()
            .unwrap()
            .insert("d".to_string(), "c".to_string());
        assert!(UserDefaultConfig::read("a") == "b");
        assert!(UserDefaultConfig::read("c") == "a");
        assert!(UserDefaultConfig::read("b") == "c");
        assert!(UserDefaultConfig::read("d") == "c");
        DEFAULT_DISPLAY_SETTINGS.write().unwrap().clear();
        OVERWRITE_DISPLAY_SETTINGS.write().unwrap().clear();
        LOCAL_CONFIG.write().unwrap().options.clear();
    }

    #[test]
    fn test_config_deserialize() {
        let wrong_type_str = r#"
        id = true
        enc_id = []
        password = 1
        salt = "123456"
        key_pair = {}
        key_confirmed = "1"
        keys_confirmed = 1
        "#;
        let cfg = toml::from_str::<Config>(wrong_type_str);
        assert_eq!(
            cfg,
            Ok(Config {
                salt: "123456".to_string(),
                ..Default::default()
            })
        );

        let wrong_field_str = r#"
        hello = "world"
        key_confirmed = true
        "#;
        let cfg = toml::from_str::<Config>(wrong_field_str);
        assert_eq!(
            cfg,
            Ok(Config {
                key_confirmed: true,
                ..Default::default()
            })
        );
    }

    #[test]
    fn test_peer_config_deserialize() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let default_peer_config = toml::from_str::<PeerConfig>("").unwrap();
        // test custom_resolution
        {
            let wrong_type_str = r#"
            view_style = "adaptive"
            scroll_style = "scrollbar"
            custom_resolutions = true
            "#;
            let mut cfg_to_compare = default_peer_config.clone();
            cfg_to_compare.view_style = "adaptive".to_string();
            cfg_to_compare.scroll_style = "scrollbar".to_string();
            let cfg = toml::from_str::<PeerConfig>(wrong_type_str);
            assert_eq!(cfg, Ok(cfg_to_compare), "Failed to test wrong_type_str");

            let wrong_type_str = r#"
            view_style = "adaptive"
            scroll_style = "scrollbar"
            [custom_resolutions.0]
            w = "1920"
            h = 1080
            "#;
            let mut cfg_to_compare = default_peer_config.clone();
            cfg_to_compare.view_style = "adaptive".to_string();
            cfg_to_compare.scroll_style = "scrollbar".to_string();
            let cfg = toml::from_str::<PeerConfig>(wrong_type_str);
            assert_eq!(cfg, Ok(cfg_to_compare), "Failed to test wrong_type_str");

            let wrong_field_str = r#"
            [custom_resolutions.0]
            w = 1920
            h = 1080
            hello = "world"
            [ui_flutter]
            "#;
            let mut cfg_to_compare = default_peer_config.clone();
            cfg_to_compare.custom_resolutions =
                HashMap::from([("0".to_string(), Resolution { w: 1920, h: 1080 })]);
            let cfg = toml::from_str::<PeerConfig>(wrong_field_str);
            assert_eq!(cfg, Ok(cfg_to_compare), "Failed to test wrong_field_str");
        }
    }

    #[test]
    fn test_store_load() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let peerconfig_id = "123456789";
        let cfg: PeerConfig = Default::default();
        cfg.store(&peerconfig_id);
        assert_eq!(PeerConfig::load(&peerconfig_id), cfg);

        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                // ignore file type information by masking with 0o777 (see https://stackoverflow.com/a/50045872)
                fs::metadata(PeerConfig::path(&peerconfig_id))
                    .expect("reading metadata failed")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn test_uinput_ipc_path_is_shared_across_uids() {
        const ROOT_UID: u32 = 0;
        const USER_UID: u32 = 1000;

        let path_root = Config::ipc_path_for_uid(ROOT_UID, "_uinput_keyboard");
        let path_user = Config::ipc_path_for_uid(USER_UID, "_uinput_keyboard");
        assert_eq!(path_root, path_user);

        let app_name = APP_NAME.read().unwrap().clone();
        assert!(
            path_root.starts_with(&format!("/tmp/{app_name}-service/")),
            "unexpected uinput ipc path: {}",
            path_root
        );

        let non_service_root = Config::ipc_path_for_uid(ROOT_UID, "");
        let non_service_user = Config::ipc_path_for_uid(USER_UID, "");
        assert_ne!(non_service_root, non_service_user);
    }

    #[test]
    fn peer_keyboard_mode_with_display_override() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        let key = keys::OPTION_KEYBOARD_MODE;
        OVERWRITE_DISPLAY_SETTINGS
            .write()
            .unwrap()
            .insert(key.into(), "legacy".into());
        let expected_default = if cfg!(any(target_os = "android", target_os = "ios")) {
            ""
        } else {
            "legacy"
        };
        assert_eq!(PeerConfig::default().keyboard_mode, expected_default);
        for (toml, expected) in [
            ("", expected_default),
            (r#"keyboard_mode = """#, expected_default),
            (r#"keyboard_mode = "map""#, "map"),
        ] {
            assert_eq!(
                toml::from_str::<PeerConfig>(toml).unwrap().keyboard_mode,
                expected
            );
        }
        OVERWRITE_DISPLAY_SETTINGS.write().unwrap().remove(key);
    }

    #[test]
    fn keyboard_mode_defaults_to_map() {
        let _guard = CONFIG_STATE_TEST_LOCK.lock().unwrap();
        assert_eq!(
            UserDefaultConfig::default().get(keys::OPTION_KEYBOARD_MODE),
            "map"
        );
    }
}
