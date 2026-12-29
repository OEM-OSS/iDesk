use hbb_common::{bail, log, ResultType};
use std::{
    io::Error,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, Sender},
        Condvar, Mutex,
    },
    thread::{self, JoinHandle},
};
use winapi::{
    ctypes::c_int,
    shared::{
        minwindef::{DWORD, FALSE, HMODULE, LOBYTE, LPARAM, LRESULT, UINT, WPARAM},
        ntdef::NULL,
        windef::HHOOK,
    },
    um::{libloaderapi::GetModuleHandleExA, processthreadsapi::GetCurrentThreadId, winuser::*},
};

const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 2;
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4;

const WM_USER_EXIT_HOOK: u32 = WM_USER + 1;

struct HookThread {
    id: DWORD,
    worker: JoinHandle<()>,
}

enum HookState {
    Idle,
    Running(HookThread),
    Stopping,
}

type Lifecycle = (Mutex<HookState>, Condvar);
static HOOK: Lifecycle = (Mutex::new(HookState::Idle), Condvar::new());

fn do_hook() -> ResultType<(HHOOK, HHOOK)> {
    unsafe {
        let mut hm_keyboard = 0 as HMODULE;
        if 0 == GetModuleHandleExA(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            DefWindowProcA as _,
            &mut hm_keyboard as _,
        ) {
            bail!("Failed to GetModuleHandleExA, error: {}", Error::last_os_error());
        }
        let mut hm_mouse = 0 as HMODULE;
        if 0 == GetModuleHandleExA(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            DefWindowProcA as _,
            &mut hm_mouse as _,
        ) {
            bail!("Failed to GetModuleHandleExA, error: {}", Error::last_os_error());
        }

        let hook_keyboard = SetWindowsHookExA(
            WH_KEYBOARD_LL,
            Some(privacy_mode_hook_keyboard),
            hm_keyboard,
            0,
        );
        if hook_keyboard.is_null() {
            bail!("SetWindowsHookExA keyboard, error {}", Error::last_os_error());
        }

        let hook_mouse = SetWindowsHookExA(WH_MOUSE_LL, Some(privacy_mode_hook_mouse), hm_mouse, 0);
        if hook_mouse.is_null() {
            let error = Error::last_os_error();
            if FALSE == UnhookWindowsHookEx(hook_keyboard) {
                // Fatal error
                log::error!(
                    " UnhookWindowsHookEx keyboard, error {}",
                    Error::last_os_error()
                );
            }
            bail!("SetWindowsHookExA mouse, error {}", error);
        }

        Ok((hook_keyboard, hook_mouse))
    }
}

fn run_hook(ready: Sender<ResultType<DWORD>>) {
    let (keyboard, mouse) = match do_hook() {
        Ok(hooks) => hooks,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        // A thread cannot receive PostThreadMessage until it has a message queue.
        PeekMessageA(&mut msg, NULL as _, 0, 0, PM_NOREMOVE);
        if ready.send(Ok(GetCurrentThreadId())).is_ok() {
            while GetMessageA(&mut msg, NULL as _, 0, 0) > 0 {
                if msg.message == WM_USER_EXIT_HOOK {
                    break;
                }
                TranslateMessage(&msg);
                DispatchMessageA(&msg);
            }
        }
        if FALSE == UnhookWindowsHookEx(keyboard) {
            log::error!("Failed UnhookWindowsHookEx keyboard, error {}", Error::last_os_error());
        }
        if FALSE == UnhookWindowsHookEx(mouse) {
            log::error!("Failed UnhookWindowsHookEx mouse, error {}", Error::last_os_error());
        }
    }
}

pub fn hook() -> ResultType<()> {
    let mut state = HOOK.0.lock().unwrap();
    match &*state {
        HookState::Idle => {}
        HookState::Running(hook) if hook.worker.is_finished() => {}
        _ => bail!("Already hooked"),
    }
    let (tx, rx) = channel();
    let worker = thread::Builder::new().name("privacy-hook".into()).spawn(move || run_hook(tx))?;
    // The worker never takes the lifecycle mutex or the privacy-mode mutex.
    let ready = rx.recv().unwrap_or_else(|error| Err(error.into()));
    match ready {
        Ok(id) => {
            *state = HookState::Running(HookThread { id, worker });
            Ok(())
        }
        Err(error) => {
            *state = HookState::Idle;
            drop(state);
            let _ = worker.join();
            Err(error)
        }
    }
}

fn stop_hook(lifecycle: &Lifecycle, post: impl FnOnce(DWORD) -> ResultType<()>) -> ResultType<()> {
    let (lock, stopped) = lifecycle;
    let mut state = lock.lock().unwrap();
    if matches!(*state, HookState::Stopping) {
        while matches!(*state, HookState::Stopping) {
            state = stopped.wait(state).unwrap();
        }
        // This request belonged to the previous generation, even if another
        // hook was installed before this waiter reacquired the mutex.
        return Ok(());
    }
    let HookState::Running(hook) = &*state else { return Ok(()) };
    if hook.worker.thread().id() == thread::current().id() {
        bail!("Cannot join the current hook thread");
    }
    if !hook.worker.is_finished() {
        // A failed post leaves the live worker available for another attempt.
        post(hook.id)?;
    }
    let HookState::Running(hook) = std::mem::replace(&mut *state, HookState::Stopping) else {
        unreachable!()
    };
    drop(state);
    let joined = hook.worker.join();
    *lock.lock().unwrap() = HookState::Idle;
    stopped.notify_all();
    if joined.is_err() {
        bail!("Privacy hook thread panicked");
    }
    Ok(())
}

