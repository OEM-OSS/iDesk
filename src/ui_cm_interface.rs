#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::ipc::Connection;
#[cfg(not(any(target_os = "ios")))]
use crate::ipc::{self, Data};
#[cfg(target_os = "windows")]
use crate::{clipboard::ClipboardSide, ipc::ClipboardNonFile};
#[cfg(target_os = "windows")]
use base::config::keys::*;
#[cfg(not(any(target_os = "ios")))]
use base::fs::serialize_transfer_job;
use base::{
    config::keys::{OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW, OPTION_FILE_TRANSFER_MAX_FILES},
    fs::{self, new_send_confirm, DigestCheckResult},
    message_proto::*,
};
#[cfg(target_os = "windows")]
use clipboard::ContextSend;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use hbb_common::tokio::sync::mpsc::unbounded_channel;
#[cfg(target_os = "windows")]
use hbb_common::tokio::sync::Mutex as TokioMutex;
use hbb_common::{
    allow_err,
    config::option2bool,
    log,
    protobuf::Message as _,
    tokio::{
        self,
        sync::mpsc::{self, UnboundedSender},
        task::spawn_blocking,
    },
    ResultType,
};
use serde_derive::Serialize;
#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
use std::iter::FromIterator;
#[cfg(not(any(target_os = "ios")))]
use std::path::PathBuf;
#[cfg(target_os = "windows")]
use std::sync::Arc;
use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicI64, Ordering},
        RwLock,
    },
};

/// Default maximum number of files allowed per transfer request.
/// Unit: number of files (not bytes).
#[cfg(not(any(target_os = "ios")))]
const DEFAULT_MAX_VALIDATED_FILES: usize = 10_000;

/// Maximum number of files allowed in a single file transfer request.
///
/// This limit prevents excessive I/O and memory usage when dealing with
/// large directories. It applies to:
/// - CM-side read jobs (server to client file transfers on Windows)
/// - `AllFiles` recursive directory listing operations
/// - Connection-side read jobs (non-Windows platforms)
///
/// Unit: number of files (not bytes).
/// Default: 10,000 files.
/// Configured via: `OPTION_FILE_TRANSFER_MAX_FILES` ("file-transfer-max-files")
#[cfg(not(any(target_os = "ios")))]
static MAX_VALIDATED_FILES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// Get the maximum number of files allowed per transfer request.
///
/// Initializes the value from configuration (`OPTION_FILE_TRANSFER_MAX_FILES`)
/// on first call. Semantics:
/// - If the option is set to `0`, `DEFAULT_MAX_VALIDATED_FILES` (10,000) is used as a safe upper bound.
/// - If the option is unset, negative, or non-integer,
///   `usize::MAX` is used to represent "no limit" for backward compatibility with older versions
///   that did not enforce any file‑count restriction.
///   (Note: negative values are not valid for `usize` and will cause parsing to fail.)
///
/// Unit: number of files.
#[cfg(not(any(target_os = "ios")))]
#[inline]
pub fn get_max_validated_files() -> usize {
    // If `OPTION_FILE_TRANSFER_MAX_FILES` unset, negative, or non-integer, use
    // `usize::MAX` to represent "no limit", maintaining backward compatibility
    // with versions that had no file transfer restrictions.
    const NO_LIMIT_FILE_COUNT: usize = usize::MAX;
    *MAX_VALIDATED_FILES.get_or_init(|| {
        let c = crate::get_builtin_option(OPTION_FILE_TRANSFER_MAX_FILES)
            .trim()
            .parse::<usize>()
            .unwrap_or(NO_LIMIT_FILE_COUNT);
        if c == 0 {
            DEFAULT_MAX_VALIDATED_FILES
        } else {
            c
        }
    })
}

/// Check if file count exceeds the maximum allowed limit.
///
/// This check is enforced in:
/// - `start_read_job()` for CM-side read jobs
/// - `read_all_files()` for recursive directory listings
/// - `Connection::on_message()` for connection-side read jobs
///
/// # Arguments
/// * `file_count` - Number of files in the transfer request
///
/// # Returns
/// * `Ok(())` if within limit
/// * `Err(String)` with error message if limit exceeded
#[cfg(not(any(target_os = "ios")))]
pub fn check_file_count_limit(file_count: usize) -> Result<(), String> {
    let max_files = get_max_validated_files();
    if file_count > max_files {
        let msg = format!(
            "file transfer rejected: too many files ({} files exceeds limit of {}). \
             Adjust '{}' option to increase limit.",
            file_count, max_files, OPTION_FILE_TRANSFER_MAX_FILES
        );
        log::warn!("{}", msg);
        Err(msg)
    } else {
        Ok(())
    }
}

#[derive(Serialize, Clone)]
pub struct Client {
    pub id: i32,
    pub authorized: bool,
    pub disconnected: bool,
    pub is_file_transfer: bool,
    pub is_view_camera: bool,
    pub is_terminal: bool,
    pub port_forward: String,
    pub name: String,
    pub avatar: String,
    pub peer_id: String,
    pub keyboard: bool,
    pub clipboard: bool,
    pub audio: bool,
    pub file: bool,
    pub restart: bool,
    pub recording: bool,
    pub block_input: bool,
    pub privacy_mode: bool,
    pub from_switch: bool,
    pub in_voice_call: bool,
    pub incoming_voice_call: bool,
    #[serde(skip)]
    #[cfg(not(any(target_os = "ios")))]
    tx: UnboundedSender<Data>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct IpcTaskRunner<T: InvokeUiCM> {
    stream: Connection,
    cm: ConnectionManager<T>,
    tx: mpsc::UnboundedSender<Data>,
    rx: mpsc::UnboundedReceiver<Data>,
    close: bool,
    running: bool,
    conn_id: i32,
    #[cfg(target_os = "windows")]
    file_transfer_enabled: bool,
    #[cfg(target_os = "windows")]
    clipboard_enabled: bool,
    #[cfg(target_os = "windows")]
    file_transfer_enabled_peer: bool,
    /// Read jobs for CM-side file reading (server to client transfers)
    read_jobs: Vec<fs::TransferJob>,
    read_window: ReadWindow,
    /// Held until this connection turns out to be a session, which is in `CLIENTS` from its
    /// `Login` on, or the clipboard service, which has nothing to do with the window.
    attaching: Option<std::sync::Arc<()>>,
}

#[cfg(not(target_os = "ios"))]
enum ReadTick {
    Sent(i32),
    HashPending,
    Waiting,
    Finished(String),
    Idle,
}

// One budget spans the CM queue and the service queue. Keep it across
// Login/Authorize restarts of run() and release it with the IPC connection.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[derive(Default)]
struct ReadWindow {
    pipelined: bool,
    immediate: bool,
    queued: std::collections::VecDeque<Option<i32>>,
    forwarded: std::collections::VecDeque<i32>,
    last_progress: Option<tokio::time::Instant>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl ReadWindow {
    fn has_credit(&self) -> bool {
        const MAX_BLOCKS_IN_FLIGHT: usize = 16; // 16 x 128 KiB per connection
        self.queued.len() + self.forwarded.len() < MAX_BLOCKS_IN_FLIGHT
    }

    fn on_tick(&mut self, tick: ReadTick, jobs: &[fs::TransferJob]) -> Option<String> {
        self.immediate = false;
        match tick {
            ReadTick::Sent(id) => {
                if self.pipelined {
                    self.queued.push_back(Some(id));
                    self.immediate = true;
                }
                if self.last_progress.is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(100)) {
                    return None;
                }
                self.last_progress = Some(tokio::time::Instant::now());
                Some(fs::serialize_transfer_jobs(jobs))
            }
            ReadTick::Finished(log) => Some(log),
            ReadTick::HashPending | ReadTick::Waiting | ReadTick::Idle => None,
        }
    }

    fn cancel(&mut self, id: i32) {
        self.immediate = false;
        // Drop queued blocks when their bytes actually leave the FIFO. Blocks
        // already sent retain credit until consumed, even across ID reuse.
        for slot in &mut self.queued {
            if *slot == Some(id) {
                *slot = None;
            }
        }
    }

    fn forward(&mut self, id: i32) -> bool {
        if self.queued.pop_front() != Some(Some(id)) {
            return false;
        }
        self.forwarded.push_back(id);
        true
    }

    fn consumed(&mut self, id: i32) {
        if self.forwarded.front() == Some(&id) {
            self.forwarded.pop_front();
        }
    }
}

lazy_static::lazy_static! {
    static ref CLIENTS: RwLock<HashMap<i32, Client>> = Default::default();
}

static CLICK_TIME: AtomicI64 = AtomicI64::new(0);

#[derive(Clone)]
pub struct ConnectionManager<T: InvokeUiCM> {
    pub ui_handler: T,
}

pub trait InvokeUiCM: Send + Clone + 'static + Sized {
    fn add_connection(&self, client: &Client);

    fn remove_connection(&self, id: i32, close: bool);

    fn new_message(&self, id: i32, text: String);

    fn change_theme(&self, dark: String);

    fn change_language(&self);

    fn show_elevation(&self, show: bool);

    fn update_voice_call_state(&self, client: &Client);

    fn file_transfer_log(&self, action: &str, log: &str);
}

impl<T: InvokeUiCM> Deref for ConnectionManager<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.ui_handler
    }
}

impl<T: InvokeUiCM> DerefMut for ConnectionManager<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.ui_handler
    }
}

impl<T: InvokeUiCM> ConnectionManager<T> {
    fn add_connection(
        &self,
        id: i32,
        is_file_transfer: bool,
        is_view_camera: bool,
        is_terminal: bool,
        port_forward: String,
        peer_id: String,
        name: String,
        avatar: String,
        authorized: bool,
        keyboard: bool,
        clipboard: bool,
        audio: bool,
        file: bool,
        restart: bool,
        recording: bool,
        block_input: bool,
        privacy_mode: bool,
        from_switch: bool,
        #[cfg(not(any(target_os = "ios")))] tx: mpsc::UnboundedSender<Data>,
    ) {
        let client = Client {
            id,
            authorized,
            disconnected: false,
            is_file_transfer,
            is_view_camera,
            is_terminal,
            port_forward,
            name: name.clone(),
            avatar,
            peer_id: peer_id.clone(),
            keyboard,
            clipboard,
            audio,
            file,
            restart,
            recording,
            block_input,
            privacy_mode,
            from_switch,
            #[cfg(not(any(target_os = "ios")))]
            tx,
            in_voice_call: false,
            incoming_voice_call: false,
        };
        CLIENTS
            .write()
            .unwrap()
            .retain(|_, c| !(c.disconnected && c.peer_id == client.peer_id));
        CLIENTS.write().unwrap().insert(id, client.clone());
        self.ui_handler.add_connection(&client);
    }

    #[inline]
    #[cfg(target_os = "windows")]
    fn is_authorized(&self, id: i32) -> bool {
        CLIENTS
            .read()
            .unwrap()
            .get(&id)
            .map(|c| c.authorized)
            .unwrap_or(false)
    }

    fn remove_connection(&self, id: i32, close: bool) {
        if close {
            CLIENTS.write().unwrap().remove(&id);
        } else {
            CLIENTS
                .write()
                .unwrap()
                .get_mut(&id)
                .map(|c| c.disconnected = true);
        }

        #[cfg(target_os = "windows")]
        {
            crate::clipboard::try_empty_clipboard_files(ClipboardSide::Host, id);
        }

        #[cfg(any(target_os = "android"))]
        if CLIENTS
            .read()
            .unwrap()
            .iter()
            .filter(|(_k, v)| !v.is_file_transfer && !v.is_terminal && v.port_forward.is_empty())
            .next()
            .is_none()
        {
            if let Err(e) =
                scrap::android::call_main_service_set_by_name("stop_capture", None, None)
            {
                log::debug!("stop_capture err:{}", e);
            }
        }

        self.ui_handler.remove_connection(id, close);
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    fn show_elevation(&self, show: bool) {
        self.ui_handler.show_elevation(show);
    }

    #[cfg(not(target_os = "ios"))]
    fn voice_call_started(&self, id: i32) {
        if let Some(client) = CLIENTS.write().unwrap().get_mut(&id) {
            client.incoming_voice_call = false;
            client.in_voice_call = true;
            self.ui_handler.update_voice_call_state(client);
        }
    }

    #[cfg(not(target_os = "ios"))]
    fn voice_call_incoming(&self, id: i32) {
        if let Some(client) = CLIENTS.write().unwrap().get_mut(&id) {
            client.incoming_voice_call = true;
            client.in_voice_call = false;
            self.ui_handler.update_voice_call_state(client);
        }
    }

    #[cfg(not(target_os = "ios"))]
    fn voice_call_closed(&self, id: i32, _reason: &str) {
        if let Some(client) = CLIENTS.write().unwrap().get_mut(&id) {
            client.incoming_voice_call = false;
            client.in_voice_call = false;
            self.ui_handler.update_voice_call_state(client);
        }
    }
}

#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn check_click_time(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::ClickTime(0)));
    };
}

#[inline]
pub fn get_click_time() -> i64 {
    CLICK_TIME.load(Ordering::SeqCst)
}

#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn authorize(id: i32) {
    if let Some(client) = CLIENTS.write().unwrap().get_mut(&id) {
        client.authorized = true;
        allow_err!(client.tx.send(Data::Authorize));
    };
}

#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn close(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::Close));
    };
}

/// Like `close`, but says the CM's WINDOW closed rather than a person disconnecting this peer.
/// See `ipc::Data::CmWindowClosed`.
#[cfg(target_os = "linux")]
pub fn close_window(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::CmWindowClosed));
    };
}

#[inline]
pub fn remove(id: i32) {
    CLIENTS.write().unwrap().remove(&id);
}

// server mode send chat to peer
#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn send_chat(id: i32, text: String) {
    let clients = CLIENTS.read().unwrap();
    if let Some(client) = clients.get(&id) {
        allow_err!(client.tx.send(Data::ChatMessage { text }));
    }
}

#[inline]
#[cfg(not(any(target_os = "ios")))]
pub fn switch_permission(id: i32, name: String, enabled: bool) {
    #[cfg(target_os = "android")]
    let is_keyboard_permission = name == "keyboard";
    #[cfg(not(target_os = "android"))]
    let is_keyboard_permission = false;
    if !option2bool(
        OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW,
        &crate::get_builtin_option(OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW),
    ) && !is_keyboard_permission
    {
        log::info!(
            "blocked cm switch_permission by policy, conn_id={}, permission={}, enabled={}",
            id,
            name,
            enabled
        );
        return;
    }
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::SwitchPermission { name, enabled }));
    };
}

#[inline]
#[cfg(target_os = "android")]
pub fn switch_permission_all(name: String, enabled: bool) {
    if name != "keyboard"
        && !option2bool(
            OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW,
            &crate::get_builtin_option(OPTION_ENABLE_PERM_CHANGE_IN_ACCEPT_WINDOW),
        )
    {
        log::info!(
            "blocked cm switch_permission_all by policy, permission={}, enabled={}",
            name,
            enabled
        );
        return;
    }
    for (_, client) in CLIENTS.read().unwrap().iter() {
        allow_err!(client.tx.send(Data::SwitchPermission {
            name: name.clone(),
            enabled
        }));
    }
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn get_clients_state() -> String {
    let clients = CLIENTS.read().unwrap();
    let res = Vec::from_iter(clients.values().cloned());
    serde_json::to_string(&res).unwrap_or("".into())
}

#[inline]
pub fn get_clients_length() -> usize {
    let clients = CLIENTS.read().unwrap();
    clients.len()
}

#[inline]
#[cfg(target_os = "android")]
pub fn has_active_clients() -> bool {
    let clients = CLIENTS.read().unwrap();
    clients.values().any(|c| !c.disconnected)
}

#[inline]
#[cfg(feature = "flutter")]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn switch_back(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        allow_err!(client.tx.send(Data::SwitchSidesBack));
    };
}

