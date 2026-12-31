//! Native clients transport opaque tickets. Only hbbs/hbbr authenticate them.
//! Decode just enough to keep a pairing and a device credential in their scope.
use hbb_common::{
    base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _},
    config::Config,
    password_security::symmetric_crypt,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

fn payload(ticket: &str, prefix: &str, signature_size: usize, limit: usize) -> Option<Vec<u8>> {
    if ticket.len() > limit {
        return None;
    }
    let (body, signature) = ticket.strip_prefix(prefix)?.split_once('.')?;
    if URL_SAFE_NO_PAD.decode(signature).ok()?.len() != signature_size {
        return None;
    }
    URL_SAFE_NO_PAD.decode(body).ok()
}

#[cfg(any(not(target_os = "ios"), test))]
pub(crate) fn relay_pair(ticket: String) -> (String, String) {
    #[derive(Deserialize)]
    struct Pair {
        v: u8,
        u: String,
    }
    if let Some(pair) = payload(&ticket, "irt1.", 64, 512)
        .and_then(|body| serde_json::from_slice::<Pair>(&body).ok())
        .filter(|p| p.v == 1 && crate::common::check_relay_uuid(&p.u).is_ok())
    {
        (pair.u, ticket)
    } else {
        (Uuid::new_v4().to_string(), String::new())
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[derive(Deserialize)]
struct Claims {
    v: u8,
    id: String,
    u: String,
    rev: u64,
    exp: u64,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    scope: String,
    device_ticket: String,
    device_ticket_exp: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Device {
    scope: String,
    epoch: u64,
    id: String,
    uuid_hash: String,
}

// The service and UI may be separate processes. Use atomic replacement and
// read the encrypted record on demand, outside exported settings and profiles.
static STORE: Mutex<()> = Mutex::new(());

impl Device {
    pub(crate) fn new(scope: String, epoch: u64, id: &str, uuid: &[u8]) -> Self {
        Self {
            scope,
            epoch,
            id: id.to_owned(),
            uuid_hash: if uuid.is_empty() {
                String::new()
            } else {
                format!("{:x}", Sha256::digest(uuid))
            },
        }
    }

    pub(crate) fn current() -> Self {
        let epoch = Config::server_epoch();
        Self::new(Config::server_scope(), epoch, &Config::get_id(), &hbb_common::get_uuid())
    }

    fn active(&self) -> bool {
        self.epoch == Config::server_epoch()
            && self.scope == Config::server_scope()
            && self.id == Config::get_id()
            && self.epoch == Config::server_epoch()
    }

    fn claims(&self, ticket: &str, at: u64) -> Option<Claims> {
        let claims: Claims = serde_json::from_slice(&payload(ticket, "idt1.", 32, 2048)?).ok()?;
        (claims.v == 1 && !self.id.is_empty() && claims.id == self.id
            && !self.uuid_hash.is_empty() && claims.u == self.uuid_hash
            && claims.rev > 0 && claims.exp > at)
            .then_some(claims)
    }

    fn load(&self, root: &Path, at: u64) -> Option<(Saved, Claims)> {
        if !root.is_absolute() {
            return None;
        }
        let mut encrypted = Vec::new();
        fs::File::open(root.join(&self.scope)).ok()?.take(4096)
            .read_to_end(&mut encrypted).ok()?;
        let saved: Saved = serde_json::from_slice(&symmetric_crypt(&encrypted, false).ok()?).ok()?;
        let claims = self.claims(&saved.device_ticket, at)?;
        (saved.scope == self.scope && saved.device_ticket_exp == claims.exp)
            .then_some((saved, claims))
    }

    fn store(&self, root: &Path, ticket: &str, expiry: Option<u64>, at: u64) -> Option<()> {
        let claims = self.claims(ticket, at)?;
        if !root.is_absolute() || expiry.is_some_and(|exp| exp != claims.exp) {
            return None;
        }
        if let Some((_, old)) = self.load(root, at) {
            if (claims.rev, claims.exp) < (old.rev, old.exp) {
                return None;
            }
        }
        let saved = Saved {
            scope: self.scope.clone(),
            device_ticket: ticket.to_owned(),
            device_ticket_exp: claims.exp,
        };
        let encrypted = symmetric_crypt(&serde_json::to_vec(&saved).ok()?, true).ok()?;
        fs::create_dir_all(root).ok()?;
        let temp = root.join(format!("{}.tmp", Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp).ok()?;
        let write = file.write_all(&encrypted).and_then(|_| file.sync_all());
        drop(file);
        if write.and_then(|_| fs::rename(&temp, root.join(&self.scope))).is_err() {
            let _ = fs::remove_file(&temp);
            return None;
        }
        Some(())
    }

    pub(crate) fn save(&self, ticket: &str, expiry: Option<u64>) {
        let _guard = STORE.lock().unwrap();
        #[cfg(not(target_os = "ios"))]
        if registration::rejected(self, ticket) {
            return;
        }
        if self.active() {
            let _ = self.store(&Config::path("device-tickets"), ticket, expiry, now());
        }
    }

    fn saved(&self) -> Option<Saved> {
        let _guard = STORE.lock().unwrap();
        if !self.active() {
            return None;
        }
        let (record, _) = self.load(&Config::path("device-tickets"), now())?;
        #[cfg(not(target_os = "ios"))]
        if registration::rejected(self, &record.device_ticket) {
            return None;
        }
        Some(record)
    }

    // None means this socket is not the configured issuer. A missing ticket on
    // the correct socket is still an attempt that can trigger a first heartbeat.
    pub(crate) fn for_host(&self, host: &str) -> Option<String> {
        if Config::server_scope_at(host)? != self.scope {
            return None;
        }
        Some(self.saved().map(|record| record.device_ticket).unwrap_or_default())
    }

    #[cfg(not(target_os = "ios"))]
    pub(crate) fn expiry(&self) -> u64 {
        self.saved().map_or(0, |record| record.device_ticket_exp)
    }
}

#[cfg(any(not(target_os = "ios"), test))]
mod registration {
    use super::*;

    #[derive(Clone)]
    pub(crate) struct Attempt {
        device: Device,
        digest: Option<[u8; 32]>,
    }

    // One expedited heartbeat per rejection sequence, scoped even across A -> B -> A.
    static RETRY: Mutex<Option<(Attempt, bool)>> = Mutex::new(None);

    fn request_retry(retry: &mut Option<(Attempt, bool)>, attempt: Attempt) -> bool {
        match retry {
            Some((last, _)) if last.device == attempt.device => {
                if attempt.digest.is_some() {
                    last.digest = attempt.digest;
                }
                false
            }
            _ => {
                *retry = Some((attempt, true));
                true
            }
        }
    }

    fn consume_retry(retry: &mut Option<(Attempt, bool)>, device: &Device) -> bool {
        match retry {
            Some((attempt, pending)) if &attempt.device == device => std::mem::take(pending),
            _ => false,
        }
    }

    // A delayed response or a failed unlink must not reinstate a rejected ticket.
    pub(super) fn rejected(device: &Device, ticket: &str) -> bool {
        RETRY.lock().unwrap().as_ref().is_some_and(|(attempt, _)| {
            &attempt.device == device && attempt.matches(ticket)
        })
    }

    impl Attempt {
        pub(crate) fn new(device: Device, sent: &str) -> Self {
            let digest = (!sent.is_empty()).then(|| Sha256::digest(sent.as_bytes()).into());
            Self { device, digest }
        }

        fn matches(&self, ticket: &str) -> bool {
            self.digest == Some(Sha256::digest(ticket.as_bytes()).into())
        }

        pub(super) fn clear_matching(&self, root: &Path, at: u64) {
            if let Some((saved, _)) = self.device.load(root, at) {
                if self.matches(&saved.device_ticket) {
                    let _ = fs::remove_file(root.join(&self.device.scope));
                }
            }
        }

        // Only the first refusal gets a silent renewal before the normal
        // deployment notification and retry interval apply.
        pub(crate) fn finish(self, accepted: bool) -> bool {
            let _guard = STORE.lock().unwrap();
            if !self.device.active() {
                return false;
            }
            let mut retry = RETRY.lock().unwrap();
            if accepted {
                *retry = None;
                false
            } else {
                self.clear_matching(&Config::path("device-tickets"), now());
                request_retry(&mut retry, self)
            }
        }
    }

    pub(crate) fn take_retry(device: &Device) -> bool {
        consume_retry(&mut RETRY.lock().unwrap(), device)
    }

    #[test]
    fn only_one_expedited_heartbeat_per_rejection_sequence() {
        let a = Device::new("a".into(), 1, "123", b"uuid");
        let b = Device::new("b".into(), 1, "123", b"uuid");
        let again = Device::new("a".into(), 3, "123", b"uuid");
        let mut retry = None;
        assert!(request_retry(&mut retry, Attempt::new(a.clone(), "old")));
        assert!(!consume_retry(&mut retry, &b));
        assert!(!consume_retry(&mut retry, &again));
        assert!(consume_retry(&mut retry, &a));
        assert!(!request_retry(&mut retry, Attempt::new(a.clone(), "")));
        assert!(!consume_retry(&mut retry, &a));
        assert!(retry.as_ref().unwrap().0.matches("old"));
        assert!(!retry.as_ref().unwrap().0.matches("renewed"));
        assert!(request_retry(&mut retry, Attempt::new(again.clone(), "")));
        assert!(consume_retry(&mut retry, &again));
    }
}

#[cfg(not(target_os = "ios"))]
pub(crate) use registration::{take_retry, Attempt};

#[cfg(test)]
mod tests {
    use super::*;
    use hbb_common::{protobuf::Message as _, rendezvous_proto::*};
    use serde_json::json;

    fn envelope(kind: &str, payload: serde_json::Value, size: usize) -> String {
        format!("{}.{}.{}", kind, URL_SAFE_NO_PAD.encode(payload.to_string()),
            URL_SAFE_NO_PAD.encode(vec![0; size]))
    }

    #[test]
    fn relay_pair_reuses_the_server_uuid_or_falls_back_without_a_ticket() {
        let uuid = Uuid::new_v4().to_string();
        let ticket = envelope("irt1", json!({"v":1,"u":uuid,"r":"","exp":1234}), 64);
        let (pair, sent) = relay_pair(ticket.clone());
        assert_eq!(pair, uuid);
        assert!(sent == ticket);
        for invalid in [
            String::new(),
            "irt1.not-valid.bad".into(),
            format!("{ticket}="),
            format!("{ticket}.extra"),
            "x".repeat(513),
            envelope("irt1", json!({"v":2,"u":uuid}), 64),
            envelope("irt1", json!({"v":1,"u":"invalid/uuid"}), 64),
            envelope("irt1", json!({"v":1,"u":""}), 64),
            envelope("irt1", json!({"v":1,"u":uuid}), 32),
            envelope("idt1", json!({"v":1,"u":uuid}), 64),
        ] {
            let (pair, sent) = relay_pair(invalid);
            assert_ne!(pair, uuid);
            assert_eq!(Uuid::parse_str(&pair).unwrap().get_version_num(), 4);
            assert!(sent.is_empty());
        }
    }

    #[test]
    fn all_ticket_fields_use_wire_tag_810_and_are_absent_when_empty() {
        macro_rules! check {
            ($message:ident, $field:ident) => {{
                let mut msg = $message::parse_from_bytes(&[]).unwrap();
                assert!(msg.$field.is_empty());
                assert!(msg.write_to_bytes().unwrap().is_empty());
                msg.$field = "abc".into();
                let bytes = msg.write_to_bytes().unwrap();
                assert_eq!(bytes, [0xaa, 0x06, 3, b'a', b'b', b'c']);
                assert_eq!($message::parse_from_bytes(&bytes).unwrap().$field, "abc");
            }};
        }
        check!(PunchHole, relay_ticket);
        check!(FetchLocalAddr, relay_ticket);
        check!(RequestRelay, relay_ticket);
        check!(RelayResponse, relay_ticket);
        check!(RegisterPk, device_ticket);
        check!(OnlineRequest, device_ticket);
    }

    #[test]
    fn device_ticket_binds_the_exact_register_pk_bytes_not_the_api_base64() {
        let uuid: Vec<u8> = (0..32).collect();
        let encoded = crate::encode64(&uuid);
        assert_eq!(encoded, "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=");
        let device = Device::new("a".into(), 1, "123", &uuid);
        assert_eq!(device.uuid_hash, "630dcd2966c4336691125448bbb25b4ff412a49c732db2c8abc1b8581bd710dd");
        let ticket = envelope("idt1", json!({
            "v":1,"id":"123","u":device.uuid_hash,"rev":2,"exp":200
        }), 32);
        assert!(device.claims(&ticket, 199).is_some());
        assert!(device.claims(&ticket, 200).is_none());
        assert!(Device::new("a".into(), 1, "123", encoded.as_bytes()).claims(&ticket, 100).is_none());
        assert!(Device::new("a".into(), 1, "999", &uuid).claims(&ticket, 100).is_none());
        let long = Device::new("a".into(), 1, &"1".repeat(255), &uuid);
        let large = envelope("idt1", json!({
            "v":1,"id":long.id,"u":long.uuid_hash,"rev":2,"exp":200
        }), 32);
        assert!(large.len() > 512 && long.claims(&large, 100).is_some());
        assert!(long.claims(&"x".repeat(2049), 100).is_none());
    }

    #[test]
    fn device_store_is_encrypted_scoped_and_rejection_only_clears_the_sent_ticket() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let a = Device::new("a".into(), 1, "123", b"uuid");
        let b = Device::new("b".into(), 2, "123", b"uuid");
        let make = |rev, exp| envelope("idt1", json!({
            "v":1,"id":"123","u":a.uuid_hash,"rev":rev,"exp":exp
        }), 32);
        let first = make(1, 200);
        let renewed = make(2, 300);
        assert!(a.store(&root, &first, Some(201), 100).is_none());
        a.store(&root, &first, Some(200), 100).unwrap();
        let bytes = fs::read(root.join("a")).unwrap();
        assert!(!bytes.windows(first.len()).any(|window| window == first.as_bytes()));
        fs::write(root.join("b"), bytes).unwrap();
        assert!(b.load(&root, 100).is_none());
        b.store(&root, &first, None, 100).unwrap();
        a.store(&root, &renewed, None, 101).unwrap();
        assert!(a.store(&root, &first, None, 102).is_none());
        registration::Attempt::new(a.clone(), &first).clear_matching(&root, 102);
        assert!(a.load(&root, 102).unwrap().0.device_ticket == renewed);
        registration::Attempt::new(a.clone(), &renewed).clear_matching(&root, 103);
        assert!(!root.join("a").exists());
        assert!(b.load(&root, 103).unwrap().0.device_ticket == first);
        assert!(b.load(&root, 200).is_none());
        fs::remove_file(root.join("b")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
