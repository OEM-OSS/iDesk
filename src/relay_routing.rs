//! Server-scoped relay discovery and ephemeral measurements. No tokens, local
//! configuration writes or account state are needed for this public endpoint.
use hbb_common::{
    config::{use_ws, Config, RELAY_PORT, RENDEZVOUS_PORT},
    futures::{stream, StreamExt},
    rand, tokio,
    websocket::check_ws_relay,
};
use reqwest::{header, Client, StatusCode};
use serde::Deserialize;
use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
    sync::{atomic::{AtomicBool, Ordering}, Mutex, Once},
    time::{Duration, Instant},
};
use uuid::Uuid;

const LIMIT: usize = 16;
const TTL: Duration = Duration::from_secs(300);
const DEBOUNCE: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

static START: Once = Once::new();
static FOREGROUND: AtomicBool = AtomicBool::new(!cfg!(target_os = "android"));
static CACHE: Mutex<Option<Snapshot>> = Mutex::new(None);
lazy_static::lazy_static! {
    static ref CHANGED: tokio::sync::Notify = tokio::sync::Notify::new();
}
#[cfg(target_os = "android")]
lazy_static::lazy_static! {
    static ref DISCOVERY_GATE: tokio::sync::Mutex<Option<(Scope, Instant)>> = tokio::sync::Mutex::new(None);
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    epoch: u64,
    api: String,
    server: String,
    ws: bool,
}

fn current() -> Option<Scope> {
    if !Config::get_option("relay-server").is_empty() {
        return None;
    }
    let epoch = Config::server_epoch();
    let api = crate::common::get_api_server(
        Config::get_option("api-server"),
        Config::get_option("custom-rendezvous-server"),
    );
    let url = url::Url::parse(&api).ok()?;
    if url.scheme() != "https" || !url.has_host() || !url.username().is_empty()
        || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
    {
        return None;
    }
    let server = Config::get_rendezvous_server();
    let ws = use_ws();
    if epoch != Config::server_epoch() {
        return None;
    }
    Some(Scope { epoch, api, server, ws })
}

#[derive(Clone, Debug, Deserialize)]
struct Candidate {
    uid: String,
    host: String,
    port: u16,
    native_enabled: bool,
    native_ws_enabled: bool,
}

impl Candidate {
    fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host.to_ascii_lowercase(), self.port)
        }
    }

    fn valid(&self) -> bool {
        let Ok(uuid) = Uuid::parse_str(&self.uid) else { return false };
        !uuid.is_nil() && uuid.to_string() == self.uid && self.port != 0 && Self::valid_host(&self.host)
    }

    fn valid_host(host: &str) -> bool {
        if host.len() > 253 {
            return false;
        }
        if let Ok(ip) = host.parse() {
            return permitted(ip);
        }
        let host = host.to_ascii_lowercase();
        host.split('.').all(|s| !s.is_empty() && s.len() <= 63
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
            && host.bytes().any(|b| b.is_ascii_alphabetic())
            && host != "localhost" && !host.ends_with(".localhost")
            && host != "local" && !host.ends_with(".local")
    }

    fn target(&self, ws: bool) -> Option<(String, u16)> {
        if !ws {
            return Some((self.host.clone(), self.port));
        }
        // Same WS domain, TLS and port override rules as the real dialer.
        let url = url::Url::parse(&check_ws_relay(&self.endpoint())).ok()?;
        if !matches!(url.scheme(), "ws" | "wss") || url.path() == "/ws/id" {
            return None;
        }
        let host = url.host_str()?.trim_matches(&['[', ']'][..]).to_owned();
        Some((host, url.port_or_known_default()?))
    }
}

fn permitted(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => !v4.is_link_local() && !v4.is_broadcast() && v4.octets()[0] != 0,
        IpAddr::V6(v6) => v6.to_ipv4().is_none() && v6.segments()[0] & 0xffc0 != 0xfe80,
    }
}

#[derive(Clone, Deserialize)]
struct Pool {
    pool_version: u64,
    nodes: Vec<Candidate>,
}