#[cfg(any(target_os = "windows", test))]
fn cliprdr_allowed(
    authorized: bool,
    context_enabled: bool,
    file: bool,
    clipboard: bool,
    peer_enabled: bool,
) -> bool {
    authorized && context_enabled && file && clipboard && peer_enabled
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl<T: InvokeUiCM> IpcTaskRunner<T> {
    #[cfg(target_os = "windows")]
    fn cliprdr_enabled(&self, authorized: bool) -> bool {
        cliprdr_allowed(
            authorized,
            ContextSend::is_enabled(),
            self.file_transfer_enabled,
            self.clipboard_enabled,
            self.file_transfer_enabled_peer,
        )
    }

    async fn run(&mut self) {
        use hbb_common::config::LocalConfig;
        use hbb_common::tokio::time::{self, Duration};

        const MILLI5: Duration = Duration::from_millis(5);

        // for tmp use, without real conn id
        let mut write_jobs: Vec<fs::TransferJob> = Vec::new();
        let mut queue = cm_finish_queue();
        let mut interval = time::interval(MILLI5);
        interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut file_timer = crate::idesk_interval(interval);

        #[cfg(target_os = "windows")]
        let is_authorized = self.cm.is_authorized(self.conn_id);

        #[cfg(target_os = "windows")]
        let rx_clip_holder;
        let mut rx_clip;
        let _tx_clip;
        #[cfg(target_os = "windows")]
        if self.conn_id > 0 && is_authorized {
            log::debug!("Clipboard is enabled from client peer: type 1");
            let conn_id = self.conn_id;
            rx_clip_holder = (
                clipboard::get_rx_cliprdr_server(conn_id),
                Some(crate::SimpleCallOnReturn {
                    b: true,
                    f: Box::new(move || {
                        clipboard::remove_channel_by_conn_id(conn_id);
                    }),
                }),
            );
            rx_clip = rx_clip_holder.0.lock().await;
        } else {
            log::debug!("Clipboard is enabled from client peer, actually useless: type 2");
            let rx_clip2;
            (_tx_clip, rx_clip2) = unbounded_channel::<clipboard::ClipboardFile>();
            rx_clip_holder = (Arc::new(TokioMutex::new(rx_clip2)), None);
            rx_clip = rx_clip_holder.0.lock().await;
        }
        #[cfg(not(target_os = "windows"))]
        {
            (_tx_clip, rx_clip) = unbounded_channel::<i32>();
        }

        #[cfg(target_os = "windows")]
        {
            if self.cliprdr_enabled(is_authorized) {
                log::debug!("Clipboard is enabled");
                allow_err!(
                    self.stream
                        .send(&Data::ClipboardFile(clipboard::ClipboardFile::MonitorReady))
                        .await
                );
            }
        }
        let (tx_log, mut rx_log) = mpsc::unbounded_channel::<String>();

        self.running = false;
        loop {
            let can_read = self.read_window.has_credit()
                && self.read_jobs.iter().find(|job| !job.is_last_job)
                    .is_some_and(|job| !job.file_is_waiting() || job.file_confirmed());
            let immediate = self.read_window.immediate;
            tokio::select! {
                completed = queue.next() => {
                    dispatch_fs(
                        &mut queue, CmFsEvent::Finished(completed), &mut write_jobs,
                        &mut self.read_jobs, &self.tx, Some(&tx_log), self.conn_id,
                    ).await;
                    let log = fs::serialize_transfer_jobs(&write_jobs);
                    self.cm.ui_handler.file_transfer_log("transfer", &log);
                }
                res = self.stream.next() => {
                    match res {
                        Err(err) => {
                            log::info!("cm ipc connection closed: {}", err);
                            break;
                        }
                        Ok(Some(data)) => {
                            match data {
                                Data::Login{id, is_file_transfer, is_view_camera, is_terminal, port_forward, peer_id, name, avatar, authorized, keyboard, clipboard, audio, file, file_transfer_enabled: _file_transfer_enabled, restart, recording, block_input, privacy_mode, from_switch} => {
                                    log::debug!("conn_id: {}", id);
                                    self.cm.add_connection(id, is_file_transfer, is_view_camera, is_terminal, port_forward, peer_id, name, avatar, authorized, keyboard, clipboard, audio, file, restart, recording, block_input, privacy_mode, from_switch, self.tx.clone());
                                    self.conn_id = id;
                                    #[cfg(target_os = "windows")]
                                    {
                                        self.file_transfer_enabled = _file_transfer_enabled;
                                        self.clipboard_enabled = clipboard;
                                    }
                                    self.attaching = None;
                                    self.running = true;
                                    break;
                                }
                                Data::Close => {
                                    log::info!("cm ipc connection closed from connection request");
                                    break;
                                }
                                Data::Disconnected => {
                                    self.close = false;
                                    log::info!("cm ipc connection disconnect");
                                    break;
                                }
                                Data::PrivacyModeState((_id, _, _)) => {
                                    #[cfg(windows)]
                                    cm_inner_send(_id, data);
                                }
                                Data::ClickTime(ms) => {
                                    CLICK_TIME.store(ms, Ordering::SeqCst);
                                }
                                Data::ChatMessage { text } => {
                                    self.cm.new_message(self.conn_id, text);
                                }
                                Data::SwitchPermission { name, enabled } => {
                                    // Keep this branch scoped to privacy mode rollback.
                                    // Other CM permission toggles are updated optimistically by the UI itself.
                                    // The backend currently sends SwitchPermission back to CM only when
                                    // privacy-mode turn-off fails and the UI state must be restored.
                                    if name == "privacy_mode" {
                                        let client = {
                                            let mut clients = CLIENTS.write().unwrap();
                                            clients.get_mut(&self.conn_id).map(|c| {
                                                c.privacy_mode = enabled;
                                                c.clone()
                                            })
                                        };
                                        if let Some(client) = client {
                                            // This reuses add_connection(), and cm.tis only selectively updates
                                            // existing rows (authorized/privacy_mode) for this fallback path.
                                            self.cm.ui_handler.add_connection(&client);
                                        }
                                    }
                                }
                                Data::FileBlockConsumed { id, conn_id } if conn_id == self.conn_id => {
                                    self.read_window.consumed(id);
                                }
                                Data::FS(mut msg) => {
                                    let read_control = match &msg {
                                        ipc::FS::ReadFile { conn_id, pipelined, .. } => {
                                            if *conn_id != self.conn_id {
                                                continue;
                                            }
                                            self.read_window.pipelined = *pipelined;
                                            true
                                        }
                                        ipc::FS::CancelRead { id, conn_id } => {
                                            if *conn_id != self.conn_id {
                                                continue;
                                            }
                                            self.read_window.cancel(*id);
                                            true
                                        }
                                        ipc::FS::SendConfirmForRead { .. } => true,
                                        _ => false,
                                    };
                                    // Consume the paired payload before queueing its header.
                                    if let ipc::FS::WriteBlock { data, .. } = &mut msg {
                                        let Ok(bytes) = self.stream.next_raw().await else { break };
                                        *data = bytes.into();
                                    }
                                    dispatch_fs(
                                        &mut queue, CmFsEvent::Incoming(msg), &mut write_jobs,
                                        &mut self.read_jobs, &self.tx, Some(&tx_log), self.conn_id,
                                    ).await;
                                    if !read_control {
                                        let log = fs::serialize_transfer_jobs(&write_jobs);
                                        self.cm.ui_handler.file_transfer_log("transfer", &log);
                                    }
                                }
                                Data::FileTransferLog((action, log)) => {
                                    self.cm.ui_handler.file_transfer_log(&action, &log);
                                }
                                #[cfg(target_os = "windows")]
                                Data::ClipboardFile(_clip) => {
                                    // Permission is required for every packet, including MonitorReady.
                                    if !self.cliprdr_enabled(is_authorized) {
                                        if is_authorized && _clip.is_stopping_allowed() {
                                            ContextSend::set_is_stopped();
                                        }
                                        continue;
                                    }
                                    let conn_id = self.conn_id;
                                    let _ = ContextSend::proc(|context| -> ResultType<()> {
                                        context.server_clip_file(conn_id, _clip)
                                            .map_err(|e| e.into())
                                    });
                                }
                                Data::ClipboardFileEnabled(_enabled) => {
                                    #[cfg(target_os = "windows")]
                                    {
                                        let was_enabled = self.cliprdr_enabled(is_authorized);
                                        self.file_transfer_enabled_peer = _enabled;
                                        if !was_enabled && self.cliprdr_enabled(is_authorized) {
                                            allow_err!(self.stream.send(&Data::ClipboardFile(
                                                clipboard::ClipboardFile::MonitorReady,
                                            )).await);
                                        }
                                    }
                                }
                                Data::Theme(dark) => {
                                    self.cm.change_theme(dark);
                                }
                                Data::Language(lang) => {
                                    LocalConfig::set_option("lang".to_owned(), lang);
                                    self.cm.change_language();
                                }
                                Data::DataPortableService(ipc::DataPortableService::CmShowElevation(show)) => {
                                    self.cm.show_elevation(show);
                                }
                                Data::StartVoiceCall => {
                                    self.cm.voice_call_started(self.conn_id);
                                }
                                Data::VoiceCallIncoming => {
                                    self.cm.voice_call_incoming(self.conn_id);
                                }
                                Data::CloseVoiceCall(reason) => {
                                    self.cm.voice_call_closed(self.conn_id, reason.as_str());
                                }
                                #[cfg(target_os = "windows")]
                                Data::ClipboardNonFile(_) => {
                                    self.attaching = None;
                                    match crate::clipboard::check_clipboard_cm() {
                                        Ok(multi_clipoards) => {
                                            let mut raw_contents = bytes::BytesMut::new();
                                            let mut main_data = vec![];
                                            for c in multi_clipoards.clipboards.into_iter() {
                                                let content_len = c.content.len();
                                                let (content, next_raw) = {
                                                    // TODO: find out a better threshold
                                                    if content_len > 1024 * 3 {
                                                        raw_contents.extend(c.content);
                                                        (bytes::Bytes::new(), true)
                                                    } else {
                                                        (c.content, false)
                                                    }
                                                };
                                                main_data.push(ClipboardNonFile {
                                                    compress: c.compress,
                                                    content,
                                                    content_len,
                                                    next_raw,
                                                    width: c.width,
                                                    height: c.height,
                                                    format: c.format.value(),
                                                    special_name: c.special_name,
                                                });
                                            }
                                            allow_err!(self.stream.send(&Data::ClipboardNonFile(Some(("".to_owned(), main_data)))).await);
                                            if !raw_contents.is_empty() {
                                                allow_err!(self.stream.send_raw(raw_contents.into()).await);
                                            }
                                        }
                                        Err(e) => {
                                            log::debug!("Failed to get clipboard content. {}", e);
                                            allow_err!(self.stream.send(&Data::ClipboardNonFile(Some((format!("{}", e), vec![])))).await);
                                        }
                                    }
                                }
                                _ => {

                                }
                            }
                        }
                        _ => {}
                    }
                }
                Some(data) = self.rx.recv() => {
                    // For FileBlockFromCM, data is sent separately via send_raw (data field has #[serde(skip)]).
                    // This avoids JSON encoding overhead for large binary data.
                    // This mirrors the WriteBlock pattern in start_ipc (see rx_to_cm handler).
                    //
                    // Note: Empty data (for empty files) is correctly handled. BytesCodec with raw=false
                    // (the default for IPC connections) adds a length prefix, so send_raw(Bytes::new())
                    // sends a 1-byte frame that next_raw() can correctly receive as empty data.
                    if let Data::FileBlockFromCM { id, file_num, data, compressed, conn_id, pipelined } = data {
                        if pipelined && !self.read_window.forward(id) {
                            continue;
                        }
                        // Send metadata first (data field is skipped by serde), then raw data bytes
                        if let Err(e) = self.stream.send(&Data::FileBlockFromCM {
                            id,
                            file_num,
                            data: bytes::Bytes::new(), // placeholder, skipped by serde
                            compressed,
                            conn_id,
                            pipelined,
                        }).await {
                            log::error!("error sending FileBlockFromCM metadata: {}", e);
                            break;
                        }
                        if let Err(e) = self.stream.send_raw(data).await {
                            log::error!("error sending FileBlockFromCM data: {}", e);
                            break;
                        }
                        continue;
                    }
                    if let Err(e) = self.stream.send(&data).await {
                        log::error!("error encountered in IPC task, quitting: {}", e);
                        break;
                    }
                    match &data {
                        Data::SwitchPermission{name: _name, enabled: _enabled} => {
                            #[cfg(target_os = "windows")]
                            if _name == "file" {
                                self.file_transfer_enabled = *_enabled;
                            } else if _name == "clipboard" {
                                self.clipboard_enabled = *_enabled;
                            }
                        }
                        Data::Authorize => {
                            self.running = true;
                            break;
                        }
                        _ => {
                        }
                    }
                },
                clip_file = rx_clip.recv() => match clip_file {
                    Some(_clip) => {
                        #[cfg(target_os = "windows")]
                        {
                            if !self.cliprdr_enabled(is_authorized) {
                                if is_authorized && _clip.is_stopping_allowed() {
                                    ContextSend::set_is_stopped();
                                }
                                continue;
                            }
                            if _clip.is_beginning_message() && crate::get_builtin_option(OPTION_ONE_WAY_FILE_TRANSFER) == "Y" {
                                // Keep the permitted incoming direction active.
                                continue;
                            }
                            allow_err!(self.tx.send(Data::ClipboardFile(_clip)));
                        }
                    }
                    None => {
                        //
                    }
                },
                Some(job_log) = rx_log.recv() => {
                    self.cm.ui_handler.file_transfer_log("transfer", &job_log);
                }
                _ = async {
                    if !immediate {
                        file_timer.tick().await;
                    }
                }, if can_read => {
                    // Never cancel a partially completed read inside select!.
                    let tick = handle_read_jobs_tick(
                        &mut self.read_jobs, &self.tx, self.conn_id, self.read_window.pipelined,
                    ).await;
                    if let Some(log) = self.read_window.on_tick(tick, &self.read_jobs) {
                        self.cm.ui_handler.file_transfer_log("transfer", &log);
                    }
                }
            }
        }
        queue.shutdown().await;
    }

    async fn ipc_task(stream: Connection, cm: ConnectionManager<T>, attaching: std::sync::Arc<()>) {
        log::debug!("ipc task begin");
        let (tx, rx) = mpsc::unbounded_channel::<Data>();
        let mut task_runner = Self {
            stream,
            cm,
            tx,
            rx,
            close: true,
            running: true,
            conn_id: 0,
            #[cfg(target_os = "windows")]
            file_transfer_enabled: false,
            #[cfg(target_os = "windows")]
            clipboard_enabled: false,
            #[cfg(target_os = "windows")]
            file_transfer_enabled_peer: false,
            read_jobs: Vec::new(),
            read_window: ReadWindow::default(),
            attaching: Some(attaching),
        };

        while task_runner.running {
            task_runner.run().await;
        }
        if task_runner.conn_id > 0 {
            task_runner
                .cm
                .remove_connection(task_runner.conn_id, task_runner.close);
        }
        log::debug!("ipc task end");
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
type StopRequest = tokio::sync::oneshot::Sender<bool>;

#[cfg(not(any(target_os = "android", target_os = "ios")))]
lazy_static::lazy_static! {
    static ref STOP_IPC: std::sync::Mutex<Option<UnboundedSender<StopRequest>>> = Default::default();
}

/// Has to be asked before the window closes because no session is left. False if one has come in
/// meanwhile: the window stays. After true no session can attach any more, so that the server
/// starts a new connection manager for the next one instead of losing it with this process.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn stop_ipc_if_idle() -> bool {
    let Some(stop) = STOP_IPC.lock().unwrap().clone() else {
        return true;
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    stop.send(tx).ok();
    // Without an answer nobody is listening any more.
    rx.blocking_recv().unwrap_or(true)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[tokio::main(flavor = "current_thread")]
pub async fn start_ipc<T: InvokeUiCM>(cm: ConnectionManager<T>) {
    #[cfg(target_os = "windows")]
    {
        let enabled = crate::Connection::is_permission_enabled_locally(OPTION_ENABLE_FILE_TRANSFER);
        let mut lock = crate::ui_interface::IS_FILE_TRANSFER_ENABLED
            .lock()
            .unwrap();
        ContextSend::enable(enabled);
        *lock = Some(enabled);
    }
    match ipc::new_listener("_cm").await {
        Ok(incoming) => {
            // The window closes then, which ends the process.
            return accept_sessions(incoming, cm).await;
        }
        Err(err) => {
            log::error!("Failed to start cm ipc server: {}", err);
        }
    }
    quit_cm();
}

/// Returns when `stop_ipc_if_idle` has been answered with true.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn accept_sessions<T: InvokeUiCM>(
    mut incoming: parity_tokio_ipc::Incoming,
    cm: ConnectionManager<T>,
) {
    let (tx_stop, mut rx_stop) = mpsc::unbounded_channel::<StopRequest>();
    *STOP_IPC.lock().unwrap() = Some(tx_stop);
    let attaching = std::sync::Arc::new(());
    loop {
        tokio::select! {
            biased;
            Some(result) = incoming.next() => match result {
                Ok(stream) => {
                    log::debug!("Got new connection");
                    tokio::spawn(IpcTaskRunner::<T>::ipc_task(
                        Connection::new(stream),
                        cm.clone(),
                        attaching.clone(),
                    ));
                }
                Err(err) => {
                    log::error!("Couldn't get cm client: {:?}", err);
                }
            },
            Some(reply) = rx_stop.recv() => {
                let idle = std::sync::Arc::strong_count(&attaching) == 1
                    && CLIENTS.read().unwrap().values().all(|c| c.disconnected);
                if idle {
                    drop(incoming);
                    reply.send(true).ok();
                    return;
                }
                reply.send(false).ok();
            }
        }
    }
}

#[cfg(target_os = "android")]
#[tokio::main(flavor = "current_thread")]
pub async fn start_listen<T: InvokeUiCM>(
    cm: ConnectionManager<T>,
    mut rx: mpsc::UnboundedReceiver<Data>,
    tx: mpsc::UnboundedSender<Data>,
) {
    let mut current_id = 0;
    let mut write_jobs: Vec<fs::TransferJob> = Vec::new();
    let mut queue = cm_finish_queue();
    loop {
        // Android reads files directly in Connection, never through the CM.
        let mut read_jobs_placeholder = Vec::new();
        let data = tokio::select! {
            data = rx.recv() => data,
            completed = queue.next() => {
                dispatch_fs(
                    &mut queue, CmFsEvent::Finished(completed), &mut write_jobs,
                    &mut read_jobs_placeholder, &tx, None, current_id,
                ).await;
                continue;
            }
        };
        match data {
            Some(Data::Login {
                id,
                is_file_transfer,
                is_view_camera,
                is_terminal,
                port_forward,
                peer_id,
                name,
                avatar,
                authorized,
                keyboard,
                clipboard,
                audio,
                file,
                restart,
                recording,
                block_input,
                privacy_mode,
                from_switch,
                ..
            }) => {
                current_id = id;
                cm.add_connection(
                    id,
                    is_file_transfer,
                    is_view_camera,
                    is_terminal,
                    port_forward,
                    peer_id,
                    name,
                    avatar,
                    authorized,
                    keyboard,
                    clipboard,
                    audio,
                    file,
                    restart,
                    recording,
                    block_input,
                    privacy_mode,
                    from_switch,
                    tx.clone(),
                );
            }
            Some(Data::ChatMessage { text }) => {
                cm.new_message(current_id, text);
            }
            Some(Data::FS(msg)) => {
                dispatch_fs(
                    &mut queue,
                    CmFsEvent::Incoming(msg),
                    &mut write_jobs,
                    &mut read_jobs_placeholder,
                    &tx,
                    None,
                    current_id,
                )
                .await;
            }
            Some(Data::Close | Data::Disconnected) => {
                break;
            }
            Some(Data::StartVoiceCall) => {
                cm.voice_call_started(current_id);
            }
            Some(Data::VoiceCallIncoming) => {
                cm.voice_call_incoming(current_id);
            }
            Some(Data::CloseVoiceCall(reason)) => {
                cm.voice_call_closed(current_id, reason.as_str());
            }
            None => {
                break;
            }
            _ => {}
        }
    }
    queue.shutdown().await;
    cm.remove_connection(current_id, true);
    for job in &mut write_jobs {
        if let Err(error) = job.cancel_document().await {
            const CLEANUP_ERROR_LOG_INTERVAL: std::time::Duration =
                std::time::Duration::from_secs(60);
            hbb_common::throttled_log!(
                CLEANUP_ERROR_LOG_INTERVAL,
                warn,
                "Failed to clean up document transfer {} on disconnect: {}",
                job.id(),
                error
            );
        }
    }
}

#[cfg(not(target_os = "ios"))]
fn finish_cm_write(
    tx: &UnboundedSender<Data>,
    conn_id: i32,
    id: i32,
    message: Option<Message>,
) {
    let reply = message.and_then(|msg| {
        msg.write_to_bytes()
            .map_err(|e| log::error!("Cannot encode write result for {}: {}", id, e))
            .ok()
    });
    allow_err!(tx.send(Data::WriteJobFinished { conn_id, id, reply }));
}

// A failed digest, confirmation or block is terminal. Release the writer
// before acknowledging it so a queued Done cannot publish a partial file.
#[cfg(not(target_os = "ios"))]
async fn fail_cm_write(
    jobs: &mut Vec<fs::TransferJob>,
    id: i32,
    file_num: i32,
    error: String,
    tx: &UnboundedSender<Data>,
    tx_log: Option<&UnboundedSender<String>>,
    conn_id: i32,
) {
    let Some(job) = fs::remove_job(id, jobs) else {
        return;
    };
    let number = if job.files().get(file_num as usize).is_some() { file_num } else { -1 };
    if let Some(log) = tx_log {
        let _ = log.send(fs::serialize_read_error(&job, number, &error));
    }
    #[cfg(target_os = "android")]
    let mut job = job;
    #[cfg(target_os = "android")]
    if let Err(err) = job.cancel_document().await {
        const CLEANUP_ERROR_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
        hbb_common::throttled_log!(
            CLEANUP_ERROR_LOG_INTERVAL,
            warn,
            "Failed to clean up document transfer {}: {}",
            id,
            err
        );
    }
    drop(job);
    finish_cm_write(tx, conn_id, id, Some(fs::new_error(id, error, number)));
}

#[cfg(not(target_os = "ios"))]
enum CmFsEvent {
    Incoming(ipc::FS),
    Finished((i32, i32, ResultType<ipc::FS>)),
}

#[cfg(not(target_os = "ios"))]
fn cm_finish_queue() -> fs::FinishQueue<ipc::FS> {
    fs::FinishQueue::with_payload_size(|msg: &ipc::FS| match msg {
        ipc::FS::WriteBlock { data, .. } => data.len(),
        ipc::FS::CheckDigest { content_sha256, .. } => content_sha256.len(),
        ipc::FS::SendConfirm(bytes) => bytes.len(),
        _ => 0,
    })
}

#[cfg(not(target_os = "ios"))]
fn write_boundary(msg: &ipc::FS) -> Option<(i32, fs::FinishBoundary)> {
    use base::fs::FinishBoundary as Boundary;
    use crate::ipc::FS;

    match msg {
        FS::WriteBlock { id, file_num, .. } => Some((*id, Boundary::Block(*file_num))),
        FS::CheckDigest { id, file_num, .. } => Some((*id, Boundary::Digest(*file_num))),
        FS::WriteDone { id, .. } => Some((*id, Boundary::Done)),
        FS::CancelWrite { id } => Some((*id, Boundary::Cancel)),
        FS::WriteError { id, .. } => Some((*id, Boundary::Interrupt)),
        FS::SendConfirm(bytes) => FileTransferSendConfirmRequest::parse_from_bytes(bytes)
            .ok()
            .map(|request| (request.id, Boundary::Ordered)),
        _ => None,
    }
}

// Both CM transports leave the job in write_jobs while the worker owns its
// open file. Replay checks for a new boundary without rejoining the input FIFO.
#[cfg(not(target_os = "ios"))]
async fn dispatch_fs(
    queue: &mut fs::FinishQueue<ipc::FS>,
    event: CmFsEvent,
    write_jobs: &mut Vec<fs::TransferJob>,
    read_jobs: &mut Vec<fs::TransferJob>,
    tx: &UnboundedSender<Data>,
    tx_log: Option<&UnboundedSender<String>>,
    conn_id: i32,
) {
    let (msg, replay) = match event {
        CmFsEvent::Incoming(msg) => (msg, false),
        CmFsEvent::Finished((_, _, Ok(msg))) => (msg, true),
        CmFsEvent::Finished((id, file_num, Err(err))) => {
            queue.forget(id);
            fail_cm_write(write_jobs, id, file_num, err.to_string(), tx, tx_log, conn_id).await;
            return;
        }
    };
    let Some((id, boundary)) = write_boundary(&msg) else {
        handle_fs(msg, write_jobs, read_jobs, tx, tx_log, conn_id).await;
        return;
    };
    let Some(job) = fs::get_job(id, write_jobs) else {
        queue.forget(id);
        return;
    };
    let ready = if replay {
        queue.resume(job, boundary, msg)
    } else {
        queue.submit(job, boundary, msg)
    };
    if let Some(msg) = ready {
        handle_fs(msg, write_jobs, read_jobs, tx, tx_log, conn_id).await;
        if fs::get_job_immutable(id, write_jobs).is_none() {
            queue.forget(id);
        }
    }
}

#[cfg(not(target_os = "ios"))]
async fn handle_fs(
    fs: ipc::FS,
    write_jobs: &mut Vec<fs::TransferJob>,
    read_jobs: &mut Vec<fs::TransferJob>,
    tx: &UnboundedSender<Data>,
    tx_log: Option<&UnboundedSender<String>>,
    current_conn_id: i32,
) {
    if let ipc::FS::NewWrite { id, file_num, .. } | ipc::FS::ReadFile { id, file_num, .. } = &fs {
        if fs::get_job_immutable(*id, write_jobs).is_some()
            || fs::get_job_immutable(*id, read_jobs).is_some()
        {
            send_raw(fs::new_error(*id, "Duplicate transfer ID", *file_num), tx);
            return;
        }
    }

    // Android is scoped-storage only, so every peer supplied path has to stay inside the
    // app workspace. This is the filesystem boundary, keep it enforced here even though
    // `Connection` rejects out-of-workspace requests earlier as well.
    #[cfg(target_os = "android")]
    {
        // (path, job id, file num, allow empty) of the peer supplied path this message
        // acts on.
        let checked: Option<(&str, i32, i32, bool)> = match &fs {
            ipc::FS::ReadEmptyDirs { dir, .. } => Some((dir.as_str(), -1, -1, false)),
            ipc::FS::ReadDir { dir, .. } => Some((dir.as_str(), -1, -1, true)),
            ipc::FS::RemoveDir { path, id, .. } | ipc::FS::CreateDir { path, id } => {
                Some((path.as_str(), *id, 0, false))
            }
            ipc::FS::Rename { path, id, .. } => Some((path.as_str(), *id, 0, false)),
            ipc::FS::RemoveFile { path, id, file_num } => {
                Some((path.as_str(), *id, *file_num, false))
            }
            ipc::FS::ReadAllFiles { path, id, .. } => Some((path.as_str(), *id, -1, false)),
            ipc::FS::NewWrite {
                path, id, file_num, ..
            }
            | ipc::FS::ReadFile {
                path, id, file_num, ..
            } => Some((path.as_str(), *id, *file_num, false)),
            _ => None,
        };
        if let Some((path, id, file_num, allow_empty)) = checked {
            if !crate::common::is_peer_path_allowed_async(path, allow_empty).await {
                log::warn!("Reject file operation outside the app workspace: {}", path);
                if matches!(&fs, ipc::FS::NewWrite { .. }) {
                    finish_cm_write(tx, current_conn_id, id, Some(fs::new_error(id, "Permission denied", file_num)));
                } else if id >= 0 {
                    send_raw(fs::new_error(id, "Permission denied", file_num), tx);
                }
                return;
            }
        }
        if let ipc::FS::Rename { path, new_name, id } = &fs {
            let destination = std::path::Path::new(path)
                .parent()
                .map(|parent| parent.join(new_name));
            let allowed = match destination.as_deref().and_then(std::path::Path::to_str) {
                Some(path) => crate::common::is_peer_path_allowed_async(path, false).await,
                None => false,
            };
            if !allowed {
                log::warn!(
                    "Reject rename destination outside the app workspace: {:?}",
                    destination
                );
                send_raw(fs::new_error(*id, "Permission denied", 0), tx);
                return;
            }
        }
    }
    match fs {
        ipc::FS::ReadEmptyDirs {
            dir,
            include_hidden,
        } => {
            read_empty_dirs(&dir, include_hidden, tx).await;
        }
        ipc::FS::ReadDir {
            dir,
            include_hidden,
        } => {
            read_dir(&dir, include_hidden, tx).await;
        }
        ipc::FS::RemoveDir {
            path,
            id,
            recursive,
        } => {
            remove_dir(path, id, recursive, tx).await;
        }
        ipc::FS::RemoveFile { path, id, file_num } => {
            remove_file(path, id, file_num, tx).await;
        }
        ipc::FS::CreateDir { path, id } => {
            create_dir(path, id, tx).await;
        }
        ipc::FS::NewWrite {
            path,
            id,
            file_num,
            mut files,
            overwrite_detection,
            total_size,
            conn_id,
        } => {
            // Convert files to FileEntry
            let file_entries: Vec<FileEntry> = files
                .drain(..)
                .map(|f| FileEntry {
                    name: f.0,
                    modified_time: f.1,
                    ..Default::default()
                })
                .collect();

            // cm has no show_hidden context
            // dummy remote, show_hidden, is_remote
            let mut job = fs::TransferJob::new_write(
                id,
                fs::JobType::Generic,
                "".to_string(),
                fs::DataSource::FilePath(PathBuf::from(&path)),
                file_num,
                false,
                false,
                overwrite_detection,
            );
            if let Err(e) = job.set_files(file_entries) {
                log::warn!("Reject unsafe transfer file list for {}: {}", path, e);
                finish_cm_write(tx, current_conn_id, id, Some(fs::new_error(id, e, file_num)));
                return;
            }
            job.total_size = total_size;
            job.conn_id = conn_id;
            write_jobs.push(job);
        }
        ipc::FS::CancelWrite { id } => {
            if let Some(mut job) = fs::remove_job(id, write_jobs) {
                #[cfg(target_os = "android")]
                let reply = job.cancel_document().await.err()
                    .map(|error| fs::new_error(id, error, job.file_num()));
                #[cfg(not(target_os = "android"))]
                let reply = None;
                job.remove_download_file();
                if let Some(tx) = tx_log {
                    if let Err(e) = tx.send(serialize_transfer_job(&job, false, true, "")) {
                        log::error!("error sending transfer job log via IPC: {}", e);
                    }
                }
                drop(job);
                finish_cm_write(tx, current_conn_id, id, reply);
            }
        }
        ipc::FS::WriteDone { id, file_num } => {
            // FinishQueue delivers Done only after the last publication succeeds.
            if let Some(job) = fs::remove_job(id, write_jobs) {
                tx_log.map(|tx| tx.send(serialize_transfer_job(&job, true, false, "")));
                drop(job);
                finish_cm_write(tx, current_conn_id, id, Some(fs::new_done(id, file_num)));
            }
        }
        ipc::FS::WriteError { id, file_num, err } => {
            fail_cm_write(write_jobs, id, file_num, err, tx, tx_log, current_conn_id).await;
        }
        ipc::FS::WriteBlock {
            id,
            file_num,
            data,
            compressed,
        } => {
            if let Some(job) = fs::get_job(id, write_jobs) {
                let failed_file = job.download_error_number(file_num, true);
                if let Err(err) = job
                    .write(FileTransferBlock {
                        id,
                        file_num,
                        data,
                        compressed,
                        ..Default::default()
                    })
                    .await
                {
                    fail_cm_write(
                        write_jobs, id, failed_file, err.to_string(), tx, tx_log, current_conn_id,
                    ).await;
                }
            }
        }
        ipc::FS::CheckDigest {
            id,
            file_num,
            file_size,
            last_modified,
            is_upload,
            is_resume,
            content_sha256,
        } => {
            if let Some(job) = fs::get_job(id, write_jobs) {
                let mut req = FileTransferSendConfirmRequest {
                    id,
                    file_num,
                    union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(0)),
                    ..Default::default()
                };
                let digest = FileTransferDigest {
                    id,
                    file_num,
                    last_modified,
                    file_size,
                    is_upload,
                    is_resume,
                    content_sha256,
                    ..Default::default()
                };
                if job.files().get(file_num as usize).is_some() {
                    if matches!(&job.data_source, fs::DataSource::FilePath(_)) {
                        let failed_file = job.download_error_number(file_num, false);
                        job.is_resume = is_resume;
                        #[cfg(target_os = "android")]
                        let digest_result = if job.is_document() {
                            job.document_digest(is_resume, &digest).await
                        } else {
                            job.download_digest(is_resume, &digest).await
                        };
                        #[cfg(not(target_os = "android"))]
                        let digest_result = job.download_digest(is_resume, &digest).await;
                        match digest_result {
                            Ok(digest_result) => {
                                match digest_result {
                                    DigestCheckResult::IsSame => {
                                        req.set_skip(true);
                                        let msg_out = new_send_confirm(req);
                                        send_raw(msg_out, &tx);
                                    }
                                    DigestCheckResult::NeedConfirm(mut digest) => {
                                        // upload to server, but server has the same file, request
                                        digest.is_upload = is_upload;
                                        let mut msg_out = Message::new();
                                        let mut fr = FileResponse::new();
                                        fr.set_digest(digest);
                                        msg_out.set_file_response(fr);
                                        send_raw(msg_out, &tx);
                                    }
                                    DigestCheckResult::NoSuchFile => {
                                        let msg_out = new_send_confirm(req);
                                        send_raw(msg_out, &tx);
                                    }
                                }
                            }
                            Err(err) => {
                                fail_cm_write(
                                    write_jobs, id, failed_file, err.to_string(), tx, tx_log, current_conn_id,
                                ).await;
                            }
                        }
                    }
                }
            }
        }
        ipc::FS::SendConfirm(bytes) => {
            if let Ok(r) = FileTransferSendConfirmRequest::parse_from_bytes(&bytes) {
                if let Some(job) = fs::get_job(r.id, write_jobs) {
                    let failed_file = job.download_error_number(r.file_num, true);
                    if !job.confirm(&r).await {
                        let error = job.job_error().unwrap_or_else(|| "Invalid file confirmation".into());
                        fail_cm_write(
                            write_jobs, r.id, failed_file, error, tx, tx_log, current_conn_id,
                        ).await;
                    }
                }
            }
        }
        ipc::FS::Rename { id, path, new_name } => {
            rename_file(path, new_name, id, tx).await;
        }
        ipc::FS::ReadFile {
            path,
            id,
            file_num,
            include_hidden,
            conn_id,
            overwrite_detection,
            skip_unreadable,
            ..
        } => {
            start_read_job(
                path,
                file_num,
                include_hidden,
                id,
                conn_id,
                overwrite_detection,
                skip_unreadable,
                read_jobs,
                tx,
            )
            .await;
        }
        // Cancel an ongoing read job (file transfer from server to client).
        // Note: This only cancels jobs in `read_jobs`. It does NOT cancel `ReadAllFiles`
        // operations, which are one-shot directory scans that complete quickly and don't
        // have persistent job tracking.
        ipc::FS::CancelRead { id, conn_id: _ } => {
            if let Some(job) = fs::remove_job(id, read_jobs) {
                if let Some(tx) = tx_log {
                    if let Err(e) = tx.send(serialize_transfer_job(&job, false, true, "")) {
                        log::error!("error sending transfer job log via IPC: {}", e);
                    }
                }
            }
        }
        ipc::FS::SendConfirmForRead {
            id,
            file_num,
            skip,
            offset_blk,
            conn_id: _,
        } => {
            let req = FileTransferSendConfirmRequest {
                id,
                file_num,
                union: if skip {
                    Some(file_transfer_send_confirm_request::Union::Skip(true))
                } else {
                    Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset_blk))
                },
                ..Default::default()
            };
            if let Some((log, reply)) = fs::confirm_direct_read(read_jobs, &req).await {
                let error = reply.file_response().error();
                if let Err(e) = tx.send(Data::FileReadError {
                    id,
                    file_num: error.file_num,
                    err: error.error.clone(),
                    conn_id: current_conn_id,
                }) {
                    log::error!("error sending file read result via IPC: {}", e);
                }
                if let Some(tx) = tx_log {
                    if let Err(e) = tx.send(log) {
                        log::error!("error sending transfer job log via IPC: {}", e);
                    }
                }
            }
        }
        // Recursively list all files in a directory.
        // This is a one-shot operation that cannot be cancelled via CancelRead.
        // The operation typically completes quickly as it only reads directory metadata,
        // not file contents. File count is limited by `check_file_count_limit()`.
        ipc::FS::ReadAllFiles {
            path,
            id,
            include_hidden,
            conn_id,
        } => {
            read_all_files(path, include_hidden, id, conn_id, tx).await;
        }
        _ => {}
    }
}

