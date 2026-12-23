//! Stage every replacement before stopping iDesk. Only move files whose
//! ownership has been checked by installer_manifest, on their original volume.
//! The rollback copies must outlive automatic cleanup of the BAT handoff.
use super::{installer_shell::path_for_cmd_environment, SERVICE_NAME, WIN_TOPMOST_INJECTED_PROCESS_EXE};
use hbb_common::ResultType;
use std::path::Path;

/// The installer runner is the new package, even when the installed runner
/// predates --service-control. Always wait for the SCM transition to finish.
pub(super) fn service(runner: &str, op: &str, failure: &str) -> String {
    format!(
        "start \"\" /b /wait \"{runner}\" --service-control {op} \"{SERVICE_NAME}\"\n\
         if not \"%errorlevel%\"==\"0\" {failure}\n"
    )
}

pub(super) fn close_apps(kill_self: bool) -> String {
    let filter = if kill_self {
        String::new()
    } else {
        format!(" /FI \"PID ne {}\"", super::get_current_pid())
    };
    format!(
        "taskkill /F /IM {WIN_TOPMOST_INJECTED_PROCESS_EXE}\ntaskkill /F /IM {}{filter}\n",
        super::installed_exe_name()
    )
}

/// Keep the old registration in HKLM. A writable .reg file must never
/// become input to the elevated batch. Do not remove an existing key on
/// rollback: restore its values, including a possibly absent legacy digest.
pub(super) fn checkpoint(tx: &mut Transaction, key: &str, existing: bool) -> String {
    if !existing {
        tx.undo.push_str(&format!(
            "reg delete {key} /f >nul 2>&1\n"
        ));
        return String::new();
    }
    let saved = format!(r"HKEY_LOCAL_MACHINE\Software\iDesk\Recovery\{}", uuid::Uuid::new_v4().simple());
    tx.stage.push_str(&format!(
        "reg copy {key} {saved} /s /f >nul || exit /b 1\n"
    ));
    tx.undo.push_str(&format!(
        "reg delete {key} /v InstallManifestSHA256 /f >nul 2>&1\n\
         reg delete {key} /v PendingInstallManifest /f >nul 2>&1\n\
         reg copy {saved} {key} /s /f >nul || set \"IDESK_ROLLBACK_FAILED=1\"\n"
    ));
    let cleanup = format!("reg delete {saved} /f >nul 2>&1\n");
    tx.finish.push_str(&cleanup);
    format!("if not defined IDESK_ROLLBACK_FAILED {cleanup}")
}

#[derive(Default)]
pub(super) struct Transaction {
    pub stage: String,
    pub apply: String,
    pub undo: String,
    pub finish: String,
    discard: String,
    dirs: String,
    volumes: Vec<String>,
    index: usize,
}

impl Transaction {
    /// Each destination volume has its own flat, exclusive staging directory.
    pub fn volume(&mut self, root: &str) -> String {
        let dir = format!(r"{root}\.idesk-{}", uuid::Uuid::new_v4().simple());
        let id = self.volumes.len();
        self.volumes.push(dir.clone());
        self.stage.push_str(&format!(
            "md \"{dir}\" || exit /b 1\nset \"IDESK_DIR_{id}=1\"\n"
        ));
        self.dirs.push_str(&format!(
            "if defined IDESK_DIR_{id} rd \"{dir}\" 2>nul\n\
             if defined IDESK_DIR_{id} if exist \"{dir}\\\" echo iDesk: Check remaining files in \"{dir}\" 1>&2\n"
        ));
        dir
    }

    /// Mark an installed file for replacement or removal. An unavailable file
    /// aborts the whole swap, including an uninstall, without losing its entry.
    pub fn file(
        &mut self,
        dir: &str,
        src: Option<&Path>,
        dst: &Path,
        existed: bool,
    ) -> ResultType<()> {
        let dst = path_for_cmd_environment(dst)?;
        let slot = format!(r"{dir}\{}", self.index);
        self.index += 1;
        if let Some(src) = src {
            let src = path_for_cmd_environment(src)?;
            let id = self.volumes.iter().position(|path| path == dir)
                .ok_or_else(|| hbb_common::anyhow::anyhow!("Unknown staging directory"))?;
            self.stage.push_str(&format!(
                "copy /B /V /Y \"{src}\" \"{slot}.new\" >nul || exit /b 1\n\
                 fc /B \"{src}\" \"{slot}.new\" >nul || exit /b 1\n"
            ));
            self.discard.push_str(&format!(
                "if defined IDESK_DIR_{id} if exist \"{slot}.new\" del /f /q \"{slot}.new\"\n"
            ));
        }
        if existed {
            self.apply.push_str(&format!(
                "move /Y \"{dst}\" \"{slot}.old\" >nul || exit /b 1\n"
            ));
            self.undo.push_str(&format!(
                "if exist \"{slot}.old\" move /Y \"{slot}.old\" \"{dst}\" >nul\n\
                 if exist \"{slot}.old\" set \"IDESK_ROLLBACK_FAILED=1\"\n"
            ));
            self.finish.push_str(&format!(
                "del /f /q \"{slot}.old\" >nul 2>&1\n\
                 if exist \"{slot}.old\" del /f /q \"{slot}.old\"\n"
            ));
        } else {
            self.apply.push_str(&format!("if exist \"{dst}\" exit /b 1\n"));
            // A missing staged file means that this install placed it.
            self.undo.push_str(&format!(
                "if not exist \"{slot}.new\" if exist \"{dst}\" move /Y \"{dst}\" \"{slot}.new\" >nul\n\
                 if not exist \"{slot}.new\" if exist \"{dst}\" set \"IDESK_ROLLBACK_FAILED=1\"\n"
            ));
        }
        if src.is_some() {
            self.apply.push_str(&format!(
                "move /Y \"{slot}.new\" \"{dst}\" >nul || exit /b 1\n"
            ));
        }
        Ok(())
    }

