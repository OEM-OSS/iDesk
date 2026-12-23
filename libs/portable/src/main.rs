#![windows_subsystem = "windows"]

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[cfg(not(windows))]
use bin_reader::normalize_path;
use bin_reader::BinaryReader;

pub mod bin_reader;
#[cfg(windows)]
mod ui;

#[cfg(windows)]
const APP_METADATA: &[u8] = include_bytes!("../app_metadata.toml");
#[cfg(not(windows))]
const APP_METADATA: &[u8] = &[];
const APP_METADATA_CONFIG: &str = "meta.toml";
const META_LINE_PREFIX_TIMESTAMP: &str = "timestamp = ";
const META_LINE_PREFIX_FILE: &str = "file = ";
const APP_PREFIX: &str = "idesk";
#[cfg(windows)]
const VERIFIED_UPDATE_FILE_PREFIX: &str = "idesk-verified-";
const APPNAME_RUNTIME_ENV_KEY: &str = "IDESK_APPNAME";
#[cfg(windows)]
const SET_FOREGROUND_WINDOW_ENV_KEY: &str = "SET_FOREGROUND_WINDOW";

// The extraction directory follows whatever executable the payload asks for, so a
// custom client gets its own directory instead of sharing iDesk's. Falls back to
// APP_PREFIX when no package is injected, which keeps stock builds unchanged.
fn app_dir_name(exe: &str) -> String {
    Path::new(&exe.replace('\\', "/"))
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.trim().to_lowercase())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| APP_PREFIX.to_owned())
}

fn is_timestamp_matches(dir: &Path, ts: &mut u64) -> bool {
    let Ok(app_metadata) = std::str::from_utf8(APP_METADATA) else {
        return true;
    };
    for line in app_metadata.lines() {
        if line.starts_with(META_LINE_PREFIX_TIMESTAMP) {
            if let Ok(stored_ts) = line.replace(META_LINE_PREFIX_TIMESTAMP, "").parse::<u64>() {
                *ts = stored_ts;
                break;
            }
        }
    }
    if *ts == 0 {
        return true;
    }

    if let Ok(content) = std::fs::read_to_string(dir.join(APP_METADATA_CONFIG)) {
        for line in content.lines() {
            if line.starts_with(META_LINE_PREFIX_TIMESTAMP) {
                if let Ok(stored_ts) = line.replace(META_LINE_PREFIX_TIMESTAMP, "").parse::<u64>() {
                    return *ts == stored_ts;
                }
            }
        }
    }
    false
}

fn write_meta(dir: &Path, ts: u64, package_paths: &[String], payload: &str) -> std::io::Result<()> {
    let meta_file = dir.join(APP_METADATA_CONFIG);
    let mut content = format!("{}{}\n", META_LINE_PREFIX_TIMESTAMP, ts);
    for path in package_paths {
        content.push_str(&format!("{}{}\n", META_LINE_PREFIX_FILE, path));
    }
    content.push_str(payload);
    std::fs::write(meta_file, content)
}

#[cfg(not(windows))]
fn previous_package_files(dir: &Path) -> Vec<String> {
    let Ok(content) = std::fs::read_to_string(dir.join(APP_METADATA_CONFIG)) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|line| line.strip_prefix(META_LINE_PREFIX_FILE))
        .map(|path| path.trim().to_owned())
        .collect()
}