/// Start a read job in CM for file transfer from server to client (Windows only).
///
/// This creates a `TransferJob` using `new_read()`, validates it, and sends the
/// initial file list back to Connection via IPC.
///
/// NOTE: This is the CM-side equivalent of `create_and_start_read_job()` in
/// `src/server/connection.rs`. On non-Windows platforms, Connection handles
/// read jobs directly. Both use `TransferJob::new_read()` with similar logic.
/// When modifying job creation or validation, ensure both paths stay in sync.
#[cfg(not(any(target_os = "ios")))]
async fn start_read_job(
    path: String,
    file_num: i32,
    include_hidden: bool,
    id: i32,
    conn_id: i32,
    overwrite_detection: bool,
    skip_unreadable: bool,
    read_jobs: &mut Vec<fs::TransferJob>,
    tx: &UnboundedSender<Data>,
) {
    let path_clone = path.clone();
    let result = spawn_blocking(move || -> ResultType<fs::TransferJob> {
        let data_source = fs::DataSource::FilePath(PathBuf::from(&path));
        fs::TransferJob::new_read(
            id,
            fs::JobType::Generic,
            "".to_string(),
            data_source,
            file_num,
            include_hidden,
            true,
            overwrite_detection,
        )
    })
    .await;

    match result {
        Ok(Ok(mut job)) => {
            // Optional: enforce file count limit for CM-side jobs to avoid
            // excessive I/O. This is applied on the job's file list produced
            // by `new_read`, similar to how AllFiles uses the same helper.
            if let Err(msg) = check_file_count_limit(job.files().len()) {
                if let Err(e) = tx.send(Data::ReadJobInitResult {
                    id,
                    file_num,
                    include_hidden,
                    conn_id,
                    result: Err(msg),
                }) {
                    log::error!("error sending ReadJobInitResult via IPC: {}", e);
                }
                return;
            }

            // Build FileDirectory from the job's file list and serialize
            let files = job.files().to_owned();
            let mut dir = FileDirectory::new();
            dir.id = id;
            dir.path = path_clone.clone();
            dir.entries = files.clone().into();

            let dir_bytes = match dir.write_to_bytes() {
                Ok(bytes) => bytes,
                Err(e) => {
                    if let Err(e) = tx.send(Data::ReadJobInitResult {
                        id,
                        file_num,
                        include_hidden,
                        conn_id,
                        result: Err(format!("serialize failed: {}", e)),
                    }) {
                        log::error!("error sending ReadJobInitResult via IPC: {}", e);
                    }
                    return;
                }
            };

            if let Err(e) = tx.send(Data::ReadJobInitResult {
                id,
                file_num,
                include_hidden,
                conn_id,
                result: Ok(dir_bytes),
            }) {
                log::error!("error sending ReadJobInitResult via IPC: {}", e);
            }

            // Attach connection id so CM can route read blocks back correctly
            job.conn_id = conn_id;
            job.skip_unreadable = skip_unreadable;
            read_jobs.push(job);
        }
        Ok(Err(e)) => {
            if let Err(e) = tx.send(Data::ReadJobInitResult {
                id,
                file_num,
                include_hidden,
                conn_id,
                result: Err(format!("validation failed: {}", e)),
            }) {
                log::error!("error sending ReadJobInitResult via IPC: {}", e);
            }
        }
        Err(e) => {
            if let Err(e) = tx.send(Data::ReadJobInitResult {
                id,
                file_num,
                include_hidden,
                conn_id,
                result: Err(format!("validation task failed: {}", e)),
            }) {
                log::error!("error sending ReadJobInitResult via IPC: {}", e);
            }
        }
    }
}

