//! MSTSC may key a credential by host without its TCP port. Use a separate
//! loopback address for each listener, including simultaneous local sessions.
use crate::client::LoginConfigHandler;
use hbb_common::{bail, config::Config, log, ResultType};
use std::{net::Ipv4Addr, ptr, sync::Mutex};
use uuid::Uuid;
use windows::{
    core::{HRESULT, PCWSTR, PWSTR},
    Win32::{
        Foundation::ERROR_NOT_FOUND,
        Security::Credentials::{
            CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW,
            CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_SESSION, CRED_TYPE_GENERIC,
        },
    },
};
use zeroize::Zeroizing;

static ACTIVE: Mutex<Vec<Record>> = Mutex::new(Vec::new());

pub(super) struct Target {
    host: Ipv4Addr,
    owner: Uuid,
}

struct Record {
    owner: Uuid,
    epoch: u64,
    target: String,
    marker: String,
    users: usize,
}

struct Lease(Uuid);

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn read_marker(target: &[u16]) -> windows::core::Result<Option<String>> {
    let mut raw = ptr::null_mut();
    unsafe {
        match CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut raw) {
            Err(e) if e.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => return Ok(None),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
        let credential = &*raw;
        let marker = if credential.Persist == CRED_PERSIST_SESSION && !credential.Comment.is_null() {
            String::from_utf16_lossy(credential.Comment.as_wide())
        } else {
            String::new()
        };
        CredFree(raw.cast());
        Ok(Some(marker))
    }
}

impl Record {
    fn write(&self, user: &str, password: &str) -> ResultType<()> {
        if user.contains('\0') || password.contains('\0') {
            bail!("Invalid RDP credentials");
        }
        let mut target = wide(&self.target);
        let mut marker = wide(&self.marker);
        let mut username = Zeroizing::new(wide(user));
        let mut blob = Zeroizing::new(password.encode_utf16().collect::<Vec<_>>());
        if blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize / 2 {
            bail!("RDP password exceeds the Windows credential limit");
        }
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target.as_mut_ptr()),
            Comment: PWSTR(marker.as_mut_ptr()),
            UserName: PWSTR(username.as_mut_ptr()),
            Persist: CRED_PERSIST_SESSION,
            CredentialBlobSize: (2 * blob.len()) as u32,
            CredentialBlob: if blob.is_empty() { ptr::null_mut() } else { blob.as_mut_ptr().cast() },
            ..Default::default()
        };
        // Never replace a user's saved credential, even at an unlikely collision.
        if read_marker(&target)?.is_some() {
            bail!("RDP credential target already exists");
        }
        unsafe { CredWriteW(&credential, 0)? };
        Ok(())
    }

    fn release(&mut self, owner: Uuid) -> bool {
        if self.owner != owner {
            return false;
        }
        self.users = self.users.saturating_sub(1);
        self.users == 0
    }

    fn owns(&self, marker: Option<&str>) -> bool {
        marker == Some(self.marker.as_str())
    }

    fn remove(&self) -> windows::core::Result<()> {
        let target = wide(&self.target);
        if self.owns(read_marker(&target)?.as_deref()) {
            unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None)? };
        }
        Ok(())
    }
}

fn personal_credentials(
    uses_book: bool,
    option: impl Fn(&str) -> String,
) -> Option<(Zeroizing<String>, Zeroizing<String>)> {
    if uses_book {
        return None;
    }
    let username = Zeroizing::new(option("rdp_username"));
    let password = Zeroizing::new(option("rdp_password"));
    if username.is_empty() && password.is_empty() {
        return None;
    }
    Some((username, password))
}

impl Target {
    pub(super) fn new() -> Self {
        let owner = Uuid::new_v4();
        let bytes = owner.as_bytes();
        let octet = |b: u8| 1 + b % 254;
        Self {
            host: Ipv4Addr::new(127, octet(bytes[0]), octet(bytes[1]), octet(bytes[2])),
            owner,
        }
    }