// meta.toml is plain text in a user-writable directory, and it now drives deletion,
// so the path is rebuilt from plain components rather than joined as written. A
// prefix, root or parent component would otherwise escape the extraction directory:
// Path::join replaces the base entirely when given an absolute path.
fn resolve_within(dir: &Path, relative: &str) -> Option<PathBuf> {
    use std::path::Component;
    let mut path = dir.to_path_buf();
    let mut any = false;
    for component in Path::new(&relative.replace('\\', "/")).components() {
        match component {
            Component::Normal(part) => {
                // A drive-relative name like "C:x" parses as Normal, and only a
                // Windows host would classify "C:/..." as a Prefix, so the colon is
                // rejected outright rather than relying on the host's parser.
                let name = part.to_string_lossy();
                if name.contains([':', '*', '?']) || name.ends_with([' ', '.']) {
                    return None;
                }
                path.push(part);
                any = true;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    if any {
        Some(path)
    } else {
        None
    }
}

// A customer who drops a branding asset gets a package without it, and the file
// would otherwise linger in an existing extraction and keep being used. The wipe
// cannot cover this: it is keyed on the packer's build timestamp, which is now the
// same for every customer of a release.
#[cfg(not(windows))]
fn remove_dropped_package_files_with<F>(
    dir: &Path,
    current: &[String],
    mut remove_file: F,
) -> Vec<String>
where
    F: FnMut(&Path) -> std::io::Result<()>,
{
    let keep: std::collections::HashSet<String> =
        current.iter().map(|p| normalize_path(p)).collect();
    let mut failed = Vec::new();
    for previous in previous_package_files(dir) {
        if keep.contains(&normalize_path(&previous)) {
            continue;
        }
        let Some(path) = resolve_within(dir, &previous) else {
            continue;
        };
        if path.is_file() {
            println!("removing dropped {}", previous);
            if let Err(error) = remove_file(&path) {
                eprintln!("failed to remove dropped {}: {}", previous, error);
                failed.push(previous);
            }
        }
    }
    failed
}

#[cfg(not(windows))]
fn remove_dropped_package_files(dir: &Path, current: &[String]) -> Vec<String> {
    remove_dropped_package_files_with(dir, current, |path| std::fs::remove_file(path))
}

// A different payload (including a changed custom package) must not load
// DLLs left by a previous version. Never adopt a pre-index cache directory.
#[cfg(windows)]
fn payload_index(reader: &BinaryReader) -> Option<String> {
    let mut index = String::new();
    for file in &reader.files {
        let hash = std::str::from_utf8(file.md5_code).ok()?;
        if file.path.contains(['\r', '\n']) {
            return None;
        }
        index.push_str(&format!("payload = {hash} {}\n", file.path));
    }
    Some(index)
}

#[cfg(windows)]
fn cache_name(index: &str) -> String {
    format!("payload-{:x}", md5::compute(index.as_bytes()))
}

#[cfg(windows)]
fn cache_file(dir: &Path, name: &str) -> Option<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let path = resolve_within(dir, name)?;
    for part in path.ancestors() {
        match std::fs::symlink_metadata(part) {
            Ok(meta) if meta.file_attributes() & 0x400 != 0 => return None, // reparse point
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    Some(path)
}

#[cfg(windows)]
fn retire_cache(dir: &Path) -> Option<()> {
    use std::{collections::BTreeSet, fs};
    let meta = cache_file(dir, APP_METADATA_CONFIG)?;
    let content = fs::read_to_string(&meta).ok()?;
    let (_, index) = content.split_once("payload = ")?;
    let index = format!("payload = {index}");
    if dir.file_name()?.to_str()? != cache_name(&index) {
        return None;
    }
    let mut parents = BTreeSet::new();
    for line in index.lines() {
        let (hash, name) = line.strip_prefix("payload = ")?.split_once(' ')?;
        let file = cache_file(dir, name)?;
        if let Ok(data) = fs::read(&file) {
            if format!("{:x}", md5::compute(&data)) == hash {
                fs::remove_file(&file).ok()?;
            }
        }
        for parent in file.ancestors().skip(1).take_while(|path| *path != dir) {
            parents.insert(parent.to_owned());
        }
    }
    let broker = cache_file(dir, win::WIN_TOPMOST_INJECTED_PROCESS_EXE)?;
    if let (Ok(old), Some(system)) = (fs::read(&broker), win::runtime_broker()) {
        if fs::read(system).is_ok_and(|bytes| bytes == old) {
            let _ = fs::remove_file(broker);
        }
    }
    for parent in parents.iter().rev() {
        let _ = fs::remove_dir(parent);
    }
    let _ = fs::remove_file(meta);
    let _ = fs::remove_dir(dir);
    Some(())
}

fn setup(
    reader: BinaryReader,
    dir: Option<PathBuf>,
    clear: bool,
    _args: &Vec<String>,
    _ui: &mut bool,
) -> Result<PathBuf, String> {
    let dir = if let Some(dir) = dir {
        dir
    } else {
        // home dir
        if let Some(dir) = dirs::data_local_dir() {
            dir.join(app_dir_name(&reader.exe))
        } else {
            return Err("Cannot locate the local application data directory".into());
        }
    };

    #[cfg(windows)]
    let (dir, index, retire_from) = {
        let index = payload_index(&reader).ok_or("Invalid portable payload index")?;
        let current = cache_file(&dir, &cache_name(&index)).ok_or("Unsafe extraction directory")?;
        let checked = |name: &str| {
            cache_file(&current, name).ok_or_else(|| format!("Unsafe extraction path: {name}"))
        };
        checked(APP_METADATA_CONFIG)?;
        checked(win::WIN_TOPMOST_INJECTED_PROCESS_EXE)?;
        let runner = checked(&reader.exe)?;
        let mut has_runner = false;
        for file in &reader.files {
            has_runner |= checked(&file.path)? == runner;
        }
        if !has_runner {
            return Err("Portable package has no matching executable".into());
        }
        let retire_from = (clear || !current.join(APP_METADATA_CONFIG).exists()).then_some(dir);
        (current, index, retire_from)
    };
    let mut ts = 0;
    if !is_timestamp_matches(&dir, &mut ts) || clear {
        #[cfg(windows)]
        if _args.is_empty() {
            *_ui = true;
            ui::setup();
        }
        #[cfg(not(windows))]
        std::fs::remove_dir_all(&dir).ok();
    }
    #[cfg(not(windows))]
    let (metadata_paths, index) = {
        let mut paths = reader.package_paths.clone();
        paths.extend(remove_dropped_package_files(&dir, &reader.package_paths));
        (paths, String::new())
    };
    for file in reader.files.iter() {
        file.write_to_file(&dir)
            .map_err(|err| format!("Failed to extract {}: {err}", file.path))?;
    }
    #[cfg(windows)]
    {
        write_meta(&dir, ts, &reader.package_paths, &index)
            .map_err(|err| format!("Failed to write package index: {err}"))?;
        win::copy_runtime_broker(&dir);
        // Keep the last working cache until its replacement has been verified.
        if let Some(entries) = retire_from.and_then(|root| std::fs::read_dir(root).ok()) {
            for entry in entries.flatten() {
                if entry.path() != dir && entry.file_name().to_string_lossy().starts_with("payload-") {
                    let _ = retire_cache(&entry.path());
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = write_meta(&dir, ts, &metadata_paths, &index);
    #[cfg(linux)]
    reader.configure_permission(&dir);
    Ok(dir.join(&reader.exe))
}

fn use_null_stdio() -> bool {
    #[cfg(windows)]
    {
        // When running in CMD on Windows 7, using Stdio::inherit() with spawn returns an "invalid handle" error.
        // Since using Stdio::null() didn’t cause any issues, and determining whether the program is launched from CMD or by double-clicking would require calling more APIs during startup, we also use Stdio::null() when launched by double-clicking on Windows 7.
        let is_windows_7 = is_windows_7();
        println!("is windows7: {}", is_windows_7);
        return is_windows_7;
    }
    #[cfg(not(windows))]
    false
}

#[cfg(windows)]
fn is_windows_7() -> bool {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    unsafe {
        let mut version_info = OSVERSIONINFOW::default();
        version_info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;

        if RtlGetVersion(&mut version_info).is_ok() {
            // Windows 7 is version 6.1
            println!(
                "Windows version: {}.{}",
                version_info.dwMajorVersion, version_info.dwMinorVersion
            );
            return version_info.dwMajorVersion == 6 && version_info.dwMinorVersion == 1;
        }
    }
    false
}

fn execute(path: PathBuf, args: Vec<String>, _ui: bool) -> Result<(), String> {
    println!("executing {}", path.display());
    // setup env
    let exe = std::env::current_exe().unwrap_or_default();
    let exe_name = exe.file_name().unwrap_or_default();
    // run executable
    let mut cmd = Command::new(path);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
        if _ui {
            cmd.env(SET_FOREGROUND_WINDOW_ENV_KEY, "1");
        }
    }

    cmd.env(APPNAME_RUNTIME_ENV_KEY, exe_name);
    if use_null_stdio() {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    } else {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
    }
    let _child = cmd.spawn().map_err(|err| format!("Failed to launch iDesk: {err}"))?;

    #[cfg(windows)]
    if _ui {
        unsafe {
            winapi::um::winuser::AllowSetForegroundWindow(_child.id() as u32);
        }
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let mut args = Vec::new();
    let mut arg_exe = Default::default();
    let mut i = 0;
    for arg in std::env::args() {
        if i == 0 {
            arg_exe = arg.clone();
        } else {
            args.push(arg);
        }
        i += 1;
    }
    let click_setup = args.is_empty() && arg_exe.to_lowercase().ends_with("install.exe");
    #[cfg(windows)]
    let quick_support = args.is_empty() && win::is_quick_support_exe(&arg_exe);
    #[cfg(not(windows))]
    let quick_support = false;

    #[cfg(windows)]
    if args.first().is_some_and(|arg| arg == "--update") {
        if let Err(err) = win::schedule_verified_update_cleanup() {
            eprintln!("Failed to schedule verified update file cleanup: {}", err);
        }
    }

    let mut ui = false;
    let reader = BinaryReader::new()?;
    let exe = setup(
        reader,
        None,
        click_setup || args.contains(&"--silent-install".to_owned()),
        &args,
        &mut ui,
    )?;
    if click_setup {
        args = vec!["--install".to_owned()];
    } else if quick_support {
        args = vec!["--quick_support".to_owned()];
    }
    execute(exe, args, ui)
}

#[cfg(windows)]
mod win {
    use std::{fs, os::windows::process::CommandExt, path::Path, process::Command};

    // Used for privacy mode(magnifier impl).
    pub const WIN_TOPMOST_INJECTED_PROCESS_EXE: &'static str = "RuntimeBroker_idesk.exe";

    pub(super) fn runtime_broker() -> Option<std::path::PathBuf> {
        use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut buffer = [0u16; 260];
        let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
        if len == 0 || len >= buffer.len() {
            return None;
        }
        let dir = String::from_utf16(&buffer[..len]).ok()?;
        let path = Path::new(&dir).join("RuntimeBroker.exe");
        path.is_file().then_some(path)
    }

    pub(super) fn schedule_verified_update_cleanup() -> std::io::Result<()> {
        use windows::{
            core::{HSTRING, PCWSTR},
            Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT},
        };

        let current_exe = std::env::current_exe()?;
        let is_verified_update = current_exe
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.starts_with(super::VERIFIED_UPDATE_FILE_PREFIX) && name.ends_with(".exe")
            });
        if !is_verified_update {
            return Ok(());
        }

        unsafe {
            MoveFileExW(
                &HSTRING::from(current_exe.as_path()),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            )
        }
        .map_err(std::io::Error::other)
    }

    pub(super) fn copy_runtime_broker(dir: &Path) {
        let Some(src) = runtime_broker() else {
            return;
        };
        let tgt = WIN_TOPMOST_INJECTED_PROCESS_EXE;
        let target_file = dir.join(tgt);
        if target_file.exists() {
            if let (Ok(src_file), Ok(tgt_file)) = (fs::read(&src), fs::read(&target_file)) {
                let src_md5 = format!("{:x}", md5::compute(&src_file));
                let tgt_md5 = format!("{:x}", md5::compute(&tgt_file));
                if src_md5 == tgt_md5 {
                    return;
                }
            }
        }
        let _allow_err = Command::new(src.with_file_name("taskkill.exe"))
            .args(&["/F", "/IM", "RuntimeBroker_idesk.exe"])
            .creation_flags(winapi::um::winbase::CREATE_NO_WINDOW)
            .output();
        let _allow_err = std::fs::copy(src, &target_file);
    }

    /// Check if the executable is a Quick Support version.
    /// Note: This function must be kept in sync with `src/core_main.rs`.
    #[inline]
    pub(super) fn is_quick_support_exe(exe: &str) -> bool {
        let exe = exe.to_lowercase();
        exe.contains("-qs-") || exe.contains("-qs.exe") || exe.contains("_qs.exe")
    }
}

#[cfg(test)]
mod meta_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn stale_cache_cleanup_preserves_user_files_and_rejects_edited_metadata() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("idesk-cache-test-{}", std::process::id()));
        let hash = format!("{:x}", md5::compute(b"shipped"));
        let index = format!("payload = {hash} app.dll\npayload = {hash} changed.txt\n");
        let dir = root.join(cache_name(&index));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&dir).unwrap();
        let extra = dir.join("notes.txt");
        let changed = dir.join("changed.txt");
        let installed = dir.join("app.dll");
        fs::write(&extra, b"shipped").unwrap();
        fs::write(&changed, b"changed").unwrap();
        fs::write(&installed, b"shipped").unwrap();
        write_meta(&dir, 1, &[], &format!("{index}payload = {hash} notes.txt\n")).unwrap();
        assert!(retire_cache(&dir).is_none());
        assert!(extra.exists() && installed.exists());
        write_meta(&dir, 1, &[], &index).unwrap();
        retire_cache(&dir).unwrap();
        assert!(!installed.exists() && extra.exists() && changed.exists());
        fs::remove_file(extra).unwrap();
        fs::remove_file(changed).unwrap();
        fs::remove_dir(dir).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn resolve_within_rejects_paths_that_escape() {
        let base = Path::new("/base");
        assert_eq!(
            resolve_within(base, "./data/logo.png"),
            Some(base.join("data").join("logo.png"))
        );
        assert_eq!(
            resolve_within(base, ".\\data\\logo.png"),
            Some(base.join("data").join("logo.png"))
        );
        // meta.toml is user-writable, so these must not reach remove_file.
        assert_eq!(resolve_within(base, "../../etc/passwd"), None);
        assert_eq!(resolve_within(base, "/etc/passwd"), None);
        assert_eq!(resolve_within(base, "C:\\Windows\\System32\\x.dll"), None);
        assert_eq!(resolve_within(base, "."), None);
        assert_eq!(resolve_within(base, ""), None);
    }
}