impl Pool {
    fn filter(mut self, ws: bool) -> Option<Self> {
        if self.nodes.len() > LIMIT || (self.pool_version == 0 && !self.nodes.is_empty()) {
            return None;
        }
        let mut ids = HashSet::new();
        let mut endpoints = HashSet::new();
        self.nodes.retain(|row| {
            row.native_enabled && (!ws || row.native_ws_enabled) && row.valid()
                && ids.insert(row.uid.clone()) && endpoints.insert(row.endpoint())
        });
        Some(self)
    }
}

#[derive(Clone)]
struct Sample {
    uid: String,
    at: Instant,
    rtt: u32,
}

#[derive(Clone)]
struct Snapshot {
    scope: Scope,
    pool: Pool,
    etag: Option<String>,
    at: Instant,
    samples: Vec<Sample>,
}

fn same_server(server: &str) -> bool {
    Config::get_rendezvous_server()
        .eq_ignore_ascii_case(&crate::check_port(server, RENDEZVOUS_PORT))
}

fn cached(server: &str) -> Option<Snapshot> {
    let scope = current()?;
    if !scope.server.eq_ignore_ascii_case(&crate::check_port(server, RENDEZVOUS_PORT)) {
        return None;
    }
    let mut snapshot = CACHE.lock().unwrap().as_ref()
        .filter(|s| s.scope == scope && s.at.elapsed() < TTL).cloned()?;
    if !can_probe() {
        snapshot.samples.clear();
    }
    Some(snapshot)
}

pub(crate) fn approved(server: &str, address: &str, uid: Option<&str>) -> bool {
    let endpoint = crate::check_port(address, RELAY_PORT);
    cached(server).map_or(false, |s| s.pool.nodes.iter().any(|n| {
        n.endpoint().eq_ignore_ascii_case(&endpoint) && uid.map_or(true, |id| id == n.uid)
    }))
}

pub(crate) fn manual(server: &str) -> String {
    if same_server(server) {
        Config::get_option("relay-server")
    } else {
        String::new()
    }
}

fn encode(snapshot: Option<&Snapshot>, manual: &str, excluded: &[String], now: Instant) -> Vec<u8> {
    if !manual.is_empty() {
        if manual.len() > 300 || !excluded.is_empty() {
            return Vec::new();
        }
        return serde_json::to_vec(&serde_json::json!({
            "schema": 1, "manual": crate::check_port(manual, RELAY_PORT),
        })).unwrap_or_default();
    }
    let Some(state) = snapshot else { return Vec::new() };
    if state.pool.nodes.is_empty() || excluded.len() > 2 || now.saturating_duration_since(state.at) >= TTL {
        return Vec::new();
    }
    let samples: Vec<_> = state.samples.iter().filter_map(|sample| {
        let age = now.saturating_duration_since(sample.at);
        (age < TTL).then_some((&sample.uid, sample.rtt, sample.rtt > 0, age.as_millis() as u32))
    }).take(LIMIT).collect();
    let mut body = serde_json::json!({
        "schema": 1, "pool_version": state.pool.pool_version, "samples": samples,
    });
    if !excluded.is_empty() {
        // A fresh allocation must be an endpoint we can verify locally.
        body["excluded_relays"] = serde_json::json!(excluded);
        body["candidates"] = serde_json::json!(state.pool.nodes.iter().map(|n| &n.uid).collect::<Vec<_>>());
    }
    let data = serde_json::to_vec(&body).unwrap_or_default();
    if data.len() <= 3072 { data } else { Vec::new() }
}

pub(crate) fn hints(server: &str, excluded: &[String]) -> Vec<u8> {
    encode(cached(server).as_ref(), &manual(server), excluded, Instant::now())
}

/// A cold controller advertises support even if discovery is still in flight.
/// It can use the confirmed UID for retry only once the same API vouches for it.
pub(crate) fn punch_hints(server: &str) -> Vec<u8> {
    let data = hints(server, &[]);
    if data.is_empty() && same_server(server) && current().is_some() {
        return br#"{"schema":1}"#.to_vec();
    }
    data
}

