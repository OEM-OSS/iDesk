//! EXE ownership is based on the package, never on a scan of the destination.
//! Keep the manifest's digest in HKLM so a writable install directory cannot
//! supply additional paths for the elevated uninstall script.
use super::{
    get_reg_string_of, installed_exe_name, installer_files::ProtectedInstallFile,
    installer_handoff::directory,
    installer_transaction::Transaction,
    installer_shell::{get_system_executable, path_for_cmd_environment},
    validate_install_value, InstallCommands, REG_NAME_UNINSTALL_STRING, TOAST_APP_ID,
    WIN_TOPMOST_INJECTED_PROCESS_EXE,
};
use crate::update_hash::sha256_reader_hex;
use hbb_common::{anyhow::anyhow, bail, log, ResultType};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    os::windows::fs::MetadataExt,
    path::{Component, Path, Prefix},
};
use winapi::um::winnt::FILE_ATTRIBUTE_REPARSE_POINT;

const MANIFEST: &str = ".idesk-files.json";
const DIGEST: &str = "InstallManifestSHA256";
pub(super) const PENDING: &str = "PendingInstallManifest";
const TOAST_ICON: &str = "idesk-notification.png";
const ICON_BYTES: &[u8] = include_bytes!("../../../res/128x128.png");
type Files = BTreeMap<String, String>;

pub(super) struct InstalledFiles {
    // Only installations predating the manifest can use the legacy fallback.
    files: Option<Files>,
}

fn validate_root(path: &str) -> ResultType<()> {
    validate_install_value(path)?;
    let mut parts = Path::new(path).components();
    if !matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        || parts.next() != Some(Component::RootDir)
        || !matches!(parts.next(), Some(Component::Normal(_)))
        || !parts.all(|p| matches!(p, Component::Normal(_)))
        || path.contains(['*', '?'])
        || path[2..].contains(':')
        || path[2..].split(['/', '\\']).any(|p| p.ends_with([' ', '.']))
    {
        bail!("Unsafe installation directory: {path}");
    }
    Ok(())
}

// Validate both the package list in the portable cache and the stored manifest.
// Do not let cmd interpret wildcards, path aliases, streams or relative roots.
fn relative(name: &str) -> ResultType<String> {
    validate_install_value(name)?;
    let name = name.replace('/', "\\");
    let name = name.strip_prefix(".\\").unwrap_or(&name);
    if name.contains(['*', '?', ':'])
        || name.split('\\').any(|p| {
            p.is_empty() || p.ends_with([' ', '.']) || p.chars().any(char::is_control)
        })
    {
        bail!("Invalid package path: {name}");
    }
    Ok(name.to_owned())
}

// Never follow a junction, symlink or other reparse point under an elevated
// copy/delete. A missing parent is normal for a new install.
fn regular_file(path: &Path) -> ResultType<bool> {
    let mut present = false;
    for entry in path.ancestors() {
        let meta = match fs::symlink_metadata(entry) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (entry != path && !meta.is_dir())
            || (entry == path && !meta.is_file())
        {
            bail!("Unsafe installer path: {}", entry.display());
        }
        present |= entry == path;
    }
    Ok(present)
}

fn digest(path: &Path) -> ResultType<String> {
    Ok(sha256_reader_hex(&mut fs::File::open(path)?)?)
}

fn read_manifest(path: &Path, expected: &str) -> ResultType<Files> {
    if !regular_file(path)? || fs::metadata(path)?.len() > 4 * 1024 * 1024 {
        bail!("Missing or oversized iDesk installation manifest");
    }
    let bytes = fs::read(path)?;
    if sha256_reader_hex(&mut bytes.as_slice())? != expected {
        bail!("Modified iDesk installation manifest");
    }
    let files: Files = serde_json::from_slice(&bytes)?;
    for name in files.keys() {
        if relative(name)? != *name {
            bail!("Unexpected installation manifest path");
        }
    }
    Ok(files)
}

// Written only after every target passes preflight. A failed copy can be
// retried with the same package and destination, never in another directory.
fn pending_digest(key: &str, path: &str) -> ResultType<Option<String>> {
    Ok(get_reg_string_of(key, PENDING)?.and_then(|value| {
        let (hash, target) = value.split_once(':')?;
        target.eq_ignore_ascii_case(path).then(|| hash.to_owned())
    }))
}