pub fn unhook() -> ResultType<()> {
    stop_hook(&HOOK, |id| {
        if unsafe { PostThreadMessageA(id, WM_USER_EXIT_HOOK, 0, 0) } == FALSE {
            bail!("Failed to post message to exit hook, error {}", Error::last_os_error());
        }
        Ok(())
    })
}

// Ctrl+P runs on the thread that turn_off_privacy must join. Never wait
// for PRIVACY_MODE here: another caller may already hold it during unhook.
fn request_privacy_exit() {
    static PENDING: AtomicBool = AtomicBool::new(false);
    if PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    let caller = thread::current().id();
    let result = thread::Builder::new().name("privacy-exit".into()).spawn(move || {
        let mut mode = super::PRIVACY_MODE.lock().unwrap();
        // A delayed callback cannot disable a newly installed privacy hook.
        let current = matches!(&*HOOK.0.lock().unwrap(), HookState::Running(hook)
            if hook.worker.thread().id() == caller);
        PENDING.store(false, Ordering::Release);
        if current {
            if let Some(mode) = mode.as_mut() {
                if let Err(error) = mode.turn_off_privacy(
                    super::INVALID_PRIVACY_MODE_CONN_ID,
                    Some(super::PrivacyModeState::OffByPeer),
                ) {
                    log::error!("Failed to turn off privacy mode: {}", error);
                }
            }
        }
    });
    if let Err(error) = result {
        PENDING.store(false, Ordering::Release);
        log::error!("Failed to start privacy shutdown: {}", error);
    }
}

#[no_mangle]
pub extern "system" fn privacy_mode_hook_keyboard(
    code: c_int,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if code < 0 {
        unsafe {
            return CallNextHookEx(NULL as _, code, w_param, l_param);
        }
    }

    let ks = l_param as PKBDLLHOOKSTRUCT;
    let w_param2 = w_param as UINT;

    unsafe {
        if (*ks).dwExtraInfo != enigo::ENIGO_INPUT_EXTRA_VALUE {
            // Disable alt key. Alt + Tab will switch windows.
            if (*ks).flags & LLKHF_ALTDOWN == LLKHF_ALTDOWN {
                return 1;
            }

            match w_param2 {
                WM_KEYDOWN => {
                    // Disable all keys other than P and Ctrl.
                    if ![80, 162, 163].contains(&(*ks).vkCode) {
                        return 1;
                    }

                    // NOTE: GetKeyboardState may not work well...

                    // Check if Ctrl + P is pressed
                    let cltr_down = (GetKeyState(VK_CONTROL) as u16) & (0x8000 as u16) > 0;
                    let key = LOBYTE((*ks).vkCode as _);
                    if cltr_down && (key == 'p' as u8 || key == 'P' as u8) {
                        // Ctrl + P is pressed, turn off privacy mode
                        request_privacy_exit();
                    }
                }
                WM_KEYUP => {
                    log::trace!("WM_KEYUP {}", (*ks).vkCode);
                }
                _ => {
                    log::trace!("KEYBOARD OTHER {} {}", w_param2, (*ks).vkCode);
                }
            }
        }
    }
    unsafe { CallNextHookEx(NULL as _, code, w_param, l_param) }
}

#[no_mangle]
pub extern "system" fn privacy_mode_hook_mouse(
    code: c_int,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    if code < 0 {
        unsafe {
            return CallNextHookEx(NULL as _, code, w_param, l_param);
        }
    }

    let ms = l_param as PMOUSEHOOKSTRUCT;
    unsafe {
        if (*ms).dwExtraInfo != enigo::ENIGO_INPUT_EXTRA_VALUE {
            return 1;
        }
    }
    unsafe { CallNextHookEx(NULL as _, code, w_param, l_param) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn failed_post_can_retry_and_unhook_waits_for_cleanup_without_holding_the_lock() {
        let lifecycle = Arc::new((Mutex::new(HookState::Idle), Condvar::new()));
        let (quit, stop) = channel();
        let (done, finished) = channel();
        let shared = lifecycle.clone();
        let worker = thread::spawn(move || {
            stop.recv().unwrap();
            assert!(matches!(*shared.0.lock().unwrap(), HookState::Stopping));
            done.send(()).unwrap();
        });
        *lifecycle.0.lock().unwrap() = HookState::Running(HookThread { id: 17, worker });
        assert!(stop_hook(&lifecycle, |_| bail!("post failed")).is_err());
        stop_hook(&lifecycle, |id| {
            assert_eq!(id, 17);
            quit.send(())?;
            Ok(())
        }).unwrap();
        assert_eq!(finished.try_recv(), Ok(()));
        assert!(matches!(*lifecycle.0.lock().unwrap(), HookState::Idle));
        stop_hook(&lifecycle, |_| panic!("already stopped")).unwrap();
    }

    #[test]
    fn hook_thread_cannot_join_itself_or_consume_the_join_handle() {
        let lifecycle = Arc::new((Mutex::new(HookState::Idle), Condvar::new()));
        let (ready, start) = channel();
        let (done, finished) = channel();
        let shared = lifecycle.clone();
        let worker = thread::spawn(move || {
            start.recv().unwrap();
            assert!(stop_hook(&shared, |_| panic!("self post")).is_err());
            done.send(()).unwrap();
        });
        *lifecycle.0.lock().unwrap() = HookState::Running(HookThread { id: 17, worker });
        ready.send(()).unwrap();
        finished.recv().unwrap();
        assert!(matches!(*lifecycle.0.lock().unwrap(), HookState::Running(_)));
        stop_hook(&lifecycle, |_| Ok(())).unwrap();
    }
}
