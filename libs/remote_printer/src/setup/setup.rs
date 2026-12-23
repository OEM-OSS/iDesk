use super::{
    driver::{get_installed_driver_version, install_driver},
    port::{check_add_local_port, check_delete_local_port},
    printer::{add_printer, delete_printer, is_printer_added},
};
use hbb_common::{allow_err, bail, lazy_static, log, ResultType};
use std::{path::PathBuf, sync::Mutex};
use windows_strings::PCWSTR;

lazy_static::lazy_static!(
    static ref SETUP_MTX: Mutex<()> = Mutex::new(());
);

fn get_driver_inf_abs_path() -> ResultType<PathBuf> {
    use crate::RD_DRIVER_INF_PATH;

    let exe_file = std::env::current_exe()?;
    let abs_path = match exe_file.parent() {
        Some(parent) => parent.join(RD_DRIVER_INF_PATH),
        None => bail!(
            "Invalid exe parent for {}",
            exe_file.to_string_lossy().as_ref()
        ),
    };
    if !abs_path.exists() {
        bail!(
            "The driver inf file \"{}\" does not exists",
            RD_DRIVER_INF_PATH
        )
    }
    Ok(abs_path)
}

// Note: This function must be called in a separate thread.
// Because many functions in this module are blocking or synchronous.
// Calling this function from a thread that manages interaction with the user interface could make the application appear to be unresponsive.
// Use the installed, signed driver if present. Only the queue and port belong to iDesk.
pub fn install_update_printer(app_name: &str) -> ResultType<()> {
    let printer_name = crate::get_printer_name(app_name);
    let driver_name = crate::get_driver_name();
    let port = crate::get_port_name(app_name);
    let rd_printer_name = PCWSTR::from_raw(printer_name.as_ptr());
    let rd_printer_driver_name = PCWSTR::from_raw(driver_name.as_ptr());
    let rd_printer_port = PCWSTR::from_raw(port.as_ptr());

    let _lock = SETUP_MTX.lock().unwrap();

    check_add_local_port(&rd_printer_port)?;

    if get_installed_driver_version(&rd_printer_driver_name)?.is_none() {
        let inf_file = get_driver_inf_abs_path()?;
        let inf_file: Vec<u16> = inf_file
            .to_string_lossy()
            .as_ref()
            .encode_utf16()
            .chain(Some(0).into_iter())
            .collect();
        install_driver(&rd_printer_driver_name, inf_file.as_ptr())?;
    }
    if !is_printer_added(&rd_printer_name)? {
        add_printer(&rd_printer_name, &rd_printer_driver_name, &rd_printer_port)?;
    }

    Ok(())
}

pub fn uninstall_printer(app_name: &str) {
    let printer_name = crate::get_printer_name(app_name);
    let port = crate::get_port_name(app_name);
    let rd_printer_name = PCWSTR::from_raw(printer_name.as_ptr());
    let rd_printer_port = PCWSTR::from_raw(port.as_ptr());

    let _lock = SETUP_MTX.lock().unwrap();

    allow_err!(delete_printer(&rd_printer_name));
    allow_err!(check_delete_local_port(&rd_printer_port));
}