    pub(super) fn host(&self) -> Ipv4Addr {
        self.host
    }

    fn target(&self) -> String {
        format!("TERMSRV/{}", self.host)
    }

    fn acquire(&self, login: &LoginConfigHandler) -> ResultType<Option<Lease>> {
        let mut records = ACTIVE.lock().unwrap();
        let epoch = Config::peer_epoch();
        if !login.owns_current_server() {
            bail!("Connection context changed");
        }
        if let Some(record) = records.iter_mut().find(|r| r.owner == self.owner) {
            if login.uses_book() || record.epoch != epoch
                || !record.owns(read_marker(&wide(&record.target))?.as_deref())
            {
                bail!("RDP credential context changed");
            }
            record.users += 1;
            return Ok(Some(Lease(self.owner)));
        }
        let Some((username, password)) =
            personal_credentials(login.uses_book(), |key| login.get_option(key))
        else {
            if read_marker(&wide(&self.target()))?.is_some() {
                bail!("RDP credential target already exists");
            }
            return Ok(None);
        };
        let record = Record {
            owner: self.owner,
            epoch,
            target: self.target(),
            marker: format!("iDesk {}", Uuid::new_v4()),
            users: 1,
        };
        record.write(&username, &password)?;
        records.push(record);
        Ok(Some(Lease(self.owner)))
    }

    pub(super) fn launch(&self, port: u16, title: String, login: &LoginConfigHandler) -> ResultType<()> {
        let lease = self.acquire(login)?;
        if !login.owns_current_server() {
            bail!("Connection context changed");
        }
        let child = std::process::Command::new(crate::platform::rdp_executable()?)
            .arg(format!("/v:{}:{}", self.host, port))
            .spawn()?;
        crate::platform::set_rdp_window_title(child, title, lease);
        Ok(())
    }
}

fn retire(mut expired: impl FnMut(&mut Record) -> bool) {
    ACTIVE.lock().unwrap().retain_mut(|record| {
        if !expired(record) {
            return true;
        }
        if let Err(err) = record.remove() {
            log::warn!("Failed to clear the temporary RDP credential: {}", err);
            return true;
        }
        false
    });
}

impl Drop for Lease {
    fn drop(&mut self) {
        retire(|r| r.release(self.0));
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        retire(|r| r.owner == self.owner);
    }
}

pub(crate) fn retire_old_accounts() {
    retire(|r| r.epoch != Config::peer_epoch());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_rdp_never_reads_personal_peer_options() {
        assert!(personal_credentials(true, |_| panic!("read personal credentials")).is_none());
        assert!(personal_credentials(false, |_| String::new()).is_none());
        let (user, password) = personal_credentials(false, |key| match key {
            "rdp_username" => "alice".into(),
            "rdp_password" => "example".into(),
            _ => panic!("unexpected option"),
        }).unwrap();
        assert_eq!(user.as_str(), "alice");
        assert_eq!(password.as_str(), "example");
    }

    #[test]
    fn clean_only_the_last_child_and_never_delete_a_replaced_credential() {
        let owner = Uuid::new_v4();
        let mut record = Record {
            owner, epoch: 1, target: "TERMSRV/127.1.2.3".into(), marker: "owned".into(), users: 2,
        };
        assert!(!record.release(Uuid::new_v4()));
        assert!(!record.release(owner));
        assert!(record.release(owner));
        assert!(!record.owns(None));
        assert!(!record.owns(Some("other")));
        assert!(record.owns(Some("owned")));
    }

    #[test]
    fn rdp_targets_are_isolated_even_when_mstsc_omits_the_port() {
        let a = Target::new();
        let b = Target::new();
        assert!(a.host().is_loopback() && b.host().is_loopback());
        assert_ne!(a.host(), Ipv4Addr::LOCALHOST);
        assert_ne!(a.owner, b.owner);
        assert!(a.target().starts_with("TERMSRV/127."));
        assert!(!a.target().contains("localhost"));
    }
}