// Caller has already checked WindowsInstaller == 0. Also require matching EXE
// registration: a default path or a partial uninstall record is not ownership.
pub(super) fn load(key: &str, path: &str) -> ResultType<InstalledFiles> {
    validate_root(path)?;
    let exe = installed_exe_name();
    let uninstall = format!("\"{path}\\{exe}\" --uninstall");
    if !get_reg_string_of(key, "InstallLocation")?
        .is_some_and(|v| v.trim_end_matches('\\').eq_ignore_ascii_case(path))
        || !get_reg_string_of(key, REG_NAME_UNINSTALL_STRING)?
            .is_some_and(|v| v.eq_ignore_ascii_case(&uninstall))
    {
        bail!("Incomplete EXE registration in {key}");
    }
    let manifest = Path::new(path).join(MANIFEST);
    let committed = get_reg_string_of(key, DIGEST)?;
    // An interruption between replacing the manifest and committing its
    // registry digest leaves the new manifest bound by the pending record.
    let files = match pending_digest(key, path)? {
        Some(hash) if regular_file(&manifest)? && digest(&manifest)? == hash => {
            Some(read_manifest(&manifest, &hash)?)
        }
        _ => committed.map(|hash| read_manifest(&manifest, &hash)).transpose()?,
    };
    Ok(InstalledFiles { files })
}

fn delete_file(path: &str) -> String {
    // DEL on a directory would remove its contents.
    format!("if exist \"{path}\" if not exist \"{path}\\\" del /f /q \"{path}\"\n")
}

pub(super) fn remove_shortcuts(menu: &str) -> String {
    let app = crate::get_app_name();
    let mut commands = String::new();
    for link in [
        format!(r"{menu}\{app}.lnk"),
        format!(r"{menu}\Uninstall {app}.lnk"),
        format!(r"%PUBLIC%\Desktop\{app}.lnk"),
        format!(r"%PROGRAMDATA%\Microsoft\Windows\Start Menu\Programs\Startup\{app} Tray.lnk"),
    ] {
        commands.push_str(&delete_file(&link));
    }
    commands.push_str(&format!("rd \"{menu}\" 2>nul\n"));
    commands
}

impl InstalledFiles {
    // Changing install directories must not discard the old policy. Leave it
    // in its original location if it isn't part of the destination package.
    pub(super) fn retain_policy(&mut self) {
        if let Some(files) = self.files.as_mut() {
            files.retain(|name, _| !name.eq_ignore_ascii_case("custom.txt"));
        }
    }

    pub(super) fn retire(
        &self,
        tx: &mut Transaction,
        path: &str,
        dir: &str,
        keep: Option<&Files>,
    ) -> ResultType<String> {
        let root = Path::new(path);
        let mut commands = String::new();
        let mut dirs = BTreeSet::new();
        let mut remove = |name: &str, expected: Option<&String>| -> ResultType<()> {
            if keep.is_some_and(|next| next.contains_key(name)) {
                return Ok(());
            }
            let file = root.join(name);
            if !regular_file(&file)? {
                return Ok(());
            }
            if let Some(expected) = expected {
                if digest(&file)? != *expected {
                    log::warn!("Keeping modified file {}", file.display());
                    return Ok(());
                }
            }
            tx.file(dir, None, &file, true)?;
            for dir in file.ancestors().skip(1).take_while(|dir| *dir != root) {
                dirs.insert(dir.to_owned());
            }
            Ok(())
        };
        if let Some(files) = &self.files {
            for (name, hash) in files {
                remove(name, Some(hash))?;
            }
            if keep.is_none() {
                remove(MANIFEST, None)?;
            }
        } else if keep.is_none() {
            // Pre-manifest installs cannot prove ownership of generic Flutter
            // DLLs, assets or driver directories. Leave those untouched.
            for name in [
                installed_exe_name(),
                "libidesk.dll".into(),
                "idesk_privacy_window.dll".into(),
            ] {
                remove(&name, None)?;
            }
        }
        if keep.is_none() {
            if let Ok(broker) = get_system_executable("RuntimeBroker.exe") {
                if let Ok(hash) = digest(&broker) {
                    if let Err(err) = remove(WIN_TOPMOST_INJECTED_PROCESS_EXE, Some(&hash)) {
                        log::warn!("Keeping optional runtime broker: {err}");
                    }
                }
            }
            remove(&format!("Uninstall {}.lnk", crate::get_app_name()), None)?;
        }
        for dir in dirs.iter().rev() {
            commands.push_str(&format!("rd \"{}\" 2>nul\n", dir.display()));
        }
        if keep.is_none() {
            commands.push_str(&format!("rd \"{path}\" 2>nul\n"));
        }
        Ok(commands)
    }
}