async fn discovery(scope: &Scope, old: Option<&Snapshot>) -> Option<(Pool, Option<String>)> {
    let mut builder = Client::builder().https_only(true).no_proxy()
        .redirect(reqwest::redirect::Policy::none()).use_rustls_tls()
        .timeout(Duration::from_secs(4));
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        builder = builder.use_preconfigured_tls(hbb_common::verifier::client_config(false).ok()?);
    }
    if let Some(conf) = Config::get_socks() {
        let address = if conf.proxy.contains("://") {
            conf.proxy
        } else {
            format!("socks5h://{}", conf.proxy)
        };
        let mut proxy = reqwest::Proxy::https(address).ok()?;
        if !conf.username.is_empty() && !conf.password.is_empty() {
            proxy = proxy.basic_auth(&conf.username, &conf.password);
        }
        builder = builder.proxy(proxy);
    } else if Config::is_proxy() {
        return None;
    }
    let client = builder.build().ok()?;
    let mut request = client.get(format!("{}/api/relay-candidates", scope.api))
        .header(header::ACCEPT, "application/json");
    if let Some(tag) = old.and_then(|s| s.etag.as_deref()) {
        request = request.header(header::IF_NONE_MATCH, tag);
    }
    let mut response = request.send().await.ok()?;
    let etag = response.headers().get(header::ETAG).and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= 128).map(str::to_owned);
    if response.status() == StatusCode::NOT_MODIFIED {
        let previous = old?;
        if previous.etag.is_none() || (etag.is_some() && etag != previous.etag) {
            return None;
        }
        return Some((previous.pool.clone(), previous.etag.clone()));
    }
    if response.status() != StatusCode::OK {
        return None;
    }
    let mut data = Vec::new();
    while let Some(bytes) = response.chunk().await.ok()? {
        if data.len() + bytes.len() > 96 * 1024 {
            return None;
        }
        data.extend_from_slice(&bytes);
    }
    let pool: Pool = serde_json::from_slice(&data).ok()?;
    Some((pool.filter(scope.ws)?, etag))
}

// An unsolicited request can only trigger discovery against our configured HTTPS
// API. Never resolve, probe or send the requested endpoint to discover membership.
#[cfg(any(target_os = "android", test))]
fn request_target_valid(address: &str) -> bool {
    if address.is_empty() || address.len() > 261 {
        return false;
    }
    let endpoint = crate::check_port(address, RELAY_PORT);
    if let Ok(socket) = endpoint.parse::<SocketAddr>() {
        return socket.port() != 0 && permitted(socket.ip());
    }
    let Some((host, port)) = endpoint.rsplit_once(':') else { return false };
    port.parse::<u16>().map_or(false, |p| p != 0) && Candidate::valid_host(host)
}

#[cfg(target_os = "android")]
pub(crate) async fn refresh_missing(server: &str, epoch: u64, address: &str) {
    let Some(scope) = current() else { return };
    if scope.epoch != epoch
        || !scope.server.eq_ignore_ascii_case(&crate::check_port(server, RENDEZVOUS_PORT))
        || !request_target_valid(address)
    {
        return;
    }
    fill_missing(
        &DISCOVERY_GATE, &CACHE, &scope, || current().as_ref() == Some(&scope),
        discovery(&scope, None),
    ).await;
}

#[cfg(any(target_os = "android", test))]
async fn fill_missing(
    gate: &tokio::sync::Mutex<Option<(Scope, Instant)>>,
    cache: &Mutex<Option<Snapshot>>,
    scope: &Scope,
    is_current: impl Fn() -> bool,
    fetch: impl std::future::Future<Output = Option<(Pool, Option<String>)>>,
) {
    const COOLDOWN: Duration = Duration::from_secs(30);
    let fresh = || cache.lock().unwrap().as_ref()
        .is_some_and(|s| &s.scope == scope && s.at.elapsed() < TTL);
    if fresh() {
        return;
    }
    // A waiter sees the leader's published membership, including an empty pool.
    // Record the attempt before I/O so cancellation and failed GETs also back off.
    let mut last = gate.lock().await;
    if !is_current() || fresh()
        || last.as_ref().is_some_and(|(s, at)| s == scope && at.elapsed() < COOLDOWN)
    {
        return;
    }
    *last = Some((scope.clone(), Instant::now()));
    let Some((pool, etag)) = fetch.await else { return };
    if is_current() {
        *cache.lock().unwrap() = Some(Snapshot {
            scope: scope.clone(), pool, etag, at: Instant::now(), samples: Vec::new(),
        });
    }
}