/// Process read jobs periodically, reading file blocks and sending them via IPC.
///
/// NOTE: This is the CM-side equivalent of `handle_read_jobs()` in
/// `libs/base/src/fs.rs`. The logic mirrors that implementation
/// but communicates via IPC instead of direct network stream.
/// When modifying job processing logic, ensure both implementations stay in sync.
#[cfg(not(any(target_os = "ios")))]
async fn handle_read_jobs_tick(
    jobs: &mut Vec<fs::TransferJob>,
    tx: &UnboundedSender<Data>,
    conn_id: i32,
    pipelined: bool,
) -> ReadTick {
    let Some(index) = jobs.iter().position(|job| !job.is_last_job) else {
        return ReadTick::Idle;
    };
    let job = &mut jobs[index];
    // The hash worker owns the current file until poll_read_digest returns it.
    // Open failures advance the cursor, so capture the next error index afterwards.
    if job.skip_unreadable && !job.upload_check_pending() {
        for (file_num, err) in job.skip_unreadable_files().await {
            if let Err(e) = tx.send(Data::FileReadSkipped { id: job.id, file_num, err, conn_id }) {
                log::error!("error sending FileReadSkipped via IPC: {}", e);
            }
        }
    }
    // Capture before init/read can advance the cursor, just as direct reads do.
    let mut error_number = job.file_num();
    let error = match init_read_job_for_cm(job, tx, conn_id).await {
        Err(err) => Some(err.to_string()),
        // Keep polling the IPC channel while the blocking worker owns the
        // file. No data or completion can be sent until it returns the handle.
        Ok(()) if job.upload_check_pending() => return ReadTick::HashPending,
        Ok(()) => match job.read().await {
            Err(err) => Some(err.to_string()),
            Ok(Some(block)) => {
                match tx.send(Data::FileBlockFromCM {
                    id: block.id,
                    file_num: block.file_num,
                    data: block.data,
                    compressed: block.compressed,
                    conn_id,
                    pipelined,
                }) {
                    Ok(()) => return ReadTick::Sent(block.id),
                    Err(_) => Some("CM file block channel closed".to_owned()),
                }
            }
            Ok(None) if !job.job_completed() => return ReadTick::Waiting,
            Ok(None) => {
                error_number = job.terminal_error_file_num();
                job.job_error()
            }
        },
    };
    let job = jobs.remove(index);
    let log = match &error {
        Some(err) => fs::serialize_read_error(&job, error_number, err),
        None => serialize_transfer_job(&job, true, false, ""),
    };
    let result = match error {
        Some(err) => Data::FileReadError {
            id: job.id,
            file_num: error_number,
            err,
            conn_id,
        },
        None => Data::FileReadDone {
            id: job.id,
            file_num: job.file_num(),
            conn_id,
        },
    };
    if let Err(e) = tx.send(result) {
        log::error!("error sending file read result via IPC: {}", e);
    }
    ReadTick::Finished(log)
}

/// Forward the same verified digest and resume decision as the direct sender.
#[cfg(not(any(target_os = "ios")))]
async fn init_read_job_for_cm(
    job: &mut fs::TransferJob,
    tx: &UnboundedSender<Data>,
    conn_id: i32,
) -> ResultType<()> {
    if let Some(digest) = job.poll_read_digest().await? {
        tx.send(Data::FileDigestFromCM {
            id: digest.id,
            file_num: digest.file_num,
            last_modified: digest.last_modified,
            file_size: digest.file_size,
            is_resume: digest.is_resume,
            content_sha256: digest.content_sha256,
            conn_id,
        })
        .map_err(|_| hbb_common::anyhow::anyhow!("CM file digest channel closed"))?;
    }
    Ok(())
}

#[cfg(not(any(target_os = "ios")))]
async fn read_all_files(
    path: String,
    include_hidden: bool,
    id: i32,
    conn_id: i32,
    tx: &UnboundedSender<Data>,
) {
    let path_clone = path.clone();
    let result = spawn_blocking(move || fs::get_recursive_files(&path, include_hidden)).await;

    let result = match result {
        Ok(Ok(files)) => {
            // Check file count limit to prevent excessive I/O and resource usage
            if let Err(msg) = check_file_count_limit(files.len()) {
                Err(msg)
            } else {
                // Serialize FileDirectory to protobuf bytes
                let mut fd = FileDirectory::new();
                fd.id = id;
                fd.path = path_clone.clone();
                fd.entries = files.into();
                match fd.write_to_bytes() {
                    Ok(bytes) => Ok(bytes),
                    Err(e) => Err(format!("serialize failed: {}", e)),
                }
            }
        }
        Ok(Err(e)) => Err(format!("{}", e)),
        Err(e) => Err(format!("task failed: {}", e)),
    };

    if let Err(e) = tx.send(Data::AllFilesResult {
        id,
        conn_id,
        path: path_clone,
        result,
    }) {
        log::error!("error sending AllFilesResult via IPC: {}", e);
    }
}