// A directly unpacked Windows distribution has no portable metadata. Restrict
// this fallback to the runner and the runtime directories shipped by the build.
fn unpacked_files(
    root: &Path,
    dir: &Path,
    runner: &Path,
    names: &mut Vec<String>,
) -> ResultType<()> {
    for entry in fs::read_dir(dir)? {
        let file = entry?.path();
        let name = path_for_cmd_environment(file.strip_prefix(root)?)?;
        if dir == root
            && file != runner
            && !matches!(name, "data" | "drivers" | "usbmmidd_v2" | "custom.txt")
            && !name.to_ascii_lowercase().ends_with(".dll")
        {
            continue;
        }
        let meta = fs::symlink_metadata(&file)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("Unexpected reparse point in package");
        }
        if meta.is_dir() {
            unpacked_files(root, &file, runner, names)?;
        } else {
            names.push(relative(name)?);
        }
    }
    Ok(())
}

fn package_files(root: &Path, runner: &Path) -> ResultType<Vec<String>> {
    let meta = root.join("meta.toml");
    let mut names = Vec::new();
    if regular_file(&meta)? {
        let content = fs::read_to_string(meta)?;
        for line in content.lines() {
            if let Some(entry) = line.strip_prefix("payload = ") {
                let (_, name) = entry
                    .split_once(' ')
                    .ok_or_else(|| anyhow!("Invalid package index"))?;
                names.push(relative(name)?);
            }
        }
    } else if source_is_portable(root) {
        bail!("Missing portable package index");
    } else {
        unpacked_files(root, root, runner, &mut names)?;
    }
    if !names.iter().any(|name| root.join(name) == runner) {
        bail!("Package metadata does not identify the current executable");
    }
    Ok(names)
}

fn source_is_portable(root: &Path) -> bool {
    root.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.starts_with("payload-"))
}