// Resolve once, reject mixed safe/unsafe answers, then connect to those exact
// socket addresses. No relay packet is sent and no pending pair is created.
fn probing_allowed(foreground: bool, proxy: bool) -> bool {
    foreground && !proxy
}

fn can_probe() -> bool {
    probing_allowed(FOREGROUND.load(Ordering::Acquire), Config::is_proxy())
}

async fn measure(node: Candidate, ws: bool) -> Sample {
    let rtt = tokio::time::timeout(PROBE_TIMEOUT, async {
        if !can_probe() {
            return None;
        }
        let target = node.target(ws)?;
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((target.0.as_str(), target.1))
            .await.ok()?.take(17).collect();
        if addresses.is_empty() || addresses.len() > 16 || addresses.iter().any(|a| !permitted(a.ip())) {
            return None;
        }
        if !can_probe() {
            return None;
        }
        let start = Instant::now();
        let socket = tokio::net::TcpStream::connect(addresses.as_slice()).await.ok()?;
        drop(socket);
        Some(start.elapsed().as_millis().clamp(1, 1500) as u32)
    }).await.ok().flatten().unwrap_or(0);
    Sample { uid: node.uid, at: Instant::now(), rtt }
}

async fn refresh(scope: &Scope) -> Option<bool> {
    // Serialize metadata only. Background callers must never wait for RTTs.
    #[cfg(target_os = "android")]
    let gate = {
        let guard = DISCOVERY_GATE.lock().await;
        if !FOREGROUND.load(Ordering::Acquire) || current().as_ref() != Some(scope) {
            return None;
        }
        guard
    };
    let old = CACHE.lock().unwrap().clone();
    let old = old.as_ref().filter(|s| &s.scope == scope);
    let (pool, etag) = discovery(scope, old).await?;
    if current().as_ref() != Some(scope) {
        return None;
    }
    let now = Instant::now();
    let samples = old.filter(|s| can_probe() && s.pool.pool_version == pool.pool_version)
        .map(|s| s.samples.iter().filter(|sample| {
            sample.at.elapsed() < TTL && pool.nodes.iter().any(|row| row.uid == sample.uid)
        }).cloned().collect()).unwrap_or_default();
    let mut probes = stream::iter(pool.nodes.clone()).map(|node| measure(node, scope.ws))
        .buffer_unordered(4);
    let empty = pool.nodes.is_empty();
    *CACHE.lock().unwrap() = Some(Snapshot {
        scope: scope.clone(), pool, etag, at: now, samples,
    });
    #[cfg(target_os = "android")]
    drop(gate);
    while can_probe() {
        let Some(sample) = probes.next().await else { break };
        if !can_probe() || current().as_ref() != Some(scope) {
            return None;
        }
        let mut cache = CACHE.lock().unwrap();
        let state = cache.as_mut()?;
        if state.at != now {
            return None;
        }
        state.samples.retain(|s| s.uid != sample.uid);
        state.samples.push(sample);
    }
    Some(!empty)
}

fn network() -> Vec<IpAddr> {
    let mut addresses: Vec<IpAddr> = Vec::new();
    #[cfg(not(target_os = "ios"))]
    for interface in default_net::get_interfaces() {
        addresses.extend(interface.ipv4.into_iter().map(|v| IpAddr::V4(v.addr)));
        addresses.extend(interface.ipv6.into_iter().map(|v| IpAddr::V6(v.addr)));
    }
    addresses.retain(|ip| permitted(*ip));
    addresses.sort_unstable();
    addresses.dedup();
    addresses
}