    /// Subroutines catch EXIT /B from the existing service and registry steps.
    /// Never pass a user path to CALL (cmd would expand it a second time).
    pub fn script(
        self,
        stop: &str,
        activate: &str,
        before_undo: &str,
        resume: &str,
        after_commit: &str,
        on_error: &str,
    ) -> String {
        let init = (0..self.volumes.len())
            .map(|id| format!("set \"IDESK_DIR_{id}=\"\n"))
            .collect::<String>();
        format!(
            r#"set "IDESK_ROLLBACK_FAILED="
set "IDESK_ACTIVATING="
{init}call :idesk_stage
if not "%errorlevel%"=="0" goto :idesk_failed
call :idesk_stop
if not "%errorlevel%"=="0" goto :idesk_resume
call :idesk_apply
if not "%errorlevel%"=="0" goto :idesk_rollback
{finish}{dirs}{after_commit}
exit /b 0
:idesk_rollback
if not defined IDESK_ACTIVATING goto :idesk_restore_files
{before_undo}
:idesk_restore_files
{undo}
:idesk_resume
{resume}
:idesk_failed
{discard}{dirs}{on_error}
if defined IDESK_ROLLBACK_FAILED exit /b 2
exit /b 1
:idesk_stage
{stage}
exit /b 0
:idesk_stop
{stop}
exit /b 0
:idesk_apply
{apply}set "IDESK_ACTIVATING=1"
{activate}
exit /b 0
"#,
            stage = self.stage,
            apply = self.apply,
            finish = self.finish,
            undo = self.undo,
            dirs = self.dirs,
            discard = self.discard,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::windows::fs::OpenOptionsExt, process::Command};

    // Exercise the actual generated swap and failure branches with isolated
    // dummy files. Never touch a real installation, registry entry or service.
    #[test]
    fn swap_and_uninstall_restore_owned_files_on_failure() -> ResultType<()> {
        for case in ["staging", "locked", "uninstall", "activation", "success"] {
            let root = std::env::temp_dir().join(format!("iDesk tx {}", uuid::Uuid::new_v4()));
            fs::create_dir(&root)?;
            let first = root.join("first.dll");
            let last = root.join("last.dll");
            let other = root.join("user.txt");
            let new = root.join("source.dll");
            for file in [&first, &last, &other] {
                fs::write(file, b"original")?;
            }
            if case != "staging" {
                fs::write(&new, b"new")?;
            }
            let lock = if matches!(case, "locked" | "uninstall") {
                Some(fs::OpenOptions::new().read(true).share_mode(0).open(&last)?)
            } else {
                None
            };
            let mut tx = Transaction::default();
            let dir = tx.volume(path_for_cmd_environment(&root)?);
            for file in [&first, &last] {
                tx.file(&dir, (case != "uninstall").then_some(new.as_path()), file, true)?;
            }
            let script = tx.script(
                "echo stopped>stopped",
                if case == "activation" { "exit /b 1" } else { "" },
                "echo undo>deactivated",
                "echo resumed>resumed",
                "echo committed>committed",
                "",
            );
            let bat = format!("@echo off\nsetlocal EnableExtensions DisableDelayedExpansion\nchcp 65001>nul\n{script}");
            fs::write(root.join("tx.cmd"), bat.replace('\n', "\r\n"))?;
            let result = Command::new(super::super::installer_shell::get_system_executable("cmd.exe")?)
                .current_dir(&root)
                .args(["/D", "/V:OFF", "/C", "tx.cmd"])
                .output()?;
            drop(lock);
            let success = case == "success";
            assert_eq!(result.status.code(), Some(if success { 0 } else { 1 }), "{case}: {result:?}");
            for file in [&first, &last] {
                assert_eq!(fs::read_to_string(file)?, if success { "new" } else { "original" });
            }
            assert_eq!(fs::read_to_string(other)?, "original");
            assert_eq!(root.join("stopped").exists(), case != "staging");
            assert_eq!(root.join("resumed").exists(), case != "staging" && !success);
            assert_eq!(root.join("deactivated").exists(), case == "activation");
            assert_eq!(root.join("committed").exists(), success);
            assert!(!Path::new(&dir).exists());
            fs::remove_dir_all(root)?;
        }
        Ok(())
    }
}