fn check_target(root: &Path, name: &str, previous: Option<&InstalledFiles>) -> ResultType<()> {
    let file = root.join(name);
    if regular_file(&file)? {
        let owned = match previous {
            None => false,
            // Legacy upgrades replace only known runtime locations. A cache
            // index must not grant overwrite rights to arbitrary user files.
            Some(InstalledFiles { files: None }) => {
                name == installed_exe_name()
                    || name == format!("Uninstall {}.lnk", crate::get_app_name())
                    || name == WIN_TOPMOST_INJECTED_PROCESS_EXE
                    || name.to_ascii_lowercase().ends_with(".dll")
                    || name.starts_with(r"data\")
                    || name.starts_with(r"drivers\RustDeskPrinterDriver\")
                    || name.starts_with(r"usbmmidd_v2\")
            }
            Some(InstalledFiles { files: Some(files) }) => {
                if let Some(hash) = files.get(name) {
                    digest(&file)? == *hash
                } else {
                    matches!(name, MANIFEST | WIN_TOPMOST_INJECTED_PROCESS_EXE)
                        || name == format!("Uninstall {}.lnk", crate::get_app_name())
                }
            }
        };
        if !owned {
            bail!(
                "Refusing to overwrite an unowned or modified file: {}",
                file.display()
            );
        }
    }
    Ok(())
}

fn check_copy(
    root: &Path,
    name: &str,
    previous: Option<&InstalledFiles>,
    retry: bool,
    expected: &str,
) -> ResultType<()> {
    let file = root.join(name);
    if retry && regular_file(&file)? && digest(&file)? == expected {
        return Ok(());
    }
    check_target(root, name, previous)
}

fn keep_custom_policy(
    root: &Path,
    previous: Option<&InstalledFiles>,
    files: &mut Files,
) -> ResultType<()> {
    if files.keys().any(|name| name.eq_ignore_ascii_case("custom.txt")) {
        return Ok(());
    }
    if let Some(old) = previous.and_then(|p| p.files.as_ref()) {
        if let Some((name, hash)) = old
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("custom.txt"))
        {
            let file = root.join(name);
            if regular_file(&file)? && digest(&file)? == *hash {
                files.insert(name.clone(), hash.clone());
            }
        }
    }
    Ok(())
}

pub(super) struct Prepared {
    pub tx: Transaction,
    pub commands: InstallCommands,
    pub cleanup: String,
}

pub(super) fn prepare(
    runner: &Path,
    path: &str,
    key: &str,
    previous: Option<&InstalledFiles>,
    update: bool,
) -> ResultType<Prepared> {
    validate_root(path)?;
    let root = Path::new(path);
    let source = runner
        .parent()
        .ok_or_else(|| anyhow!("Missing package directory"))?;
    validate_install_value(path_for_cmd_environment(runner)?)?;
    if root.try_exists()? && source.canonicalize()? == root.canonicalize()? {
        bail!("Cannot install over the running package");
    }
    let mut files = Files::new();
    let mut tx = Transaction::default();
    let dir = tx.volume(path);
    let mut dirs = BTreeSet::new();
    for name in package_files(source, runner)? {
        let src = source.join(&name);
        if !regular_file(&src)? {
            bail!("Missing payload file: {name}");
        }
        let name = if src == runner {
            installed_exe_name()
        } else {
            name
        };
        if name.eq_ignore_ascii_case(WIN_TOPMOST_INJECTED_PROCESS_EXE) {
            continue;
        }
        let dst = root.join(&name);
        if let Some(dir) = dst.parent().filter(|dir| *dir != root) {
            if dirs.insert(dir.to_owned()) {
                tx.stage.push_str(&format!(
                    "if not exist \"{0}\\\" md \"{0}\"\nif not exist \"{0}\\\" exit /b 1\n",
                    dir.display()
                ));
            }
        }
        tx.file(&dir, Some(&src), &dst, regular_file(&dst)?)?;
        files.insert(name, digest(&src)?);
    }

    let app = crate::get_app_name();
    if !update {
        check_target(root, &format!("Uninstall {app}.lnk"), previous)?;
    }
    let icon = ProtectedInstallFile::new(&directory::path()?.with_extension("png"), ICON_BYTES)?;
    let toast = root.join(TOAST_ICON);
    tx.file(&dir, Some(icon.path()), &toast, regular_file(&toast)?)?;
    files.insert(TOAST_ICON.into(), sha256_reader_hex(&mut &ICON_BYTES[..])?);
    keep_custom_policy(root, previous, &mut files)?;
    let bytes = serde_json::to_vec(&files)?;
    let hash = sha256_reader_hex(&mut bytes.as_slice())?;
    let retry = pending_digest(key, path)?.as_deref() == Some(hash.as_str());
    for (name, expected) in &files {
        check_copy(root, name, previous, retry, expected)?;
    }
    check_copy(root, MANIFEST, previous, retry, &hash)?;
    let cleanup = match previous {
        Some(old) => old.retire(&mut tx, path, &dir, Some(&files))?,
        None => String::new(),
    };
    let manifest = ProtectedInstallFile::new(&directory::path()?.with_extension("json"), &bytes)?;
    let dest = root.join(MANIFEST);
    tx.file(&dir, Some(manifest.path()), &dest, regular_file(&dest)?)?;
    tx.apply.insert_str(0, &format!(
        "reg add {key} /f /v {PENDING} /t REG_SZ /d \"{hash}:{path}\" || exit /b 1\n"
    ));
    let aumid = format!(r"HKEY_LOCAL_MACHINE\Software\Classes\AppUserModelId\{TOAST_APP_ID}");
    tx.apply.push_str(&format!(
        "reg add {key} /f /v {DIGEST} /t REG_SZ /d {hash} || exit /b 1\n"
    ));
    let mut script = format!(
        "reg add {aumid} /f /v DisplayName /t REG_EXPAND_SZ /d \"{app}\"\n\
         reg add {aumid} /f /v IconUri /t REG_EXPAND_SZ /d \"{path}\\{TOAST_ICON}\"\n"
    );
    // Some Windows editions have no RuntimeBroker. The helper is optional,
    // and an existing copy is maintained separately by the privacy feature.
    if let Ok(broker) = get_system_executable("RuntimeBroker.exe") {
        let dst = root.join(WIN_TOPMOST_INJECTED_PROCESS_EXE);
        if broker.is_file() && matches!(regular_file(&dst), Ok(false)) {
            if let (Ok(src), Ok(dst)) = (path_for_cmd_environment(&broker), path_for_cmd_environment(&dst)) {
                script.push_str(&format!("copy /B /Y \"{src}\" \"{dst}\" >nul\n"));
            }
        }
    }
    Ok(Prepared {
        tx,
        commands: InstallCommands {
            script,
            files: vec![manifest, icon],
        },
        cleanup,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_rejects_unsafe_names_and_unknown_roots() {
        assert_eq!(
            relative("./data/flutter_assets/font.ttf").unwrap(),
            r"data\flutter_assets\font.ttf"
        );
        for name in [
            r"..\other.exe", r"C:\Windows\file", r"\root", r"data\..\x", "file:stream",
            "folder. /note", "*.dll", "a?b", "%PUBLIC%", "file\ncommand", "",
        ] {
            assert!(relative(name).is_err(), "{name}");
        }
        for root in [r"C:\", r"C:relative", r"\\server\share", r"C:\..\folder", r"C:\*"] {
            assert!(validate_root(root).is_err(), "{root}");
        }
        validate_root(r"C:\Program Files\iDesk").unwrap();
    }

    #[test]
    fn install_and_removal_respect_user_files() {
        let root = std::env::temp_dir().join(format!("idesk-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let path = root.to_str().unwrap();
        let old = root.join("old.dll");
        let changed = root.join("edited.txt");
        let extra = root.join("user.txt");
        fs::write(&old, b"installed").unwrap();
        fs::write(&changed, b"edited").unwrap();
        fs::write(&extra, b"user").unwrap();
        let hash = digest(&old).unwrap();
        let files = Files::from([
            ("old.dll".to_owned(), hash.clone()),
            ("edited.txt".to_owned(), hash),
        ]);
        let manifest = root.join(MANIFEST);
        fs::write(&manifest, serde_json::to_vec(&files).unwrap()).unwrap();
        let expected = digest(&manifest).unwrap();
        let previous = InstalledFiles {
            files: Some(read_manifest(&manifest, &expected).unwrap()),
        };

        assert!(check_target(&root, "old.dll", None).is_err());
        assert!(check_target(&root, "old.dll", Some(&previous)).is_ok());
        let expected_file = digest(&old).unwrap();
        assert!(check_copy(&root, "old.dll", None, false, &expected_file).is_err());
        assert!(check_copy(&root, "old.dll", None, true, &expected_file).is_ok());
        assert!(check_copy(&root, "edited.txt", None, true, &expected_file).is_err());
        for name in ["edited.txt", "user.txt"] {
            assert!(check_target(&root, name, Some(&previous)).is_err());
        }
        let retiring = |owner: &InstalledFiles, keep: Option<&Files>| {
            let mut tx = Transaction::default();
            let dir = tx.volume(path);
            owner.retire(&mut tx, path, &dir, keep).unwrap();
            tx.apply
        };
        let uninstall = retiring(&previous, None);
        assert!(uninstall.contains("old.dll"));
        assert!(!uninstall.contains("edited.txt") && !uninstall.contains("user.txt"));
        assert!(!uninstall.contains("rd /s"));
        assert!(!retiring(&previous, Some(&files)).contains("old.dll"));
        let legacy = InstalledFiles { files: None };
        assert!(!retiring(&legacy, None).contains("old.dll"));
        assert!(!remove_shortcuts("menu").contains("rd /s"));
        fs::write(&manifest, b"{}").unwrap();
        assert!(read_manifest(&manifest, &expected).is_err());
        for file in [old, changed, extra, manifest] {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn upgrade_only_carries_forward_an_unchanged_registered_policy() {
        let root = std::env::temp_dir().join(format!("idesk-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let path = root.join("custom.txt");
        fs::write(&path, b"previous").unwrap();
        let old = InstalledFiles {
            files: Some(Files::from([("custom.txt".into(), digest(&path).unwrap())])),
        };
        let mut next = Files::new();
        keep_custom_policy(&root, Some(&old), &mut next).unwrap();
        assert_eq!(next["custom.txt"], digest(&path).unwrap());
        fs::write(&path, b"changed").unwrap();
        next.clear();
        keep_custom_policy(&root, Some(&old), &mut next).unwrap();
        assert!(next.is_empty());
        assert!(check_target(&root, "custom.txt", Some(&old)).is_err());
        let legacy = InstalledFiles { files: None };
        assert!(check_target(&root, "custom.txt", Some(&legacy)).is_err());
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn installer_uses_the_package_index_only() {
        let root = std::env::temp_dir().join(format!("payload-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let meta = root.join("meta.toml");
        let runner = root.join("idesk.exe");
        let extra = root.join("unrelated.dll");
        fs::write(&extra, b"keep").unwrap();
        assert!(package_files(&root, &runner).is_err());
        fs::write(&meta, "timestamp = 0\npayload = sample .\\idesk.exe\n").unwrap();
        assert_eq!(package_files(&root, &runner).unwrap(), vec!["idesk.exe"]);
        fs::remove_file(meta).unwrap();
        fs::remove_file(extra).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