async fn background() {
    let mut previous = None;
    let mut last_network = Vec::new();
    let mut was_proxy = false;
    let mut due = Instant::now();
    let mut backoff = 15;
    loop {
        if !FOREGROUND.load(Ordering::Acquire) {
            CHANGED.notified().await;
            continue;
        }
        let scope = current();
        let now = Instant::now();
        let proxy = Config::is_proxy();
        let addresses = if scope.is_some() && !proxy { network() } else { Vec::new() };
        if scope != previous || addresses != last_network || proxy != was_proxy {
            // Network measurements change with the uplink. Membership is still
            // authorized by the same service until its TTL expires.
            if scope != previous {
                // The first foreground transition may follow an unattended GET.
                let mut cache = CACHE.lock().unwrap();
                if cache.as_ref().map(|s| &s.scope) != scope.as_ref() {
                    *cache = None;
                }
            } else if let Some(snapshot) = CACHE.lock().unwrap().as_mut() {
                snapshot.samples.clear();
            }
            was_proxy = proxy;
            due = if previous.is_some() && scope == previous { now + DEBOUNCE } else { now };
            backoff = 15;
            previous = scope.clone();
            last_network = addresses;
        }
        if let Some(scope) = scope {
            if now >= due {
                let result = tokio::select! {
                    biased;
                    _ = CHANGED.notified() => { due = Instant::now() + DEBOUNCE; continue; }
                    result = refresh(&scope) => result,
                };
                let seconds = match result {
                    Some(true) => {
                        backoff = 15;
                        275 + rand::random::<u64>() % 20
                    }
                    Some(false) => 60,
                    None => {
                        let wait = backoff;
                        backoff = (backoff * 2).min(300);
                        wait
                    }
                };
                due = Instant::now() + Duration::from_secs(seconds);
            }
        }
        let wait = if previous.is_some() {
            due.saturating_duration_since(Instant::now()).min(DEBOUNCE)
        } else {
            DEBOUNCE
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = CHANGED.notified() => {
                due = Instant::now() + DEBOUNCE;
            }
        }
    }
}

// The service and a standalone UI can have different, short-lived runtimes.
// Use one worker per process. Probing never holds up a punch or registration.
pub(crate) fn start() {
    START.call_once(|| {
        let _ = std::thread::Builder::new().name("relay-probes".into()).spawn(|| {
            if let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                runtime.block_on(background());
            }
        });
    });
}

pub(crate) fn lifecycle(active: bool) {
    if cfg!(target_os = "android") && FOREGROUND.swap(active, Ordering::AcqRel) != active {
        if let Some(snapshot) = CACHE.lock().unwrap().as_mut() {
            snapshot.samples.clear();
        }
        if START.is_completed() {
            CHANGED.notify_one();
        }
    }
    if active {
        start();
    }
}

/// Both concurrent punch paths belong to a single user attempt. Their
/// negotiated relay legs share this budget, including time spent signaling.
#[derive(Clone)]
pub(crate) struct Attempts {
    epoch: u64,
    started: Instant,
    slots: std::sync::Arc<Mutex<Vec<Slot>>>,
}

struct Slot {
    uid: String,
    committed: bool,
}

// A cancelled race must release its slot without excluding the endpoint.
pub(crate) struct Reservation {
    attempts: Attempts,
    uid: String,
}