#[cfg(not(any(target_os = "ios")))]
async fn read_empty_dirs(dir: &str, include_hidden: bool, tx: &UnboundedSender<Data>) {
    let path = dir.to_owned();
    let path_clone = dir.to_owned();

    if let Ok(Ok(fds)) =
        spawn_blocking(move || fs::get_empty_dirs_recursive(&path, include_hidden)).await
    {
        let mut msg_out = Message::new();
        let mut file_response = FileResponse::new();
        file_response.set_empty_dirs(ReadEmptyDirsResponse {
            path: path_clone,
            empty_dirs: fds,
            ..Default::default()
        });
        msg_out.set_file_response(file_response);
        send_raw(msg_out, tx);
    }
}

#[cfg(not(any(target_os = "ios")))]
async fn read_dir(dir: &str, include_hidden: bool, tx: &UnboundedSender<Data>) {
    let path = {
        if dir.is_empty() {
            #[cfg(target_os = "android")]
            let home = fs::get_path(&fs::get_home_as_string());
            #[cfg(not(target_os = "android"))]
            let home = hbb_common::config::Config::get_home();
            home
        } else {
            fs::get_path(dir)
        }
    };
    let result = spawn_blocking(move || fs::read_dir(&path, include_hidden)).await;
    let msg_out = match result {
        Ok(Ok(fd)) => {
            let mut msg_out = Message::new();
            let mut file_response = FileResponse::new();
            file_response.set_dir(fd);
            msg_out.set_file_response(file_response);
            msg_out
        }
        Ok(Err(err)) => fs::new_error(0, err, -1),
        Err(err) => fs::new_error(0, err, -1),
    };
    send_raw(msg_out, tx);
}

#[cfg(not(any(target_os = "ios")))]
async fn handle_result<F: std::fmt::Display, S: std::fmt::Display>(
    res: std::result::Result<std::result::Result<(), F>, S>,
    id: i32,
    file_num: i32,
    tx: &UnboundedSender<Data>,
) {
    match res {
        Err(err) => {
            send_raw(fs::new_error(id, err, file_num), tx);
        }
        Ok(Err(err)) => {
            send_raw(fs::new_error(id, err, file_num), tx);
        }
        Ok(Ok(())) => {
            send_raw(fs::new_done(id, file_num), tx);
        }
    }
}

#[cfg(not(any(target_os = "ios")))]
async fn remove_file(path: String, id: i32, file_num: i32, tx: &UnboundedSender<Data>) {
    handle_result(
        spawn_blocking(move || fs::remove_file(&path)).await,
        id,
        file_num,
        tx,
    )
    .await;
}

#[cfg(not(any(target_os = "ios")))]
async fn create_dir(path: String, id: i32, tx: &UnboundedSender<Data>) {
    handle_result(
        spawn_blocking(move || fs::create_dir(&path)).await,
        id,
        0,
        tx,
    )
    .await;
}

#[cfg(not(any(target_os = "ios")))]
async fn rename_file(path: String, new_name: String, id: i32, tx: &UnboundedSender<Data>) {
    handle_result(
        spawn_blocking(move || fs::rename_file(&path, &new_name)).await,
        id,
        0,
        tx,
    )
    .await;
}

#[cfg(not(any(target_os = "ios")))]
async fn remove_dir(path: String, id: i32, recursive: bool, tx: &UnboundedSender<Data>) {
    let path = fs::get_path(&path);
    handle_result(
        spawn_blocking(move || {
            #[cfg(target_os = "android")]
            if fs::android::is_path(&path) {
                return if recursive {
                    fs::android::remove_empty_tree(&fs::get_string(&path))
                } else {
                    fs::android::remove_empty_dir(&fs::get_string(&path))
                };
            }
            if recursive {
                fs::remove_all_empty_dir(&path)
            } else {
                std::fs::remove_dir(&path).map_err(|err| err.into())
            }
        })
        .await,
        id,
        0,
        tx,
    )
    .await;
}

#[cfg(not(any(target_os = "ios")))]
fn send_raw(msg: Message, tx: &UnboundedSender<Data>) {
    match msg.write_to_bytes() {
        Ok(bytes) => {
            allow_err!(tx.send(Data::RawMessage(bytes)));
        }
        err => allow_err!(err),
    }
}

#[cfg(windows)]
fn cm_inner_send(id: i32, data: Data) {
    let lock = CLIENTS.read().unwrap();
    if id != 0 {
        if let Some(s) = lock.get(&id) {
            allow_err!(s.tx.send(data));
        }
    } else {
        for s in lock.values() {
            allow_err!(s.tx.send(data.clone()));
        }
    }
}

pub fn can_elevate() -> bool {
    #[cfg(windows)]
    return !crate::platform::is_installed();
    #[cfg(not(windows))]
    return false;
}

