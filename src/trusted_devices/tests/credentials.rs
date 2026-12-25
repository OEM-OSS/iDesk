use super::*;
use hbb_common::password_security::symmetric_crypt;

#[test]
fn listing_peers_preserves_presets_unreadable_files_and_legacy_credentials() {
    initialize_config();
    let pending = uuid::Uuid::new_v4().to_string();
    let damaged = uuid::Uuid::new_v4().to_string();
    let known = uuid::Uuid::new_v4().to_string();
    let mut peer = PeerConfig::load(&pending);
    peer.options.insert("force-always-relay".into(), "Y".into());
    peer.store(&pending);
    let preset = fs::read(PeerConfig::path(&pending)).unwrap();
    let invalid = b"[options";
    let legacy = b"password = [1, 2, 3]\n[info]\nplatform = 'Windows'\n";
    fs::write(PeerConfig::path(&damaged), invalid).unwrap();
    fs::write(PeerConfig::path(&known), legacy).unwrap();

    let ids = vec![pending.clone(), damaged.clone(), known.clone()];
    let files = PeerConfig::get_vec_id_modified_time_path(&Some(ids.clone()));
    assert_eq!(files.len(), 3);
    let (listed, next) = PeerConfig::batch_peers(&files, 0, None);
    assert_eq!(next, 3);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, known);
    assert_eq!(fs::read(PeerConfig::path(&pending)).unwrap(), preset);
    assert_eq!(fs::read(PeerConfig::path(&damaged)).unwrap(), invalid.as_slice());
    assert_eq!(fs::read(PeerConfig::path(&known)).unwrap(), legacy.as_slice());
    assert_eq!(PeerConfig::load(&pending).options["force-always-relay"], "Y");
    for id in ids {
        PeerConfig::remove(&id);
    }
}

#[test]
fn id_credentials_saved_before_direct_ip_support_remain_readable() {
    const NAMESPACE: &str = "[\"rs.example.com\"]";
    const PUBLIC_KEY: [u8; TOKEN_BYTES] = [1; TOKEN_BYTES];

    initialize_config();
    let peer_id = uuid::Uuid::new_v4().to_string();
    let token = random_token().unwrap();
    let saved = serde_json::json!({
        "issuer": {
            "namespace": NAMESPACE,
            "public_key": PUBLIC_KEY,
        },
        "ciphertext": symmetric_crypt(&token, true).unwrap(),
    });
    PeerConfig::set_trusted_device_v2(&peer_id, saved.to_string(), Default::default()).unwrap();

    let credentials = Credentials::new(peer_id, NAMESPACE.into(), &PUBLIC_KEY).unwrap();
    assert_eq!(credentials.load().unwrap(), Some(token.to_vec()));
}