impl Reservation {
    pub(crate) fn commit(self) {
        let mut slots = self.attempts.slots.lock().unwrap();
        if let Some(slot) = slots.iter_mut().find(|s| s.uid == self.uid) {
            slot.committed = true;
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.attempts.slots.lock().unwrap().retain(|s| s.uid != self.uid || s.committed);
    }
}

impl Attempts {
    pub(crate) fn new() -> Self {
        Self {
            epoch: Config::server_epoch(),
            started: Instant::now(),
            slots: std::sync::Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(crate) fn remaining(&self) -> u64 {
        if self.epoch != Config::server_epoch() {
            return 0;
        }
        Duration::from_secs(25).saturating_sub(self.started.elapsed()).as_millis() as u64
    }

    pub(crate) fn reserve(&self, uid: &str) -> Option<Reservation> {
        let mut slots = self.slots.lock().unwrap();
        if self.remaining() == 0 || slots.len() >= 3 || slots.iter().any(|s| s.uid == uid) {
            return None;
        }
        slots.push(Slot { uid: uid.to_owned(), committed: false });
        Some(Reservation { attempts: self.clone(), uid: uid.to_owned() })
    }

    pub(crate) fn claim(&self, uid: &str) -> bool {
        let Some(reservation) = self.reserve(uid) else { return false };
        reservation.commit();
        true
    }

    fn alternative(&self, pool: &Pool) -> bool {
        let slots = self.slots.lock().unwrap();
        slots.len() < 3 && pool.nodes.iter().any(|n| !slots.iter().any(|s| s.uid == n.uid))
    }

    pub(crate) fn can_retry(&self, server: &str) -> bool {
        self.remaining() > 0 && cached(server).is_some_and(|s| self.alternative(&s.pool))
    }

    pub(crate) fn excluded(&self) -> Vec<String> {
        self.slots.lock().unwrap().iter().filter(|s| s.committed && !s.uid.is_empty())
            .map(|s| s.uid.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(n: u8) -> Candidate {
        Candidate {
            uid: format!("243a6107-da66-4831-b649-340e2a61fd{:02x}", n),
            host: format!("relay-{}.example", n), port: 21117,
            native_enabled: true, native_ws_enabled: n % 2 == 0,
        }
    }

    fn test_scope(epoch: u64) -> Scope {
        Scope {
            epoch, api: "https://id.example".into(), server: "id.example:21116".into(), ws: false,
        }
    }

    #[test]
    fn unattended_discovery_only_considers_plausible_relay_targets() {
        for address in ["relay.example", "relay.example:31117", "[2001:db8::1]:21117"] {
            assert!(request_target_valid(address));
        }
        for address in ["", "127.0.0.1", "[::1]:21117", "relay.local", "x:0", "x:65536", "x/y"] {
            assert!(!request_target_valid(address));
        }
    }

    #[tokio::test]
    async fn concurrent_unattended_requests_share_metadata_without_rtt_samples() {
        let scope = test_scope(1);
        let gate = tokio::sync::Mutex::new(None);
        let cache = Mutex::new(None);
        let calls = std::cell::Cell::new(0);
        let request = || fill_missing(&gate, &cache, &scope, || true, async {
            calls.set(calls.get() + 1);
            tokio::task::yield_now().await;
            Some((Pool { pool_version: 4, nodes: vec![node(1)] }, None))
        });
        tokio::join!(request(), request());
        assert_eq!(calls.get(), 1);
        // Even if a request names a different relay after cooldown, fresh
        // membership is authoritative until expiry.
        *gate.lock().await = None;
        request().await;
        assert_eq!(calls.get(), 1);
        let state = cache.lock().unwrap();
        let state = state.as_ref().unwrap();
        assert_eq!(state.pool.nodes[0].uid, node(1).uid);
        assert!(state.samples.is_empty());
    }

    #[tokio::test]
    async fn expired_membership_backs_off_on_failure_and_rejects_late_metadata() {
        let scope = test_scope(1);
        let old = Instant::now() - TTL;
        let cache = Mutex::new(Some(Snapshot {
            scope: scope.clone(), at: old, etag: None, samples: vec![],
            pool: Pool { pool_version: 3, nodes: vec![node(2)] },
        }));
        let gate = tokio::sync::Mutex::new(None);
        let empty = || Some((Pool { pool_version: 4, nodes: vec![] }, None));
        fill_missing(&gate, &cache, &scope, || true, async { None }).await;
        assert!(gate.lock().await.is_some());
        fill_missing(&gate, &cache, &scope, || true, async { panic!("cooldown") }).await;
        assert_eq!(cache.lock().unwrap().as_ref().unwrap().at, old);
        *gate.lock().await = Some((scope.clone(), Instant::now() - Duration::from_secs(30)));
        let active = std::cell::Cell::new(true);
        fill_missing(&gate, &cache, &scope, || active.get(), async {
            active.set(false);
            empty()
        }).await;
        assert!(!active.get());
        assert_eq!(cache.lock().unwrap().as_ref().unwrap().at, old);
        let next = test_scope(2);
        fill_missing(&gate, &cache, &next, || true, async { empty() }).await;
        assert_eq!(cache.lock().unwrap().as_ref().unwrap().scope, next);
        *gate.lock().await = None;
        fill_missing(&gate, &cache, &next, || true, async { panic!("fresh empty pool") }).await;
    }

    #[test]
    fn concurrent_punch_legs_share_three_distinct_allocations() {
        let first = Attempts::new();
        let second = first.clone();
        assert!(first.claim("one"));
        assert!(!second.claim("one"));
        assert!(second.claim("two"));
        assert!(first.claim("three"));
        assert!(!second.claim("four"));
        assert_eq!(second.excluded(), vec!["one", "two", "three"]);
    }

    #[test]
    fn race_loser_releases_only_its_reservation_and_last_candidate_gets_full_timeout() {
        let attempts = Attempts::new();
        let mut pool = Pool { pool_version: 1, nodes: vec![node(1)] };
        let race = attempts.reserve(&node(1).uid).unwrap();
        assert!(attempts.excluded().is_empty());
        assert!(!attempts.alternative(&pool));
        assert!(!attempts.clone().claim(&node(1).uid));
        drop(race);
        assert!(attempts.claim(&node(1).uid));
        pool.nodes.push(node(2));
        assert!(attempts.alternative(&pool));
        assert!(attempts.claim(&node(2).uid));
        assert!(!attempts.alternative(&pool));
        pool.nodes.extend([node(3), node(4)]);
        assert!(attempts.claim(&node(3).uid));
        assert!(!attempts.alternative(&pool));
        assert!(attempts.reserve(&node(4).uid).is_none());
        assert!(attempts.reserve("").is_none());
        let mut expired = Attempts::new();
        expired.started -= Duration::from_secs(26);
        assert_eq!(expired.remaining(), 0);
        assert!(!expired.claim("late"));
    }

    #[test]
    fn pause_probing_without_discarding_authorization_and_reject_local_suffixes() {
        assert!(!probing_allowed(false, false));
        assert!(!probing_allowed(true, true));
        assert!(probing_allowed(true, false));
        for host in ["localhost", "relay.LOCALHOST", "relay.local", "relay.Local."] {
            let mut row = node(1);
            row.host = host.into();
            assert!(!row.valid());
        }
    }

    #[test]
    fn never_probe_control_or_special_addresses() {
        for ip in ["127.0.0.1", "127.5.4.3", "0.0.0.0", "::", "::1", "::ffff:127.0.0.1",
            "169.254.169.254", "fe80::1", "ff02::1", "224.0.0.3", "255.255.255.255"] {
            assert!(!permitted(ip.parse().unwrap()), "{}", ip);
        }
        assert!(permitted("192.0.2.1".parse().unwrap()));
        assert!(permitted("2001:db8::2".parse().unwrap()));
    }

    #[test]
    fn discovery_limits_and_capabilities() {
        let pool = Pool { pool_version: 4, nodes: (0..17).map(node).collect() };
        assert!(pool.filter(false).is_none());
        let mut invalid = node(8);
        invalid.host = "127.0.0.1".into();
        let pool = Pool { pool_version: 4, nodes: vec![node(2), node(2), node(3), invalid] };
        assert_eq!(pool.clone().filter(false).unwrap().nodes.len(), 2);
        assert_eq!(pool.filter(true).unwrap().nodes.len(), 1);
    }

    #[test]
    fn bounded_reports_age_on_the_sender_and_manual_never_falls_back() {
        let now = Instant::now();
        let nodes: Vec<_> = (0..16).map(node).collect();
        let samples = nodes.iter().map(|n| Sample { uid: n.uid.clone(), at: now, rtt: 1500 }).collect();
        let mut state = Snapshot {
            scope: Scope { epoch: 0, api: String::new(), server: String::new(), ws: false },
            pool: Pool { pool_version: 1, nodes }, at: now, samples, etag: None,
        };
        let failures = [node(1).uid, node(2).uid];
        let data = encode(Some(&state), "", &failures, now + Duration::from_millis(299999));
        assert!(data.len() < 3072);
        let body: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(body["samples"].as_array().unwrap().len(), 16);
        assert_eq!(body["samples"][0][3], 299999);
        assert_eq!(body["excluded_relays"][1], failures[1]);
        assert!(encode(Some(&state), "manual.example", &failures, now).is_empty());
        let manual: serde_json::Value = serde_json::from_slice(&encode(Some(&state), "manual.example", &[], now)).unwrap();
        assert_eq!(manual["manual"], "manual.example:21117");
        assert!(manual.get("samples").is_none());
        assert!(encode(Some(&state), "", &[], now + TTL).is_empty());
        state.at += TTL;
        let body: serde_json::Value = serde_json::from_slice(&encode(Some(&state), "", &[], now + TTL)).unwrap();
        assert!(body["samples"].as_array().unwrap().is_empty());
    }
}