pub fn elevate_portable(_id: i32) {
    #[cfg(windows)]
    {
        let lock = CLIENTS.read().unwrap();
        if let Some(s) = lock.get(&_id) {
            allow_err!(s.tx.send(ipc::Data::DataPortableService(
                ipc::DataPortableService::RequestStart
            )));
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn handle_incoming_voice_call(id: i32, accept: bool) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        // Not handled in iOS yet.
        #[cfg(not(any(target_os = "ios")))]
        allow_err!(client.tx.send(Data::VoiceCallResponse(accept)));
    };
}

#[cfg(any(target_os = "android", target_os = "ios", feature = "flutter"))]
#[inline]
pub fn close_voice_call(id: i32) {
    if let Some(client) = CLIENTS.read().unwrap().get(&id) {
        // Not handled in iOS yet.
        #[cfg(not(any(target_os = "ios")))]
        allow_err!(client.tx.send(Data::CloseVoiceCall("".to_owned())));
    };
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn quit_cm() {
    // in case of std::process::exit not work
    log::info!("quit cm");
    CLIENTS.write().unwrap().clear();
    // `quit_gui()` ends the process on Windows and macOS, but on Linux it calls
    // `gtk_main_quit()`, which has no effect in the Flutter connection manager:
    // `flutter/linux/main.cc` runs `g_application_run()` (GtkApplication), so
    // `gtk_main()` is never called. Exit directly instead, otherwise this
    // process keeps running while no longer serving the `_cm` ipc endpoint, so
    // the server can't reuse it and spawns one more connection manager.
    //
    // NOTE: a client merely disconnecting does not come here, the Flutter side
    // closes the window then, so this is a fallback rather than an explanation
    // for the stale processes of #15698.
    #[cfg(all(target_os = "linux", feature = "flutter"))]
    std::process::exit(0);
    #[cfg(not(all(target_os = "linux", feature = "flutter")))]
    crate::platform::quit_gui();
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::ipc::Data;
    use base::message_proto::{FileDirectory, Message};
    use hbb_common::tokio::{runtime::Runtime, sync::mpsc::unbounded_channel};
    use std::fs;

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test(flavor = "multi_thread")]
    async fn manager_closes_only_without_a_session() -> ResultType<()> {
        use hbb_common::tokio::time;
        use parity_tokio_ipc::{dummy_endpoint, Endpoint};

        #[derive(Clone)]
        struct NoUi;
        impl InvokeUiCM for NoUi {
            fn add_connection(&self, _: &Client) {}
            fn remove_connection(&self, _: i32, _: bool) {}
            fn new_message(&self, _: i32, _: String) {}
            fn change_theme(&self, _: String) {}
            fn change_language(&self) {}
            fn show_elevation(&self, _: bool) {}
            fn update_voice_call_state(&self, _: &Client) {}
            fn file_transfer_log(&self, _: &str, _: &str) {}
        }
        async fn window_closes() -> bool {
            spawn_blocking(stop_ipc_if_idle).await.unwrap()
        }

        let endpoint = dummy_endpoint();
        let incoming = Endpoint::new(endpoint.clone()).incoming()?;
        let cm = ConnectionManager { ui_handler: NoUi };
        tokio::spawn(accept_sessions(incoming, cm));
        while STOP_IPC.lock().unwrap().is_none() {
            time::sleep(time::Duration::from_millis(1)).await;
        }

        let mut session = ipc::ConnectionTmpl::new(Endpoint::connect(&endpoint).await?);
        time::sleep(time::Duration::from_millis(100)).await; // until the listener has seen it
        assert!(!window_closes().await, "connected, no login yet");
        session
            .send(&Data::Login {
                id: 7,
                is_file_transfer: false,
                is_view_camera: false,
                is_terminal: true,
                peer_id: "".to_owned(),
                name: "".to_owned(),
                avatar: "".to_owned(),
                authorized: true,
                port_forward: "".to_owned(),
                keyboard: false,
                clipboard: false,
                audio: false,
                file: false,
                file_transfer_enabled: false,
                restart: false,
                recording: false,
                block_input: false,
                from_switch: false,
                privacy_mode: false,
            })
            .await?;
        time::timeout(time::Duration::from_secs(10), async {
            while get_clients_length() == 0 {
                time::sleep(time::Duration::from_millis(1)).await;
            }
        })
        .await?;
        assert!(!window_closes().await, "logged in");
        drop(session);
        time::timeout(time::Duration::from_secs(10), async {
            while !window_closes().await {
                time::sleep(time::Duration::from_millis(10)).await;
            }
        })
        .await?;
        // The next session needs another manager. Windows closes the pipe a moment after the answer.
        time::timeout(time::Duration::from_secs(10), async {
            while Endpoint::connect(&endpoint).await.is_ok() {
                time::sleep(time::Duration::from_millis(1)).await;
            }
        })
        .await?;
        #[cfg(unix)]
        fs::remove_file(endpoint)?;
        Ok(())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn drain_finishes(
        queue: &mut base::fs::FinishQueue<ipc::FS>,
        writes: &mut Vec<base::fs::TransferJob>,
        tx: &UnboundedSender<Data>,
        tx_log: Option<&UnboundedSender<String>>,
        conn_id: i32,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while writes.iter().any(|job| queue.is_pending(job.id())) {
                let event = CmFsEvent::Finished(queue.next().await);
                dispatch_fs(queue, event, writes, &mut Vec::new(), tx, tx_log, conn_id).await;
            }
        }).await.expect("timed out waiting for CM publication");
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn write_batch(
        messages: impl IntoIterator<Item = ipc::FS>,
        writes: &mut Vec<base::fs::TransferJob>,
        tx: &UnboundedSender<Data>,
        tx_log: Option<&UnboundedSender<String>>,
        conn_id: i32,
    ) {
        let mut queue = base::fs::FinishQueue::default();
        for msg in messages {
            dispatch_fs(
                &mut queue, CmFsEvent::Incoming(msg), writes, &mut Vec::new(), tx, tx_log, conn_id,
            ).await;
        }
        drain_finishes(&mut queue, writes, tx, tx_log, conn_id).await;
        queue.shutdown().await;
    }

    #[test]
    fn cliprdr_requires_authorization_context_and_both_permissions_even_on_first_packet() {
        for grants in 0..32 {
            assert_eq!(
                cliprdr_allowed(
                    grants & 1 != 0,
                    grants & 2 != 0,
                    grants & 4 != 0,
                    grants & 8 != 0,
                    grants & 16 != 0,
                ),
                grants == 31,
            );
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn duplicate_transfer_ids_never_replace_an_active_read_or_write() {
        for existing_read in [false, true] {
            let mut original = base::fs::TransferJob::default();
            original.id = 11;
            original.file_num = 3;
            let (mut writes, mut reads) = (Vec::new(), Vec::new());
            if existing_read {
                reads.push(original);
            } else {
                writes.push(original);
            }
            let (tx, mut rx) = unbounded_channel();
            for request in [
                ipc::FS::NewWrite {
                    path: String::new(),
                    id: 11,
                    file_num: 0,
                    files: Vec::new(),
                    overwrite_detection: false,
                    total_size: 0,
                    conn_id: 1,
                },
                ipc::FS::ReadFile {
                    path: String::new(),
                    id: 11,
                    file_num: 0,
                    include_hidden: false,
                    conn_id: 1,
                    overwrite_detection: false,
                    pipelined: false,
                    skip_unreadable: false,
                },
            ] {
                handle_fs(request, &mut writes, &mut reads, &tx, None, 1).await;
                let Ok(Data::RawMessage(bytes)) = rx.try_recv() else {
                    panic!("duplicate ID was not rejected");
                };
                let reply = Message::parse_from_bytes(&bytes).unwrap();
                let error = reply.file_response().error();
                assert_eq!(error.id, 11);
                assert_eq!(error.error, "Duplicate transfer ID");
                assert_eq!(reads.len() + writes.len(), 1);
                let active = if existing_read { &reads } else { &writes };
                assert_eq!(active[0].file_num(), 3);
            }
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_write_failure_and_cancel_are_distinct_from_unrelated_errors() {
        let (mut writes, mut reads) = (Vec::new(), Vec::new());
        let (tx, mut rx) = unbounded_channel();
        let invalid = ipc::FS::NewWrite {
            path: String::new(),
            id: 12,
            file_num: 0,
            files: vec![("../outside".into(), 0)],
            overwrite_detection: false,
            total_size: 1,
            conn_id: 5,
        };
        handle_fs(invalid, &mut writes, &mut reads, &tx, None, 5).await;
        assert!(writes.is_empty());
        let raw = serde_json::to_vec(&rx.try_recv().unwrap()).unwrap();
        let Data::WriteJobFinished { conn_id: 5, id: 12, reply: Some(bytes) } =
            serde_json::from_slice::<Data>(&raw).unwrap()
        else {
            panic!("missing failed write acknowledgement");
        };
        let message = Message::parse_from_bytes(&bytes).unwrap();
        assert_eq!(message.file_response().error().id, 12);
        assert!(!message.file_response().error().error.is_empty());

        let mut retry = base::fs::TransferJob::default();
        retry.id = 12;
        writes.push(retry);
        send_raw(base::fs::new_error(12, "rename failed", 0), &tx);
        assert!(matches!(rx.try_recv(), Ok(Data::RawMessage(_))));
        handle_fs(ipc::FS::CancelWrite { id: 12 }, &mut writes, &mut reads, &tx, None, 5).await;
        assert!(matches!(
            rx.try_recv(),
            Ok(Data::WriteJobFinished { conn_id: 5, id: 12, reply: None })
        ));
        assert!(writes.is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn pipelined_reads_wait_for_credit_and_report_completion() -> ResultType<()> {
        use hbb_common::timeout;
        use parity_tokio_ipc::{dummy_endpoint, Endpoint};

        #[derive(Clone)]
        struct Progress(std::sync::mpsc::Sender<String>);
        impl InvokeUiCM for Progress {
            fn add_connection(&self, _: &Client) {}
            fn remove_connection(&self, _: i32, _: bool) {}
            fn new_message(&self, _: i32, _: String) {}
            fn change_theme(&self, _: String) {}
            fn change_language(&self) {}
            fn show_elevation(&self, _: bool) {}
            fn update_voice_call_state(&self, _: &Client) {}
            fn file_transfer_log(&self, _: &str, log: &str) {
                self.0.send(log.to_owned()).unwrap();
            }
        }

        let endpoint = dummy_endpoint();
        let mut listener = Endpoint::new(endpoint.clone()).incoming()?;
        let mut peer = ipc::ConnectionTmpl::new(Endpoint::connect(&endpoint).await?);
        let stream = Connection::new(listener.next().await.unwrap()?);
        #[cfg(unix)]
        fs::remove_file(endpoint)?;
        let (tx, logs) = std::sync::mpsc::channel();
        let cm = ConnectionManager {
            ui_handler: Progress(tx),
        };
        let task = tokio::spawn(IpcTaskRunner::ipc_task(stream, cm, std::sync::Arc::new(())));
        let path = std::env::temp_dir().join(format!("{}.7z", uuid::Uuid::new_v4()));
        let size = 16 * 128 * 1024;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?
            .set_len(size)?;
        peer.send(&Data::FS(ipc::FS::ReadFile {
            path: path.to_string_lossy().into_owned(),
            id: 1,
            file_num: 0,
            include_hidden: false,
            conn_id: 0,
            overwrite_detection: false,
            pipelined: true,
            skip_unreadable: false,
        }))
        .await?;
        assert!(matches!(
            peer.next_timeout(5000).await?,
            Some(Data::ReadJobInitResult { result: Ok(_), .. })
        ));
        for _ in 0..16 {
            assert!(matches!(
                peer.next_timeout(5000).await?,
                Some(Data::FileBlockFromCM { id: 1, conn_id: 0, pipelined: true, .. })
            ));
            assert_eq!(timeout(5000, peer.next_raw()).await??.len(), 128 * 1024);
        }
        // A stale ACK cannot free a slot for the empty EOF block.
        peer.send(&Data::FileBlockConsumed { id: 1, conn_id: 9 }).await?;
        peer.send(&Data::FileBlockConsumed { id: 2, conn_id: 0 }).await?;
        assert!(peer.next_timeout2(100).await.is_none());
        peer.send(&Data::FileBlockConsumed { id: 1, conn_id: 0 }).await?;
        assert!(matches!(
            peer.next_timeout(5000).await?,
            Some(Data::FileBlockFromCM { id: 1, conn_id: 0, pipelined: true, .. })
        ));
        assert!(timeout(5000, peer.next_raw()).await??.is_empty());
        peer.send(&Data::FileBlockConsumed { id: 1, conn_id: 0 }).await?;
        assert!(matches!(
            peer.next_timeout(5000).await?,
            Some(Data::FileReadDone { id: 1, .. })
        ));
        peer.send(&Data::Close).await?;
        timeout(5000, task).await??;
        fs::remove_file(path)?;

        let last: serde_json::Value = serde_json::from_str(&logs.try_iter().last().unwrap())?;
        assert_eq!(last["id"], 1);
        assert_eq!(last["finishedSize"], size);
        assert_eq!(last["done"], true);
        Ok(())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn cancel_reclaims_only_its_queued_blocks_and_keeps_the_connection_bounded() {
        let mut window = ReadWindow { pipelined: true, ..Default::default() };
        for id in 1..=16 {
            assert!(window.has_credit());
            let _ = window.on_tick(ReadTick::Sent(id), &[]);
        }
        assert!(!window.has_credit());
        assert!(window.forward(1));
        window.cancel(1);
        window.cancel(2);
        assert!(!window.immediate && !window.has_credit());
        assert!(!window.forward(2));
        assert!(window.has_credit());
        let _ = window.on_tick(ReadTick::Sent(2), &[]);
        assert!(!window.has_credit());
        window.consumed(2);
        assert!(!window.has_credit());
        window.consumed(1);
        for id in (3..=16).chain([2]) {
            assert!(window.forward(id));
            window.consumed(id);
        }
        assert!(window.forwarded.is_empty() && window.queued.is_empty());
        for tick in [ReadTick::Waiting, ReadTick::HashPending, ReadTick::Idle] {
            window.immediate = true;
            assert!(window.on_tick(tick, &[]).is_none());
            assert!(!window.immediate);
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[test]
    fn legacy_cm_reads_do_not_require_credits_in_either_direction() {
        let request = r#"{"t":"ReadFile","c":{"path":"a","id":5,"file_num":0,"include_hidden":false,"conn_id":2,"overwrite_detection":false}}"#;
        let block = r#"{"t":"FileBlockFromCM","c":{"id":5,"file_num":0,"conn_id":2,"compressed":false}}"#;
        assert!(matches!(
            serde_json::from_str::<ipc::FS>(request).unwrap(),
            ipc::FS::ReadFile { pipelined: false, skip_unreadable: false, .. }
        ));
        assert!(matches!(
            serde_json::from_str::<Data>(block).unwrap(),
            Data::FileBlockFromCM { pipelined: false, .. }
        ));
        let mut window = ReadWindow::default();
        for _ in 0..20 {
            let _ = window.on_tick(ReadTick::Sent(5), &[]);
            assert!(window.has_credit() && !window.immediate);
        }
        window.last_progress = Some(tokio::time::Instant::now());
        assert!(window.on_tick(ReadTick::Sent(5), &[]).is_none());
        assert_eq!(window.on_tick(ReadTick::Finished("done".into()), &[]).as_deref(), Some("done"));
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_unreadable_entries_preserve_indices_hash_wait_and_terminal_status() -> ResultType<()> {
        use std::time::Duration;

        for (opt_in, all_missing, changed) in [
            (false, false, false),
            (true, true, false),
            (true, false, false),
            (true, false, true),
        ] {
            let dir = std::env::temp_dir().join(format!("idesk_cm_skip_{}", uuid::Uuid::new_v4()));
            fs::create_dir(&dir)?;
            for name in ["a.zip", "b.zip", "c.zip"] {
                fs::write(dir.join(name), b"data")?;
            }
            let (tx, mut rx) = unbounded_channel();
            let (mut reads, mut writes) = (Vec::new(), Vec::new());
            let request = ipc::FS::ReadFile {
                path: dir.to_string_lossy().into_owned(), id: 7, file_num: 0,
                include_hidden: false, conn_id: 8, overwrite_detection: true,
                pipelined: true, skip_unreadable: opt_in,
            };
            handle_fs(request, &mut writes, &mut reads, &tx, None, 8).await;
            let Data::ReadJobInitResult { result: Ok(listing), .. } = rx.try_recv().unwrap()
                else { panic!("folder was not listed") };
            let listing = FileDirectory::parse_from_bytes(&listing)?;
            assert_eq!(listing.entries.len(), 3);
            // Remove files after listing, independent of OS permissions and directory order.
            for (number, file) in listing.entries.iter().enumerate() {
                if number != 1 || all_missing {
                    fs::remove_file(dir.join(&file.name))?;
                } else if changed {
                    fs::write(dir.join(&file.name), b"changed size")?;
                }
            }
            let mut tick = handle_read_jobs_tick(&mut reads, &tx, 8, true).await;
            if opt_in {
                assert!(matches!(rx.try_recv(), Ok(Data::FileReadSkipped {
                    id: 7, conn_id: 8, file_num: 0, ..
                })));
                if all_missing {
                    assert!(matches!(rx.try_recv(), Ok(Data::FileReadSkipped { file_num: 1, .. })));
                } else {
                    assert!(matches!(tick, ReadTick::HashPending));
                    tokio::time::timeout(Duration::from_secs(10), async {
                        while matches!(tick, ReadTick::HashPending) {
                            assert!(reads[0].upload_check_pending() && rx.try_recv().is_err());
                            assert_eq!(reads[0].file_num(), 1);
                            tokio::time::sleep(Duration::from_millis(1)).await;
                            tick = handle_read_jobs_tick(&mut reads, &tx, 8, true).await;
                        }
                    }).await.unwrap();
                    if !changed {
                        assert!(matches!(tick, ReadTick::Waiting));
                        assert!(matches!(rx.try_recv(), Ok(Data::FileDigestFromCM { file_num: 1, .. })));
                        let confirm = ipc::FS::SendConfirmForRead {
                            id: 7, file_num: 1, skip: false, offset_blk: 0, conn_id: 8,
                        };
                        handle_fs(confirm, &mut writes, &mut reads, &tx, None, 8).await;
                        for expected in [b"data".as_slice(), &[]] {
                            assert!(matches!(
                                handle_read_jobs_tick(&mut reads, &tx, 8, true).await,
                                ReadTick::Sent(7)
                            ));
                            let Data::FileBlockFromCM { file_num: 1, data, .. } = rx.try_recv().unwrap()
                                else { panic!("missing readable middle file") };
                            assert_eq!(data.as_ref(), expected);
                        }
                        tick = handle_read_jobs_tick(&mut reads, &tx, 8, true).await;
                    }
                }
            }
            let ReadTick::Finished(log) = tick else { panic!("missing terminal log") };
            let row: serde_json::Value = serde_json::from_str(&log)?;
            if opt_in && !changed {
                assert!(matches!(rx.try_recv(), Ok(Data::FileReadSkipped { file_num: 2, .. })));
                assert!(matches!(rx.try_recv(), Ok(Data::FileReadDone { id: 7, file_num: 3, conn_id: 8 })));
                assert_eq!(row["fileNum"], 3);
                assert_eq!(row["done"], true);
            } else {
                let expected = if changed { 1 } else { 0 };
                assert!(matches!(rx.try_recv(), Ok(Data::FileReadError {
                    id: 7, file_num, conn_id: 8, ..
                }) if file_num == expected));
                assert_eq!(row["fileNum"], expected);
                assert_eq!(row["done"], false);
            }
            assert!(reads.is_empty() && writes.is_empty() && rx.try_recv().is_err());
            fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_echoes_manifest_end_for_an_upload_with_no_readable_files() {
        let dir = std::env::temp_dir().join(format!("idesk_cm_empty_{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let (tx, mut rx) = unbounded_channel();
        let (mut reads, mut writes) = (Vec::new(), Vec::new());
        let mut queue = cm_finish_queue();
        for request in [
            ipc::FS::NewWrite {
                id: 9, conn_id: 8, path: dir.to_string_lossy().into_owned(), file_num: 0,
                files: vec![("a".into(), 0), ("b".into(), 0)], total_size: 8,
                overwrite_detection: true,
            },
            ipc::FS::WriteDone { id: 9, file_num: 2 },
        ] {
            dispatch_fs(
                &mut queue, CmFsEvent::Incoming(request), &mut writes, &mut reads, &tx, None, 8,
            ).await;
        }
        let Data::WriteJobFinished { id: 9, conn_id: 8, reply: Some(bytes) } = rx.try_recv().unwrap()
            else { panic!("missing upload acknowledgement") };
        let message = Message::parse_from_bytes(&bytes).unwrap();
        assert!(message.file_response().has_done());
        assert_eq!(message.file_response().done().file_num, 2);
        assert!(reads.is_empty() && writes.is_empty() && rx.try_recv().is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir(dir).unwrap();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cancelling_a_pending_cm_hash_does_not_emit_a_digest_block_or_done() {
        use base::fs::{DataSource, JobType, TransferJob};
        let path = std::env::temp_dir().join(format!("idesk_cm_cancel_{}", uuid::Uuid::new_v4()));
        fs::write(&path, b"unfinished").unwrap();
        let mut reads = vec![TransferJob::new_read(
            4, JobType::Generic, String::new(), DataSource::FilePath(path.clone()), 0, true, true, true,
        ).unwrap()];
        let (tx, mut rx) = unbounded_channel();
        let mut window = ReadWindow { pipelined: true, immediate: true, ..Default::default() };
        let tick = handle_read_jobs_tick(&mut reads, &tx, 7, true).await;
        assert!(matches!(tick, ReadTick::HashPending));
        assert!(window.on_tick(tick, &reads).is_none());
        assert!(!window.immediate && window.queued.is_empty());
        assert!(reads[0].upload_check_pending());
        let mut writes = Vec::new();
        let early = ipc::FS::SendConfirmForRead {
            id: 4, file_num: 0, skip: false, offset_blk: 0, conn_id: 7,
        };
        handle_fs(early, &mut writes, &mut reads, &tx, None, 7).await;
        assert!(!reads[0].file_confirmed());
        let cancel = ipc::FS::CancelRead { id: 4, conn_id: 7 };
        handle_fs(cancel, &mut writes, &mut reads, &tx, None, 7).await;
        assert!(reads.is_empty());
        assert!(matches!(handle_read_jobs_tick(&mut reads, &tx, 7, true).await, ReadTick::Idle));
        assert!(rx.try_recv().is_err());
        fs::remove_file(path).unwrap();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cancelling_a_directory_waiting_on_its_next_digest_unblocks_the_next_cm_read() {
        use base::fs::{DataSource, JobType, TransferJob};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("idesk_cm_queue_{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let first = dir.join("first.zip");
        let next = dir.join("next.zip");
        fs::write(&first, b"first").unwrap();
        fs::write(&next, b"next").unwrap();
        let mut reads = vec![
            TransferJob::new_read(
                4, JobType::Generic, String::new(), DataSource::FilePath(dir.clone()), 1, true, true, true,
            ).unwrap(),
            TransferJob::new_read(
                5, JobType::Generic, String::new(), DataSource::FilePath(next.clone()), 0, true, true, false,
            ).unwrap(),
        ];
        let (tx, mut rx) = unbounded_channel();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !reads[0].file_is_waiting() {
                assert!(matches!(
                    handle_read_jobs_tick(&mut reads, &tx, 7, true).await,
                    ReadTick::HashPending | ReadTick::Waiting
                ));
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }).await.unwrap();
        assert!(matches!(rx.try_recv(), Ok(Data::FileDigestFromCM { id: 4, file_num: 1, .. })));
        assert!(matches!(handle_read_jobs_tick(&mut reads, &tx, 7, true).await, ReadTick::Waiting));
        assert!(rx.try_recv().is_err());

        handle_fs(
            ipc::FS::CancelRead { id: 4, conn_id: 7 }, &mut Vec::new(), &mut reads, &tx, None, 7,
        ).await;
        assert!(matches!(handle_read_jobs_tick(&mut reads, &tx, 7, true).await, ReadTick::Sent(5)));
        let Ok(Data::FileBlockFromCM { id: 5, file_num: 0, data, .. }) = rx.try_recv() else {
            panic!("the queued read did not resume after cancellation");
        };
        assert_eq!(data.as_ref(), b"next");
        drop(reads);
        fs::remove_file(first).unwrap();
        fs::remove_file(next).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_read_waits_for_digest_then_seeks_only_on_a_verified_handle() {
        use base::fs::{DataSource, JobType, TransferJob};
        use hbb_common::sha2::{Digest, Sha256};
        use std::time::Duration;

        let path = std::env::temp_dir().join(format!("idesk_cm_read_{}.zip", uuid::Uuid::new_v4()));
        fs::write(&path, b"abcdef").unwrap();
        let mut reads = vec![TransferJob::new_read(
            3, JobType::Generic, String::new(), DataSource::FilePath(path.clone()), 0, true, true, true,
        ).unwrap()];
        let (tx, mut rx) = unbounded_channel();
        tokio::time::timeout(Duration::from_secs(10), async {
            for step in 0..2 {
                let event = loop {
                    assert!(matches!(
                        handle_read_jobs_tick(&mut reads, &tx, 7, false).await,
                        ReadTick::HashPending | ReadTick::Waiting | ReadTick::Sent(3)
                    ));
                    if let Ok(event) = rx.try_recv() {
                        break event;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                };
                match (step, event) {
                    (0, Data::FileDigestFromCM {
                        id: 3, conn_id: 7, file_num: 0, file_size: 6, content_sha256, ..
                    }) => {
                        let hash: [u8; 32] = Sha256::digest(b"abcdef").into();
                        assert_eq!(content_sha256.as_ref(), &hash[..]);
                        assert!(reads[0].file_is_waiting());
                        assert!(rx.try_recv().is_err());
                        let confirm = ipc::FS::SendConfirmForRead {
                            id: 3, file_num: 0, skip: false, offset_blk: 3, conn_id: 7,
                        };
                        handle_fs(confirm, &mut Vec::new(), &mut reads, &tx, None, 7).await;
                    }
                    (1, Data::FileBlockFromCM {
                        id: 3, file_num: 0, conn_id: 7, data, compressed: false, pipelined: false,
                    }) => assert_eq!(data.as_ref(), b"def"),
                    _ => panic!("unexpected CM read event"),
                }
            }
        }).await.unwrap();
        handle_fs(
            ipc::FS::CancelRead { id: 3, conn_id: 7 }, &mut Vec::new(), &mut reads, &tx, None, 7,
        ).await;
        assert!(reads.is_empty());
        assert!(rx.try_recv().is_err());
        fs::remove_file(path).unwrap();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_ipc_read_skips_the_first_file_by_choice_and_completes_the_second() {
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("idesk_cm_choice_{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a.zip"), b"abc").unwrap();
        fs::write(dir.join("b.zip"), b"def").unwrap();
        let (tx, mut rx) = unbounded_channel();
        let (mut writes, mut reads) = (Vec::new(), Vec::new());
        let mut queue = cm_finish_queue();
        let start = ipc::FS::ReadFile {
            path: dir.to_string_lossy().into_owned(), id: 43, file_num: 0,
            include_hidden: false, conn_id: 7, overwrite_detection: true,
            pipelined: true,
            skip_unreadable: false,
        };
        dispatch_fs(
            &mut queue, CmFsEvent::Incoming(start), &mut writes, &mut reads, &tx, None, 7,
        ).await;
        let Ok(Data::ReadJobInitResult {
            id: 43, file_num: 0, conn_id: 7, result: Ok(bytes), ..
        }) = rx.try_recv() else { panic!("missing CM file list") };
        let listing = FileDirectory::parse_from_bytes(&bytes).unwrap();
        assert_eq!(listing.entries.len(), 2);
        // Directory enumeration order varies across platforms.
        let second = fs::read(dir.join(&listing.entries[1].name)).unwrap();

        tokio::time::timeout(Duration::from_secs(10), async {
            for number in [0, 1] {
                let event = loop {
                    assert!(matches!(
                        handle_read_jobs_tick(&mut reads, &tx, 7, true).await,
                        ReadTick::HashPending | ReadTick::Waiting
                    ));
                    if let Ok(event) = rx.try_recv() {
                        break event;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                };
                let Data::FileDigestFromCM { id: 43, file_num, conn_id: 7, .. } = event
                    else { panic!("expected the next file digest") };
                assert_eq!(file_num, number);
                assert!(reads[0].file_is_waiting());
                // SendConfirmForRead carries the downloader's explicit choice.
                let choice = ipc::FS::SendConfirmForRead {
                    id: 43, file_num, skip: number == 0, offset_blk: 0, conn_id: 7,
                };
                dispatch_fs(
                    &mut queue, CmFsEvent::Incoming(choice), &mut writes, &mut reads, &tx, None, 7,
                ).await;
                assert_eq!(reads[0].file_num(), 1);
                assert_eq!(reads[0].file_skipped(), number == 0);
                assert!(reads[0].job_error().is_none());
            }
        }).await.unwrap();

        for expected in [second.as_slice(), &[]] {
            assert!(matches!(handle_read_jobs_tick(&mut reads, &tx, 7, true).await, ReadTick::Sent(43)));
            let Ok(Data::FileBlockFromCM {
                id: 43, file_num: 1, conn_id: 7, data, compressed: false, pipelined: true,
            }) = rx.try_recv() else { panic!("expected only the second file's payload and EOF") };
            assert_eq!(data.as_ref(), expected);
        }
        let ReadTick::Finished(log) = handle_read_jobs_tick(&mut reads, &tx, 7, true).await
            else { panic!("missing completion log") };
        assert!(matches!(rx.try_recv(), Ok(Data::FileReadDone { id: 43, file_num: 2, conn_id: 7 })));
        let row: serde_json::Value = serde_json::from_str(&log).unwrap();
        assert_eq!(row["fileNum"], 2);
        assert_eq!(row["done"], true);
        assert_eq!(row["error"], "");
        assert!(reads.is_empty() && writes.is_empty() && rx.try_recv().is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_read_tick_reports_an_unverified_skip_even_after_the_next_file_succeeds() {
        use base::fs::{DataSource, JobType, TransferJob};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("idesk_cm_skip_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.zip"), b"abc").unwrap();
        fs::write(dir.join("b.zip"), b"def").unwrap();
        let mut reads = vec![TransferJob::new_read(
            3, JobType::Generic, String::new(), DataSource::FilePath(dir.clone()), 0, true, false, true,
        ).unwrap().track_upload()];
        let (tx, mut rx) = unbounded_channel();
        let mut sent_second = false;
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                assert!(!reads.is_empty(), "job removed without a terminal event");
                let tick = handle_read_jobs_tick(&mut reads, &tx, 7, true).await;
                match rx.try_recv() {
                    Ok(Data::FileDigestFromCM { id: 3, file_num, .. }) => {
                        use file_transfer_send_confirm_request::Union;
                        let response = FileTransferSendConfirmRequest {
                            id: 3, file_num,
                            union: Some(if file_num == 0 { Union::Skip(true) } else { Union::OffsetBlk(0) }),
                            ..Default::default()
                        };
                        assert!(reads[0].confirm_upload_response(&response).await);
                    }
                    Ok(Data::FileBlockFromCM { id: 3, file_num: 1, data, .. }) => {
                        sent_second |= !data.is_empty();
                    }
                    Ok(Data::FileReadError { id: 3, conn_id: 7, file_num: 0, err }) => {
                        assert!(sent_second && err.contains("rescan"));
                        let mut window = ReadWindow {
                            pipelined: true,
                            last_progress: Some(tokio::time::Instant::now()),
                            ..Default::default()
                        };
                        let log = window.on_tick(tick, &reads).expect("terminal error was throttled");
                        let row: serde_json::Value = serde_json::from_str(&log).unwrap();
                        assert_eq!(row["done"], false);
                        assert_eq!(row["fileNum"], 0);
                        assert!(reads.is_empty());
                        break;
                    }
                    Ok(_) => panic!("unexpected CM transfer event"),
                    Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
                }
            }
        }).await.unwrap();
        assert!(sent_second && rx.try_recv().is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_checks_the_advertised_upload_hash_before_publishing_and_accepts_legacy_files() {
        use hbb_common::sha2::{Digest, Sha256};

        let correct = Sha256::digest(b"abc").to_vec();
        for (content_sha256, valid) in [(correct, true), (Vec::new(), true), (vec![9; 32], false)] {
            let dest = std::env::temp_dir().join(format!("idesk_cm_hash_{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dest).unwrap();
            let (tx, mut rx) = unbounded_channel();
            let mut writes = Vec::new();
            let modified = 1_700_000_000;
            let done = ipc::FS::WriteDone { id: 1, file_num: 0 };
            write_batch([
                ipc::FS::NewWrite {
                    path: dest.to_string_lossy().into_owned(), id: 1, file_num: 0,
                    files: vec![("target.bin".into(), modified)], overwrite_detection: true,
                    total_size: 3, conn_id: 7,
                },
                ipc::FS::CheckDigest {
                    id: 1, file_num: 0, file_size: 3, last_modified: modified,
                    is_upload: true, is_resume: false, content_sha256: content_sha256.into(),
                },
                ipc::FS::WriteBlock {
                    id: 1, file_num: 0, data: b"abc".to_vec().into(), compressed: false,
                },
                done.clone(),
                done,
            ], &mut writes, &tx, None, 7).await;
            let Ok(Data::RawMessage(confirm)) = rx.try_recv() else {
                panic!("expected offset zero confirmation");
            };
            let confirm = Message::parse_from_bytes(&confirm).unwrap();
            assert!(matches!(confirm.file_action().send_confirm().union,
                Some(file_transfer_send_confirm_request::Union::OffsetBlk(0))));
            let Ok(Data::WriteJobFinished { conn_id: 7, id: 1, reply: Some(bytes) }) = rx.try_recv() else {
                panic!("missing terminal write result");
            };
            let reply = Message::parse_from_bytes(&bytes).unwrap();
            let target = dest.join("target.bin");
            if valid {
                assert!(reply.file_response().has_done());
                assert_eq!(fs::read(target).unwrap().as_slice(), b"abc");
            } else {
                assert!(reply.file_response().error().error.contains("rescan"));
                assert!(!target.exists());
            }
            assert!(writes.is_empty());
            assert!(rx.try_recv().is_err());
            fs::remove_dir_all(dest).unwrap();
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_defers_the_next_digest_and_discards_queued_writes_on_failure() {
        use hbb_common::sha2::{Digest, Sha256};

        for valid in [true, false] {
            let dest = std::env::temp_dir().join(format!("idesk_cm_order_{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dest).unwrap();
            let (tx, mut rx) = unbounded_channel();
            let mut writes = Vec::new();
            let mut queue = base::fs::FinishQueue::default();
            let modified = 1_700_000_000;
            let digest = |file_num, bytes: &[u8]| ipc::FS::CheckDigest {
                id: 41, file_num, file_size: 3, last_modified: modified, is_upload: true,
                is_resume: false, content_sha256: Sha256::digest(bytes).to_vec().into(),
            };
            let block = |file_num, bytes: &[u8]| ipc::FS::WriteBlock {
                id: 41, file_num, data: bytes.to_vec().into(), compressed: false,
            };
            let confirm = FileTransferSendConfirmRequest {
                id: 41, file_num: 1,
                union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(0)),
                ..Default::default()
            };
            let done = ipc::FS::WriteDone { id: 41, file_num: 1 };
            for msg in [
                ipc::FS::NewWrite {
                    path: dest.to_string_lossy().into_owned(), id: 41, file_num: 0,
                    files: vec![("a".into(), modified), ("b".into(), modified)],
                    overwrite_detection: true, total_size: 6, conn_id: 7,
                },
                digest(0, if valid { b"abc" } else { b"bad" }),
                block(0, b"abc"),
                digest(1, b"def"),
                ipc::FS::SendConfirm(confirm.write_to_bytes().unwrap()),
                block(1, b"def"),
                done.clone(),
                done,
            ] {
                dispatch_fs(
                    &mut queue, CmFsEvent::Incoming(msg), &mut writes, &mut Vec::new(), &tx, None, 7,
                ).await;
            }
            assert!(queue.is_pending(41));
            assert_eq!(writes.len(), 1);
            let Ok(Data::RawMessage(bytes)) = rx.try_recv() else { panic!("first digest") };
            assert_eq!(Message::parse_from_bytes(&bytes).unwrap().file_action().send_confirm().file_num, 0);
            assert!(rx.try_recv().is_err());

            drain_finishes(&mut queue, &mut writes, &tx, None, 7).await;
            if valid {
                let Ok(Data::RawMessage(bytes)) = rx.try_recv() else { panic!("second digest") };
                assert_eq!(Message::parse_from_bytes(&bytes).unwrap().file_action().send_confirm().file_num, 1);
            }
            let Ok(Data::WriteJobFinished { conn_id: 7, id: 41, reply: Some(bytes) }) = rx.try_recv() else {
                panic!("expected exactly one terminal result");
            };
            let reply = Message::parse_from_bytes(&bytes).unwrap();
            if valid {
                assert!(reply.file_response().has_done());
                assert_eq!(fs::read(dest.join("a")).unwrap().as_slice(), b"abc");
                assert_eq!(fs::read(dest.join("b")).unwrap().as_slice(), b"def");
            } else {
                assert_eq!(reply.file_response().error().file_num, 0);
                assert!(reply.file_response().error().error.contains("rescan"));
                assert!(!dest.join("a").exists() && !dest.join("b").exists());
            }
            assert!(!queue.is_pending(41));
            assert!(writes.is_empty() && rx.try_recv().is_err());
            queue.shutdown().await;
            fs::remove_dir_all(dest).unwrap();
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test(flavor = "current_thread")]
    async fn cm_keeps_the_id_until_cancellation_and_preserves_only_interrupted_partials() {
        for terminal in [
            Some(ipc::FS::CancelWrite { id: 42 }),
            Some(ipc::FS::WriteError { id: 42, file_num: 0, err: "source failed".into() }),
            None,
        ] {
            let dest = std::env::temp_dir().join(format!("idesk_cm_stop_{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dest).unwrap();
            let (tx, mut rx) = unbounded_channel();
            let mut writes = Vec::new();
            let mut queue = base::fs::FinishQueue::default();
            let start = ipc::FS::NewWrite {
                path: dest.to_string_lossy().into_owned(), id: 42, file_num: 0,
                files: vec![("file".into(), 1_700_000_000)], overwrite_detection: false,
                total_size: 3, conn_id: 7,
            };
            // The single-thread runtime cannot start the finish worker until we yield.
            for msg in [
                start.clone(),
                ipc::FS::WriteBlock {
                    id: 42, file_num: 0, data: b"abc".to_vec().into(), compressed: false,
                },
                ipc::FS::WriteDone { id: 42, file_num: 0 },
                start.clone(),
            ] {
                dispatch_fs(
                    &mut queue, CmFsEvent::Incoming(msg), &mut writes, &mut Vec::new(), &tx, None, 7,
                ).await;
            }
            let Ok(Data::RawMessage(duplicate)) = rx.try_recv() else { panic!("duplicate ID") };
            let duplicate = Message::parse_from_bytes(&duplicate).unwrap();
            assert_eq!(duplicate.file_response().error().error, "Duplicate transfer ID");
            assert!(queue.is_pending(42) && writes.len() == 1 && rx.try_recv().is_err());
            let interrupted = terminal.is_none();
            if let Some(msg) = terminal {
                let cancelled = matches!(msg, ipc::FS::CancelWrite { .. });
                dispatch_fs(
                    &mut queue, CmFsEvent::Incoming(msg), &mut writes, &mut Vec::new(), &tx, None, 7,
                ).await;
                assert!(queue.is_pending(42) && writes.len() == 1 && rx.try_recv().is_err());
                drain_finishes(&mut queue, &mut writes, &tx, None, 7).await;
                assert!(writes.is_empty() && !queue.is_pending(42));
                let Ok(Data::WriteJobFinished { id: 42, conn_id: 7, reply }) = rx.try_recv() else {
                    panic!("missing terminal result");
                };
                if cancelled {
                    assert!(reply.is_none());
                } else {
                    let error = Message::parse_from_bytes(&reply.unwrap()).unwrap();
                    assert_eq!(error.file_response().error().error, "source failed");
                }
                // The old Done must not affect a new transfer with the same ID.
                dispatch_fs(
                    &mut queue, CmFsEvent::Incoming(start), &mut writes, &mut Vec::new(), &tx, None, 7,
                ).await;
                assert_eq!(writes.len(), 1);
            }
            queue.shutdown().await;
            drop(writes);
            assert!(!queue.is_pending(42) && rx.try_recv().is_err());
            assert!(!dest.join("file").exists());
            assert_eq!(dest.join("file.download").exists(), interrupted);
            assert_eq!(dest.join("file.digest").exists(), interrupted);
            fs::remove_dir_all(dest).unwrap();
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_upload_returns_the_matched_digest_and_honors_its_resume_confirmation() {
        use hbb_common::sha2::{Digest, Sha256};
        let dest = std::env::temp_dir().join(format!("idesk_cm_resume_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dest).unwrap();
        let hash = Sha256::digest(b"abcdef").to_vec();
        let modified = 1_700_000_000;
        let start = |id| ipc::FS::NewWrite {
            path: dest.to_string_lossy().into_owned(), id, file_num: 0,
            files: vec![("target.bin".into(), modified)], overwrite_detection: true,
            total_size: 6, conn_id: 9,
        };
        let digest = |id, is_resume| ipc::FS::CheckDigest {
            id, file_num: 0, file_size: 6, last_modified: modified, is_upload: true,
            is_resume, content_sha256: hash.clone().into(),
        };
        let block = |id, data: &[u8]| ipc::FS::WriteBlock {
            id, file_num: 0, data: data.to_vec().into(), compressed: false,
        };
        let (tx, mut rx) = unbounded_channel();
        let mut writes = Vec::new();
        write_batch([start(1), digest(1, false), block(1, b"abc")], &mut writes, &tx, None, 9).await;
        assert!(matches!(rx.try_recv(), Ok(Data::RawMessage(_))));
        writes.clear(); // Disconnection retains the ordinary partial file.
        write_batch([start(2), digest(2, true)], &mut writes, &tx, None, 9).await;
        let Ok(Data::RawMessage(offer)) = rx.try_recv() else {
            panic!("expected a resume offer");
        };
        let msg = Message::parse_from_bytes(&offer).unwrap();
        let offer = msg.file_response().digest();
        assert!(offer.is_upload && offer.is_identical);
        assert_eq!(offer.content_sha256.as_ref(), hash.as_slice());
        assert_eq!((offer.id, offer.file_num, offer.transferred_size), (2, 0, 3));
        let confirm = FileTransferSendConfirmRequest {
            id: offer.id, file_num: offer.file_num,
            union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(3)),
            ..Default::default()
        };
        write_batch([
            ipc::FS::SendConfirm(confirm.write_to_bytes().unwrap()),
            block(2, b"def"),
            ipc::FS::WriteDone { id: 2, file_num: 0 },
        ], &mut writes, &tx, None, 9).await;
        let Ok(Data::WriteJobFinished { id: 2, conn_id: 9, reply: Some(bytes) }) = rx.try_recv() else {
            panic!("expected resume completion");
        };
        assert!(Message::parse_from_bytes(&bytes).unwrap().file_response().has_done());
        assert_eq!(fs::read(dest.join("target.bin")).unwrap().as_slice(), b"abcdef");
        assert!(rx.try_recv().is_err());
        fs::remove_dir_all(dest).unwrap();
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_failed_read_confirmation_retires_the_job_and_reports_the_original_file_once() {
        for (number, expected) in [(0, 0), (1, -1)] {
            let mut job = base::fs::TransferJob::default();
            job.id = 7;
            job.set_files(vec![FileEntry { name: "a.bin".into(), ..Default::default() }]).unwrap();
            job.file_num = number;
            job.set_file_is_waiting(true);
            let mut reads = vec![job];
            let (tx, mut rx) = unbounded_channel();
            let (tx_log, mut logs) = unbounded_channel();
            let mut queue = cm_finish_queue();
            for skip in [false, true] {
                let msg = ipc::FS::SendConfirmForRead {
                    id: 7, file_num: number, skip, offset_blk: 1, conn_id: 9,
                };
                dispatch_fs(
                    &mut queue, CmFsEvent::Incoming(msg), &mut Vec::new(), &mut reads,
                    &tx, Some(&tx_log), 9,
                ).await;
                assert!(reads.is_empty());
            }
            let Ok(Data::FileReadError { id: 7, file_num, err, conn_id: 9 }) = rx.try_recv() else {
                panic!("missing failed read confirmation");
            };
            assert_eq!(file_num, expected);
            assert!(err.contains("rescan"));
            let row: serde_json::Value = serde_json::from_str(&logs.try_recv().unwrap()).unwrap();
            assert_eq!(row["fileNum"], expected);
            assert_eq!(row["error"], err.as_str());
            assert_eq!(row["done"], false);
            assert!(rx.try_recv().is_err() && logs.try_recv().is_err());
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn a_failed_resume_cannot_be_confirmed_again_before_cleanup() {
        use file_transfer_send_confirm_request::Union;
        let mut job = base::fs::TransferJob::default();
        job.set_file_is_waiting(true);
        for choice in [Union::OffsetBlk(1), Union::Skip(true), Union::OffsetBlk(0)] {
            let req = FileTransferSendConfirmRequest {
                union: Some(choice), ..Default::default()
            };
            assert!(!job.confirm(&req).await);
            assert_eq!(job.file_num(), 0);
            assert!(!job.file_confirmed() && !job.file_skipped());
        }
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_read_confirmation_only_applies_to_the_requested_file() {
        let mut job = base::fs::TransferJob::default();
        job.id = 7;
        job.file_num = 1;
        job.set_file_is_waiting(true);
        let mut reads = vec![job];
        let mut writes = Vec::new();
        let (tx, _rx) = unbounded_channel();
        for (file_num, skip, offset_blk) in [(0, true, 0), (0, false, 4), (2, false, 0), (1, false, 0)] {
            let msg = ipc::FS::SendConfirmForRead {
                id: 7, file_num, skip, offset_blk, conn_id: 0,
            };
            handle_fs(msg, &mut writes, &mut reads, &tx, None, 0).await;
            assert_eq!(reads[0].file_num(), 1);
            assert!(!reads[0].file_skipped());
            assert!(reads[0].job_error().is_none());
            assert_eq!(reads[0].file_confirmed(), file_num == 1);
        }
    }

    #[test]
    #[cfg(not(any(target_os = "ios")))]
    fn read_all_files_success() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let (tx, mut rx) = unbounded_channel();
            let dir = std::env::temp_dir().join("idesk_read_all_test");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("test.txt"), b"hello").unwrap();

            let path_str = dir.to_string_lossy().to_string();
            super::read_all_files(path_str.clone(), false, 1, 2, &tx).await;

            match rx.recv().await.unwrap() {
                Data::AllFilesResult { result, .. } => {
                    let bytes = result.unwrap();
                    let fd = FileDirectory::parse_from_bytes(&bytes).unwrap();
                    assert!(!fd.entries.is_empty());
                }
                _ => panic!("unexpected data"),
            }
            let _ = fs::remove_dir_all(&dir);
        });
    }

    #[test]
    #[cfg(not(any(target_os = "ios")))]
    fn read_dir_reports_success_and_error() {
        let rt = Runtime::new().unwrap();
        rt.block_on(async {
            let (tx, mut rx) = unbounded_channel();
            let dir = std::env::temp_dir().join("idesk_read_dir_test");
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();

            super::read_dir(&dir.to_string_lossy(), false, &tx).await;

            match rx.recv().await.unwrap() {
                Data::RawMessage(bytes) => {
                    let mut msg = Message::new();
                    msg.merge_from_bytes(&bytes).unwrap();
                    assert!(msg
                        .file_response()
                        .dir()
                        .path
                        .contains("idesk_read_dir_test"));
                }
                _ => panic!("unexpected data"),
            }
            let _ = fs::remove_dir_all(&dir);

            super::read_dir(&dir.to_string_lossy(), false, &tx).await;

            match rx.recv().await.unwrap() {
                Data::RawMessage(bytes) => {
                    let mut msg = Message::new();
                    msg.merge_from_bytes(&bytes).unwrap();
                    assert_eq!(msg.file_response().error().id, 0);
                    assert!(!msg.file_response().error().error.is_empty());
                }
                _ => panic!("unexpected data"),
            }
        });
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn cm_write_errors_use_the_same_index_in_the_reply_and_log() {
        let digest = |file_num| ipc::FS::CheckDigest {
            id: 1, file_num, file_size: 2, last_modified: 0, is_upload: true,
            is_resume: false, content_sha256: vec![0].into(),
        };
        for (failure, expected) in [
            (ipc::FS::WriteError { id: 1, file_num: 2, err: "read failed".into() }, -1),
            (digest(0), -1),
            (digest(1), 1),
        ] {
            let (tx, mut rx) = unbounded_channel();
            let (tx_log, mut rx_log) = unbounded_channel();
            let mut writes = Vec::new();
            let start = ipc::FS::NewWrite {
                path: std::env::temp_dir()
                    .join(uuid::Uuid::new_v4().to_string())
                    .to_string_lossy()
                    .into_owned(),
                id: 1, file_num: 1, files: vec![("a".into(), 0), ("b".into(), 0)],
                overwrite_detection: true, total_size: 4, conn_id: 7,
            };
            let done = ipc::FS::WriteDone { id: 1, file_num: 2 };
            write_batch([start, digest(2), failure, done], &mut writes, &tx, Some(&tx_log), 7).await;
            let Ok(Data::WriteJobFinished { id: 1, conn_id: 7, reply: Some(bytes) }) = rx.try_recv() else {
                panic!("expected a terminal write error");
            };
            let reply = Message::parse_from_bytes(&bytes).unwrap();
            let error = reply.file_response().error();
            assert_eq!((error.id, error.file_num), (1, expected));
            assert!(!error.error.is_empty());
            let log: serde_json::Value = serde_json::from_str(&rx_log.try_recv().unwrap()).unwrap();
            assert_eq!(log["fileNum"], expected);
            assert_eq!(log["error"], error.error.as_str());
            assert_eq!(log["done"], false);
            assert!(writes.is_empty() && rx.try_recv().is_err() && rx_log.try_recv().is_err());
        }
    }

    // A directory sits where the uploaded file has to go, so it cannot be put in place.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn upload_ends_with_an_error_when_its_file_cannot_be_saved() {
        check_upload_error(0, false).await;
        check_upload_error(0, true).await;
        check_upload_error(1, true).await;
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    async fn check_upload_error(failed_file: i32, next_file: bool) {
        let dest = std::env::temp_dir().join(format!("idesk_cm_upload_{}", uuid::Uuid::new_v4()));
        let blocked = if failed_file == 0 { "a" } else { "b" };
        fs::create_dir_all(dest.join(blocked).join("keep")).unwrap();
        let (tx, mut rx) = unbounded_channel();
        let (tx_log, mut rx_log) = unbounded_channel();
        let mut write_jobs = Vec::new();
        let mut messages = vec![
            ipc::FS::NewWrite {
                path: dest.to_string_lossy().into_owned(),
                id: 1,
                file_num: 0,
                files: vec![("a".to_owned(), 0), ("b".to_owned(), 0)],
                overwrite_detection: false,
                total_size: 1,
                conn_id: 0,
            },
            ipc::FS::WriteBlock {
                id: 1,
                file_num: 0,
                data: b"a".to_vec().into(),
                compressed: false,
            },
        ];
        if next_file {
            messages.push(ipc::FS::WriteBlock {
                id: 1,
                file_num: 1,
                data: b"b".to_vec().into(),
                compressed: false,
            });
        }
        messages.push(ipc::FS::WriteDone { id: 1, file_num: next_file as i32 });
        write_batch(messages, &mut write_jobs, &tx, Some(&tx_log), 0).await;
        if failed_file == 1 {
            assert_eq!(fs::read(dest.join("a")).unwrap().as_slice(), b"a");
        }
        let _ = fs::remove_dir_all(&dest);

        let Ok(Data::WriteJobFinished { conn_id: 0, id: 1, reply: Some(bytes) }) = rx.try_recv() else {
            panic!("no reply");
        };
        let reply = Message::parse_from_bytes(&bytes).unwrap();
        let response = reply.file_response();
        assert!(!response.has_done());
        assert_eq!(response.error().file_num, failed_file);
        assert!(response.error().error.starts_with("Failed to save "));
        let log: serde_json::Value = serde_json::from_str(&rx_log.try_recv().unwrap()).unwrap();
        assert_eq!(log["fileNum"], failed_file);
        assert_eq!(log["done"], false);
        assert!(log["error"]
            .as_str()
            .unwrap()
            .starts_with("Failed to save "));
        // A later Done or success entry would replace the error on both sides.
        assert!(rx.try_recv().is_err());
        assert!(rx_log.try_recv().is_err());
    }

    // After the listing, a file of job 1 is replaced by a directory (it fails to read on unix and
    // to open on Windows) and the first file of job 2 is removed, so it fails to open.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    #[tokio::test]
    async fn failed_read_job_gets_a_final_log() {
        use base::fs::{DataSource, JobType, TransferJob};

        let root = std::env::temp_dir().join(format!("idesk_cm_read_error_{}", uuid::Uuid::new_v4()));
        let mut jobs = Vec::new();
        for (id, dir) in [(1, "one"), (2, "two"), (3, "three")] {
            fs::create_dir_all(root.join(dir)).unwrap();
            for name in ["a", "b", "c"] {
                fs::write(root.join(dir).join(name), name).unwrap();
            }
            let source = DataSource::FilePath(root.join(dir));
            jobs.push(
                TransferJob::new_read(
                    id,
                    JobType::Generic,
                    String::new(),
                    source,
                    0,
                    true,
                    false,
                    false,
                )
                .unwrap(),
            );
        }
        let unreadable = root.join("one").join(&jobs[0].files()[1].name);
        fs::remove_file(&unreadable).unwrap();
        fs::create_dir(&unreadable).unwrap();
        fs::remove_file(root.join("two").join(&jobs[1].files()[0].name)).unwrap();

        let (tx, mut rx) = unbounded_channel();
        let mut logged = Vec::new();
        for _ in 0..50 {
            if let ReadTick::Finished(log) = handle_read_jobs_tick(&mut jobs, &tx, 0, false).await {
                let log: serde_json::Value = serde_json::from_str(&log).unwrap();
                let error = log["error"].as_str().unwrap_or_default();
                // As the host's transfer list (cm_file_model.dart) shows the entry.
                let state = if log["done"] == true {
                    "done"
                } else if log["cancel"] == false && !error.is_empty() {
                    "failed"
                } else {
                    "unfinished"
                };
                logged.push((log["id"].as_i64().unwrap(), state));
            }
        }
        let _ = fs::remove_dir_all(&root);
        assert!(jobs.is_empty());
        assert_eq!(logged, [(1, "failed"), (2, "failed"), (3, "done")]);
        let mut results = Vec::new();
        while let Ok(event) = rx.try_recv() {
            match event {
                Data::FileReadError { id, file_num, .. } => results.push((id, file_num, false)),
                Data::FileReadDone { id, file_num, .. } => results.push((id, file_num, true)),
                _ => {}
            }
        }
        assert_eq!(results, [(1, 1, false), (2, 0, false), (3, 3, true)]);
    }
}
