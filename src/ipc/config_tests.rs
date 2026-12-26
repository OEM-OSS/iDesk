use super::*;

const RECORD: &str = "reg_recovery";
const SETTING: &str = "ipc-recovery-test-setting";
const TIMEOUT_MS: u64 = 1_000;

fn assert_synced(record: Option<&str>) {
    for cfg in [Config2::get(), config::load_path(Config2::file())] {
        assert_eq!(cfg.options.get(RECORD).map(String::as_str), record);
        assert_eq!(cfg.options[SETTING], "gui");
    }
}

fn lock_settings_against_replacement() -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use winapi::um::winnt::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(Config2::file())
}

async fn check_server_write_failure(client: &mut ConnectionTmpl<ConnClient>) -> ResultType<()> {
    use std::fs;

    let original = Config::get_options();
    let mut changed = original.clone();
    changed.insert(keys::OPTION_RELAY_SERVER.into(), "relay.invalid".into());
    let request = Data::UpdateOptions {
        value: changed.clone(),
        server_update: true,
    };
    let epoch = Config::server_epoch();
    let path = Config2::file();
    let saved = fs::read(&path)?;
    // Reads and writes are allowed, but replacing the file is not.
    let locked = lock_settings_against_replacement()?;
    assert!(Config::check_server_options_store(changed.clone()).is_err());
    client.send(&request).await?;
    assert!(matches!(
        client.next_timeout(TIMEOUT_MS).await?,
        Some(Data::SecurityConfigError(_))
    ));
    assert_eq!(Config::server_epoch(), epoch);
    assert_eq!(Config::get_options(), original);
    assert_eq!(fs::read(&path)?, saved);
    drop(locked);

    for _ in 0..2 {
        client.send(&request).await?;
        assert!(matches!(
            client.next_timeout(TIMEOUT_MS).await?,
            Some(Data::Options(None))
        ));
        assert_eq!(Config::server_epoch(), epoch + 1);
        assert_eq!(Config::get_options(), changed);
        let disk: Config2 = config::load_path(path.clone());
        assert_eq!(disk.options[keys::OPTION_RELAY_SERVER], "relay.invalid");
    }
    // Both an older desktop and a new one with a read-only user profile
    // can hold the original table after the service has accepted a switch.
    let mut stale = original.clone();
    stale.insert(keys::OPTION_DISABLE_UDP.into(), "Y".into());
    for request in [
        Data::Options(Some(stale.clone())),
        Data::UpdateOptions { value: stale.clone(), server_update: false },
    ] {
        client.send(&request).await?;
        assert!(matches!(
            client.next_timeout(TIMEOUT_MS).await?,
            Some(Data::SecurityConfigError(_))
        ));
        assert_eq!(Config::get_options(), changed);
        assert_eq!(Config::server_epoch(), epoch + 1);
    }
    cache_ipc_options(original.clone(), Config::server_epoch())?;
    assert_eq!(Config::get_options(), changed);
    // Simulate a switch after the handler checked the incoming destination,
    // before the blocking options write obtained the configuration lock.
    crate::trusted_devices::config::store_ipc_options(stale, false)?;
    assert_eq!(Config::server_epoch(), epoch + 1);
    assert_eq!(Config::get_option(keys::OPTION_RELAY_SERVER), "relay.invalid");
    let disk: Config2 = config::load_path(path);
    assert_eq!(disk.options[keys::OPTION_RELAY_SERVER], "relay.invalid");
    crate::trusted_devices::config::set_options(original)
}

fn check_external_cache_retry() -> ResultType<()> {
    use crate::ui_interface::{accept_host_options, peer_context};

    crate::common::set_server_running(false);
    let original = Config::get_options();
    let mut preferences = original.clone();
    preferences.insert(SETTING.into(), "pending".into());
    let mut switched = preferences.clone();
    switched.insert(keys::OPTION_RELAY_SERVER.into(), "relay.invalid".into());
    switched.insert(
        keys::OPTION_CUSTOM_RENDEZVOUS_SERVER.into(),
        "second.invalid".into(),
    );
    let sent = || (Config::server_epoch(), server_cache_failures());
    let mut retry = false;
    let locked = lock_settings_against_replacement()?;

    assert!(!peer_context().is_empty());
    assert!(accept_host_options(preferences.clone(), true, sent(), &mut retry).is_some());
    assert!(retry);
    assert!(!peer_context().is_empty());
    drop(locked);
    assert_eq!(
        accept_host_options(preferences.clone(), false, sent(), &mut retry),
        Some(false)
    );
    assert!(!retry);
    assert_eq!(Config::get_option(SETTING), "pending");
    let first_context = peer_context();

    let locked = lock_settings_against_replacement()?;
    let stale = sent();
    assert!(cache_ipc_options(switched.clone(), stale.0).is_err());
    assert!(peer_context().is_empty());
    assert!(accept_host_options(preferences, false, stale, &mut retry).is_none());
    assert!(accept_host_options(switched.clone(), false, sent(), &mut retry).is_none());
    assert!(peer_context().is_empty());

    drop(locked);
    assert!(accept_host_options(switched.clone(), false, sent(), &mut retry).is_some());
    assert!(!retry);
    assert_eq!(Config::get_options(), switched);
    assert!(!peer_context().is_empty());
    assert!(crate::ui_interface::checked_peer_scope(&first_context).is_none());
    #[cfg(feature = "flutter")]
    check_delayed_card_actions(first_context);

    // A successful reply that began before the switch cannot replace B,
    // even if the disk becomes writable again by the time it arrives.
    let after_switch = sent();
    assert!(cache_ipc_options(original.clone(), stale.0).is_err());
    // The lock must also reject a switch made after the initial epoch check.
    assert!(Config::set_options_at_epoch(original.clone(), &[], Some(stale.0)).is_err());
    assert_eq!(sent(), after_switch);
    assert_eq!(Config::get_options(), switched);
    // Recreate a divergent user copy. The UI and service already agree on B.
    Config::set_options_preserving_keys(original.clone(), &[])?;
    assert!(peer_context().is_empty());
    assert_eq!(
        accept_host_options(switched.clone(), false, sent(), &mut retry),
        Some(true)
    );
    assert!(!peer_context().is_empty());
    assert_eq!(Config::get_options(), switched);
    let disk: Config2 = config::load_path(Config2::file());
    assert_eq!(
        disk.options[keys::OPTION_CUSTOM_RENDEZVOUS_SERVER],
        "second.invalid"
    );
    assert!(accept_host_options(original, false, sent(), &mut retry).is_some());
    crate::common::set_server_running(true);
    Ok(())
}

#[cfg(feature = "flutter")]
fn check_delayed_card_actions(old: String) {
    use crate::flutter_ffi::{
        main_forget_password, main_set_card_option, main_set_card_rdp, main_set_peer_alias,
    };
    use crate::ui_interface::peer_context;
    use hbb_common::config::PeerConfig;

    let id = format!("card-{}", uuid::Uuid::new_v4());
    let key = "force-always-relay".to_owned();
    let current = peer_context();
    let mut target = PeerConfig::load(&id);
    target.password = vec![7; 32];
    target.store(&id);
    assert!(main_set_peer_alias(id.clone(), "B".into(), current.clone()));
    assert!(!main_set_peer_alias(id.clone(), "A".into(), old.clone()));
    assert!(!main_set_card_option(id.clone(), key.clone(), "Y".into(), old.clone()));
    assert!(!main_forget_password(id.clone(), old));
    let loaded = PeerConfig::load(&id);
    assert_eq!(loaded.options["alias"], "B");
    assert!(!loaded.options.contains_key(&key));
    assert_eq!(loaded.password, target.password);
    assert!(main_set_card_option(id.clone(), key.clone(), "Y".into(), current.clone()));
    assert!(main_set_card_rdp(
        id.clone(), "3390".into(), "user".into(), "example".into(), current.clone()
    ));
    assert!(main_forget_password(id.clone(), current.clone()));
    let loaded = PeerConfig::load(&id);
    assert_eq!(loaded.options[&key], "Y");
    assert!(loaded.password.is_empty());
    assert_eq!(loaded.options["rdp_password"], "example");
    std::fs::write(PeerConfig::path(&id), "invalid = [").unwrap();
    assert!(!main_set_peer_alias(id.clone(), "other".into(), current.clone()));
    assert!(!main_set_card_option(id.clone(), key, "".into(), current.clone()));
    assert!(!main_set_card_rdp(
        id.clone(), "3389".into(), "".into(), "".into(), current.clone()
    ));
    assert!(!main_forget_password(id.clone(), current));
    assert_eq!(std::fs::read_to_string(PeerConfig::path(&id)).unwrap(), "invalid = [");
    PeerConfig::remove(&id);
}

async fn check_writes(client: &mut ConnectionTmpl<ConnClient>, base: &Config2) -> ResultType<()> {
    let original = Config::get();
    let mut changed = original.clone();
    changed.id = format!("{}-override", original.id);
    for request in [
        Data::Config(("id".into(), Some(changed.id.clone()))),
        Data::Config(("id".into(), Some(String::new()))),
        Data::SyncConfig(Some((changed, base.clone()).into())),
    ] {
        client.send(&request).await?;
        assert!(matches!(
            client.next_timeout(TIMEOUT_MS).await?,
            Some(Data::SecurityConfigError(_))
        ));
        assert_eq!(Config::get(), original);
    }
    client.send(&Data::Config(("id".into(), None))).await?;
    assert!(matches!(
        client.next_timeout(TIMEOUT_MS).await?,
        Some(Data::Config((name, Some(id)))) if name == "id" && id == original.id
    ));
    for supplied in [None, Some(""), Some("active"), Some("old")] {
        let mut cfg = base.clone();
        if let Some(value) = supplied {
            cfg.options.insert(RECORD.into(), value.into());
        }
        let options = Data::Options(Some(cfg.options.clone()));
        let full = Data::SyncConfig(Some((Config::get(), cfg).into()));
        for host in [Some("active"), None] {
            Config::set_option(RECORD.into(), host.unwrap_or_default().into());
            for request in [&options, &full] {
                Config::set_option(SETTING.into(), "local".into());
                client.send(request).await?;
                let reply = client.next_timeout(TIMEOUT_MS).await?;
                assert!(matches!(
                    (request, reply),
                    (Data::Options(_), Some(Data::Options(None)))
                        | (Data::SyncConfig(_), Some(Data::SyncConfig(None)))
                ));
                assert_synced(host);
            }
        }
    }
    Ok(())
}

pub(crate) async fn ipc_preserves_reg_recovery() -> ResultType<()> {
    let listener = tokio::spawn(start_with_listener("", new_listener("").await?));
    let mut client = connect(TIMEOUT_MS, "").await?;
    crate::common::set_server_running(true);
    Config::set_option(RECORD.into(), "active".into());
    check_server_write_failure(&mut client).await?;
    check_external_cache_retry()?;
    let mut options = get_options_(TIMEOUT_MS).await?;
    options.insert(SETTING.into(), "gui".into());
    tokio::task::spawn_blocking(move || set_options(options)).await??;
    client.send(&Data::SyncConfig(None)).await?;
    let Some(Data::SyncConfig(Some(configs))) = client.next_timeout(TIMEOUT_MS).await? else {
        bail!("expected full configuration");
    };
    let (config, snapshot) = *configs;
    assert!(!snapshot.options.contains_key(RECORD));
    for hosting in [true, false] {
        crate::common::set_server_running(hosting);
        let expected = (hosting || crate::platform::is_root()).then_some("active");
        assert!(!get_options_(TIMEOUT_MS).await?.contains_key(RECORD));
        assert_synced(expected);
        Config::set_option(RECORD.into(), "active".into());
        Config::set_option(SETTING.into(), "local".into());
        crate::trusted_devices::config::sync_config(config.clone(), snapshot.clone())?;
        assert_synced(expected);
    }
    check_writes(&mut client, &snapshot).await?;
    Config::set_option(RECORD.into(), String::new());
    Config::set_option(SETTING.into(), String::new());
    listener.abort();
    Ok(())
}
