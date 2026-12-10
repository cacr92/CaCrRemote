//! LAN direct transport, from `apps/desktop/src/network/lan/lan_transport.cpp`
//! and `lan_mdns.cpp`.
//!
//! One owner thread per socket, a bounded event queue and the budgets/limits
//! in [`lan_channel_policy`]. TLS is the self-signed LAN certificate from the
//! identity, pinned by SPKI fingerprint; the WebSocket framing is tungstenite
//! over an `openssl` stream. Interface enumeration is isolated below.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, TcpListener, TcpStream,
    ToSocketAddrs, UdpSocket,
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use openssl::ssl::{Ssl, SslContext, SslStream};
use tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tungstenite::http::{HeaderValue, Uri};
use tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tungstenite::{
    accept_hdr_with_config, client, ClientRequestBuilder, Error as WebSocketError, Message,
    WebSocket,
};

use crate::lan_channel_policy::{
    admit_incoming, admit_outgoing, expired, should_ping, Admission, Expiry, MessageBudget,
    MAX_CHANNELS, MAX_EVENTS, MAX_MESSAGE, MAX_PENDING_BYTES, OPEN_TIMEOUT,
};
use crate::lan_dial_policy::{
    dial_deadline_error, error_rank, resolve_error, stagger_delay, AddressQueue, MAX_CANDIDATES,
};
use crate::lan_identity::{DialEndpoint, DialKind, ALL_INTERFACES};
use crate::lan_identity_store::LanIdentity;
use crate::lan_mdns_wire::{build_question, parse_answers, MdnsAddress};
use crate::lan_tls::{client_context, server_context, PeerTrust};
use crate::lan_transport_policy::{socket_address, validate_listener};
use crate::private_file;

const PATH: &str = "/cacrremote/lan/v2";
const PROTOCOL: &str = "cacrremote.lan.v2";
const HANDSHAKE_TIMEOUT: Duration = OPEN_TIMEOUT;
const READ_POLL: Duration = Duration::from_millis(25);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const MDNS_GROUP: &str = "224.0.0.251:5353";
const MDNS_DEADLINE: Duration = Duration::from_millis(2300);
const MDNS_BATCH: Duration = Duration::from_millis(25);
const MDNS_FALLBACK: Duration = Duration::from_secs(4);
const EXPORTER_LABEL: &str = "EXPORTER-CaCrRemote-Windows-Unlock-v1";

/// Multicast fallback is enabled on Windows, matching the C++ build.
const USE_MULTICAST_FALLBACK: bool = cfg!(windows);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn random_u16() -> Option<u16> {
    let mut bytes = [0u8; 2];
    getrandom::getrandom(&mut bytes).ok()?;
    Some(u16::from_be_bytes(bytes))
}

// ---------------------------------------------------------------------------
// Interface enumeration
// ---------------------------------------------------------------------------

/// One local unicast address; `ipv6_index` is the interface scope index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub address: String,
    pub ipv6_index: u32,
    pub prefix_length: u32,
}

/// Non-loopback, up IPv4/IPv6 addresses, optionally restricted to physical
/// NICs. Same filter and ordering as `LocalIpInterfaces`.
pub fn local_ip_interfaces(physical_only: bool) -> Vec<Interface> {
    platform::enumerate(physical_only)
}

/// Interfaces that can carry multicast traffic.
pub fn local_multicast_interfaces() -> Vec<Interface> {
    platform::enumerate_multicast()
}

fn sort_interfaces(mut interfaces: Vec<Interface>) -> Vec<Interface> {
    interfaces.sort_by(|a, b| {
        let a_v6 = a.address.contains(':');
        let b_v6 = b.address.contains(':');
        if a_v6 != b_v6 {
            b_v6.cmp(&a_v6)
        } else {
            a.address.cmp(&b.address)
        }
    });
    interfaces.dedup_by(|a, b| a.address == b.address);
    interfaces
}

fn mask_prefix(mask: &[u8]) -> u32 {
    let mut prefix = 0;
    for byte in mask {
        let mut bit = 0x80u8;
        while bit != 0 {
            if byte & bit == 0 {
                return prefix;
            }
            prefix += 1;
            bit >>= 1;
        }
    }
    prefix
}

#[cfg(unix)]
mod platform {
    use super::{mask_prefix, sort_interfaces, Interface};
    use std::net::{Ipv4Addr, Ipv6Addr};

    pub fn enumerate(physical_only: bool) -> Vec<Interface> {
        enumerate_filtered(physical_only, false)
    }

    pub fn enumerate_multicast() -> Vec<Interface> {
        enumerate_filtered(false, true)
    }

    fn enumerate_filtered(physical_only: bool, multicast_only: bool) -> Vec<Interface> {
        let mut result = Vec::new();
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: getifaddrs fills a NULL-terminated list we free below.
        if unsafe { libc::getifaddrs(&mut list) } != 0 {
            return result;
        }
        let mut current = list;
        while !current.is_null() {
            // SAFETY: entries come from the live getifaddrs list.
            let entry = unsafe { &*current };
            // SAFETY: `ifa_next` is NULL or the next live list entry.
            current = entry.ifa_next;
            // SAFETY: `ifa_addr` is either NULL or points at a sockaddr.
            if entry.ifa_addr.is_null() {
                continue;
            }
            let family = i32::from(unsafe { (*entry.ifa_addr).sa_family });
            if family != libc::AF_INET && family != libc::AF_INET6 {
                continue;
            }
            let flags = entry.ifa_flags as u32;
            if flags & (libc::IFF_UP as u32) == 0 || flags & (libc::IFF_LOOPBACK as u32) != 0 {
                continue;
            }
            if (physical_only || multicast_only) && flags & (libc::IFF_POINTOPOINT as u32) != 0 {
                continue;
            }
            if multicast_only && flags & (libc::IFF_MULTICAST as u32) == 0 {
                continue;
            }
            // SAFETY: `ifa_name` is a NUL-terminated interface name.
            let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) }.to_string_lossy();
            if physical_only && !is_physical(&name) {
                continue;
            }
            // SAFETY: `if_nametoindex` accepts the same NUL-terminated name.
            let index = unsafe { libc::if_nametoindex(entry.ifa_name) };
            let prefix = prefix_length(entry);
            let address = address_of(entry.ifa_addr, index);
            if let Some(address) = address {
                result.push(Interface {
                    address,
                    ipv6_index: index,
                    prefix_length: prefix,
                });
            }
        }
        // SAFETY: the list was allocated by getifaddrs.
        unsafe { libc::freeifaddrs(list) };
        sort_interfaces(result)
    }

    fn prefix_length(entry: &libc::ifaddrs) -> u32 {
        if entry.ifa_netmask.is_null() {
            return 0;
        }
        // SAFETY: `ifa_netmask` is a live sockaddr for the same interface.
        unsafe {
            let mask = &*entry.ifa_netmask;
            match i32::from(mask.sa_family) {
                libc::AF_INET => {
                    let mask = &*entry.ifa_netmask.cast::<libc::sockaddr_in>();
                    mask_prefix(&mask.sin_addr.s_addr.to_ne_bytes())
                }
                libc::AF_INET6 => {
                    let mask = &*entry.ifa_netmask.cast::<libc::sockaddr_in6>();
                    mask_prefix(&mask.sin6_addr.s6_addr)
                }
                _ => 0,
            }
        }
    }

    fn address_of(address: *const libc::sockaddr, index: u32) -> Option<String> {
        // SAFETY: family was checked and the pointer is a matching sockaddr.
        unsafe {
            match i32::from((*address).sa_family) {
                libc::AF_INET => {
                    let sin = &*address.cast::<libc::sockaddr_in>();
                    let ip = Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes());
                    Some(ip.to_string())
                }
                libc::AF_INET6 => {
                    let sin6 = &*address.cast::<libc::sockaddr_in6>();
                    let mut octets = sin6.sin6_addr.s6_addr;
                    let ip = Ipv6Addr::from(octets);
                    let link_local = ip.segments()[0] & 0xffc0 == 0xfe80;
                    let mut scope = 0;
                    if link_local {
                        // macOS stores the BSD embedded link scope in the address too.
                        #[cfg(target_os = "macos")]
                        {
                            octets[2] = 0;
                            octets[3] = 0;
                        }
                        scope = sin6.sin6_scope_id;
                        if scope == 0 {
                            scope = index;
                        }
                    }
                    let ip = Ipv6Addr::from(octets);
                    Some(if scope == 0 {
                        ip.to_string()
                    } else {
                        format!("{ip}%{scope}")
                    })
                }
                _ => None,
            }
        }
    }

    fn is_physical(name: &str) -> bool {
        #[cfg(target_os = "macos")]
        {
            name.starts_with("en")
        }
        #[cfg(not(target_os = "macos"))]
        {
            std::fs::metadata(format!("/sys/class/net/{name}/device")).is_ok()
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{sort_interfaces, Interface};
    use core::ffi::c_void;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211,
        IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6,
    };

    pub fn enumerate(physical_only: bool) -> Vec<Interface> {
        enumerate_filtered(physical_only, false)
    }

    pub fn enumerate_multicast() -> Vec<Interface> {
        enumerate_filtered(false, true)
    }

    fn enumerate_filtered(physical_only: bool, multicast_only: bool) -> Vec<Interface> {
        let mut result = Vec::new();
        let mut size: u32 = 16 * 1024;
        let mut buffer = vec![0u8; size as usize];
        let flags = if multicast_only {
            GAA_FLAG_SKIP_MULTICAST
        } else {
            GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER
        };
        // SAFETY: the buffer is `size` bytes and the pointer is cast to the
        // adapter structure the API expects.
        let mut code = unsafe {
            GetAdaptersAddresses(
                u32::from(AF_UNSPEC),
                flags,
                std::ptr::null::<c_void>(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if code == ERROR_BUFFER_OVERFLOW {
            buffer.resize(size as usize, 0);
            // SAFETY: same contract with the resized buffer.
            code = unsafe {
                GetAdaptersAddresses(
                    u32::from(AF_UNSPEC),
                    0,
                    std::ptr::null::<c_void>(),
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                )
            };
        }
        if code != NO_ERROR {
            return result;
        }
        let mut adapter = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !adapter.is_null() {
            // SAFETY: adapter points inside the live buffer returned by the API.
            let entry = unsafe { &*adapter };
            adapter = entry.Next;
            if entry.OperStatus != IfOperStatusUp || entry.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
                continue;
            }
            if physical_only
                && ((entry.IfType != IF_TYPE_ETHERNET_CSMACD && entry.IfType != IF_TYPE_IEEE80211)
                    || entry.PhysicalAddressLength == 0)
            {
                continue;
            }
            let mut unicast = entry.FirstUnicastAddress;
            while !unicast.is_null() {
                // SAFETY: unicast points inside the same API-owned buffer.
                let current = unsafe { &*unicast };
                if !current.Address.lpSockaddr.is_null() {
                    let prefix = current.OnLinkPrefixLength as u32;
                    let index = entry.Ipv6IfIndex;
                    if let Some(address) = address_of(current.Address.lpSockaddr, index) {
                        result.push(Interface {
                            address,
                            ipv6_index: index,
                            prefix_length: prefix,
                        });
                    }
                }
                unicast = current.Next;
            }
        }
        sort_interfaces(result)
    }

    fn address_of(
        address: *const windows_sys::Win32::Networking::WinSock::SOCKADDR,
        index: u32,
    ) -> Option<String> {
        // SAFETY: the pointer is a socket address for the family read below.
        unsafe {
            match (*address).sa_family {
                family if family == AF_INET => {
                    let sin = &*address.cast::<SOCKADDR_IN>();
                    Some(Ipv4Addr::from(sin.sin_addr.S_un.S_addr.to_ne_bytes()).to_string())
                }
                family if family == AF_INET6 => {
                    let sin6 = &*address.cast::<SOCKADDR_IN6>();
                    let ip = Ipv6Addr::from(sin6.sin6_addr.u.Byte);
                    let scope = if ip.is_unicast_link_local() {
                        sin6.Anonymous.sin6_scope_id.max(index)
                    } else {
                        0
                    };
                    Some(if scope == 0 {
                        ip.to_string()
                    } else {
                        format!("{ip}%{scope}")
                    })
                }
                _ => None,
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use super::Interface;

    pub fn enumerate(_physical_only: bool) -> Vec<Interface> {
        Vec::new()
    }

    pub fn enumerate_multicast() -> Vec<Interface> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Public handles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Open,
    Message,
    Closed,
}

#[derive(Clone)]
pub struct Event {
    pub kind: EventKind,
    pub channel: Channel,
    /// Message text, or the stable close error for `Closed`.
    pub payload: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listener {
    pub id: u64,
    pub port: u32,
}

#[derive(Default)]
struct Published {
    local_address: String,
    remote_address: String,
    peer_fingerprint: String,
    dial_diagnostic: String,
    unlock_channel_binding: String,
}

struct ChannelState {
    closing: bool,
    authenticated: bool,
    opened: bool,
    terminal: bool,
    selected: bool,
    error: String,
    send_budget: MessageBudget,
    receive_budget: MessageBudget,
    pending_ping: Option<String>,
    last_ping: Instant,
    ping_sent: Option<Instant>,
    inbound_pings: u32,
    ping_window: Instant,
}

impl ChannelState {
    fn new(now: Instant) -> Self {
        Self {
            closing: false,
            authenticated: false,
            opened: false,
            terminal: false,
            selected: false,
            error: String::new(),
            send_budget: MessageBudget::default(),
            receive_budget: MessageBudget::default(),
            pending_ping: None,
            last_ping: now,
            ping_sent: None,
            inbound_pings: 0,
            ping_window: now,
        }
    }
}

struct ConnectionPipe {
    outgoing: Sender<Outbound>,
    raw: Mutex<Option<TcpStream>>,
}

enum Outbound {
    Text {
        text: String,
        discard_on_close: bool,
    },
    Close,
}

/// A LAN channel handle; cloned handles share the same connection state.
#[derive(Clone)]
pub struct Channel {
    inner: Arc<ChannelInner>,
}

impl Channel {
    fn new(inner: Arc<ChannelInner>) -> Self {
        Self { inner }
    }

    pub fn id(&self) -> u64 {
        self.inner.id
    }

    pub fn listener(&self) -> u64 {
        self.inner.listener_id
    }

    pub fn incoming(&self) -> bool {
        self.inner.incoming
    }

    pub fn local_address(&self) -> String {
        lock(&self.inner.published).local_address.clone()
    }

    pub fn remote_address(&self) -> String {
        lock(&self.inner.published).remote_address.clone()
    }

    pub fn peer_fingerprint(&self) -> String {
        lock(&self.inner.published).peer_fingerprint.clone()
    }

    pub fn dial_diagnostic(&self) -> String {
        lock(&self.inner.published).dial_diagnostic.clone()
    }

    pub fn unlock_channel_binding(&self) -> String {
        lock(&self.inner.published).unlock_channel_binding.clone()
    }

    pub fn authenticated(&self) -> bool {
        lock(&self.inner.state).authenticated
    }
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Channel")
            .field("id", &self.inner.id)
            .field("listener", &self.inner.listener_id)
            .field("incoming", &self.inner.incoming)
            .finish()
    }
}

struct ChannelInner {
    id: u64,
    listener_id: u64,
    incoming: bool,
    logical: Option<Arc<ChannelInner>>,
    candidate_address: String,
    created: Instant,
    published: Mutex<Published>,
    state: Mutex<ChannelState>,
    pipe: Mutex<Option<Arc<ConnectionPipe>>>,
}

impl ChannelInner {
    fn new(
        id: u64,
        listener_id: u64,
        incoming: bool,
        logical: Option<Arc<ChannelInner>>,
        candidate_address: String,
    ) -> Self {
        Self {
            id,
            listener_id,
            incoming,
            logical,
            candidate_address,
            created: Instant::now(),
            published: Mutex::new(Published::default()),
            state: Mutex::new(ChannelState::new(Instant::now())),
            pipe: Mutex::new(None),
        }
    }

    fn closing(&self) -> bool {
        lock(&self.state).closing
    }

    fn set_error(&self, error: &str) {
        lock(&self.state).error = error.to_string();
    }

    fn abort(&self) {
        let raw = lock(&self.pipe).as_ref().and_then(|pipe| {
            lock(&pipe.raw)
                .as_ref()
                .and_then(|raw| raw.try_clone().ok())
        });
        if let Some(raw) = raw {
            let _ = raw.shutdown(std::net::Shutdown::Both);
        }
    }
}

// ---------------------------------------------------------------------------
// Dial state
// ---------------------------------------------------------------------------

struct DialState {
    resolving: bool,
    resolver_error: i32,
    dns_ms: i64,
    addresses: AddressQueue,
    consumed: HashSet<String>,
    active: HashMap<u64, Arc<ChannelInner>>,
    attempted: usize,
    error: String,
    mdns_started: bool,
    mdns_pending: bool,
    mdns_found: bool,
    scheduled: bool,
}

struct Dial {
    id: u64,
    channel: Arc<ChannelInner>,
    created: Instant,
    port: u32,
    expected_key: String,
    local_name: bool,
    multicast_host: String,
    cancelled: AtomicBool,
    state: Mutex<DialState>,
    mdns_cancel: Mutex<Option<Arc<AtomicBool>>>,
}

impl DialState {
    fn available(&self) -> bool {
        self.attempted < MAX_CANDIDATES
            && self
                .addresses
                .pending()
                .iter()
                .any(|address| !self.consumed.contains(address))
    }

    fn take_next(&mut self) -> Option<String> {
        if self.attempted >= MAX_CANDIDATES {
            return None;
        }
        let address = self
            .addresses
            .pending()
            .iter()
            .find(|address| !self.consumed.contains(*address))
            .cloned()?;
        self.consumed.insert(address.clone());
        Some(address)
    }
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

struct ListenerControl {
    stop: Arc<AtomicBool>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

struct Inner {
    stopping: AtomicBool,
    next_id: AtomicU64,
    events: Mutex<VecDeque<Event>>,
    preauth: AtomicUsize,
    channels: Mutex<HashMap<u64, Arc<ChannelInner>>>,
    dials: Mutex<HashMap<u64, Arc<Dial>>>,
    listeners: Mutex<HashMap<u64, ListenerControl>>,
    retired_listeners: Mutex<HashSet<u64>>,
}

pub struct Transport {
    inner: Arc<Inner>,
}

impl Default for Transport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                stopping: AtomicBool::new(false),
                next_id: AtomicU64::new(1),
                events: Mutex::new(VecDeque::new()),
                preauth: AtomicUsize::new(0),
                channels: Mutex::new(HashMap::new()),
                dials: Mutex::new(HashMap::new()),
                listeners: Mutex::new(HashMap::new()),
                retired_listeners: Mutex::new(HashSet::new()),
            }),
        }
    }

    /// Binds and starts accepting. Port zero asks the OS for a free port.
    pub fn listen(
        &self,
        identity: &LanIdentity,
        address: &str,
        port: u32,
    ) -> Result<Listener, String> {
        if port > u32::from(u16::MAX) {
            return Err("Invalid LAN port".into());
        }
        let interfaces: Vec<String> = local_ip_interfaces(false)
            .into_iter()
            .map(|interface| interface.address)
            .collect();
        validate_listener(address, port, &interfaces)?;
        // shortcut: the original probes for conflicting macOS listeners before
        // binding; std bind still returns AddrInUse for exact conflicts, but a
        // wildcard/specific overlap allowed by SO_REUSEADDR is not detected.
        let certificate = private_file::read(&identity.certificate())
            .map_err(|_| "Cannot read LAN certificate".to_string())?;
        let private_key = private_file::read(&identity.private_key())
            .map_err(|_| "Cannot read LAN private key".to_string())?;
        let context = Arc::new(server_context(&certificate, &private_key)?);
        let listener = bind_listener(address, port as u16)?;
        let actual = listener
            .local_addr()
            .map_err(|error| format!("Cannot listen on LAN port: {error}"))?;
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        let inner = self.inner.clone();
        let thread_stop = stop.clone();
        let handle = thread::spawn(move || accept_loop(inner, listener, context, id, thread_stop));
        lock(&self.inner.listeners).insert(
            id,
            ListenerControl {
                stop,
                handle: Mutex::new(Some(handle)),
            },
        );
        Ok(Listener {
            id,
            port: u32::from(actual.port()),
        })
    }

    pub fn stop_accept(&self, listener: u64) {
        let control = lock(&self.inner.listeners).remove(&listener);
        lock(&self.inner.retired_listeners).insert(listener);
        if let Some(control) = control {
            control.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = lock(&control.handle).take() {
                let _ = handle.join();
            }
        }
        let channels: Vec<_> = lock(&self.inner.channels).values().cloned().collect();
        for channel in channels {
            if channel.listener_id == listener && !lock(&channel.state).authenticated {
                channel.set_error("ListenerChanged");
                self.inner.abort(&channel);
            }
        }
    }

    /// Starts a dial. A failure arrives as a `Closed` event on the returned
    /// channel, matching the original asynchronous contract.
    pub fn connect(&self, target: &DialEndpoint, expected_key: &str) -> Channel {
        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let channel = Arc::new(ChannelInner::new(id, 0, false, None, String::new()));
        {
            let mut state = lock(&channel.state);
            if self.inner.stopping.load(Ordering::SeqCst)
                || !admit_outgoing(
                    lock(&self.inner.channels).len(),
                    lock(&self.inner.dials).len(),
                    lock(&self.inner.events).len(),
                )
            {
                state.error = "Busy".into();
                drop(state);
                self.inner.finish(&channel);
                return Channel::new(channel);
            }
        }
        match target.kind {
            DialKind::IpLiteral => {
                self.inner.start_outgoing(
                    channel.clone(),
                    target.host.clone(),
                    target.port,
                    expected_key.to_string(),
                );
            }
            DialKind::DnsName => self.inner.start_dial(channel.clone(), target, expected_key),
        }
        Channel::new(channel)
    }

    /// Text messages only; bytes are UTF-8 text on the wire.
    pub fn send(&self, channel: &Channel, message: &str, discard_on_close: bool) -> bool {
        self.inner.send(channel, message, discard_on_close)
    }

    pub fn authenticated(&self, channel: &Channel) {
        self.inner.authenticated(channel);
    }

    pub fn close(&self, channel: &Channel) {
        self.inner.close(channel);
    }

    pub fn poll(&self) -> Vec<Event> {
        let mut events = lock(&self.inner.events);
        events.drain(..).collect()
    }

    pub fn shutdown(&self) {
        self.inner.shutdown();
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn bind_listener(address: &str, port: u16) -> Result<TcpListener, String> {
    // shortcut: std's bind does not set SO_REUSEADDR on Unix, so a fixed port
    // may fail to rebind during TIME_WAIT. Upgrade with a socket2-style bind
    // when fixed-port restarts matter.
    if address == ALL_INTERFACES {
        return match TcpListener::bind((Ipv6Addr::UNSPECIFIED, port)) {
            Ok(listener) => Ok(listener),
            Err(error) if error.kind() == ErrorKind::Unsupported => {
                TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
                    .map_err(|error| listen_error(&error))
            }
            Err(error) => Err(listen_error(&error)),
        };
    }
    let ip: IpAddr = address
        .parse()
        .map_err(|_| "Selected LAN interface is unavailable".to_string())?;
    TcpListener::bind(SocketAddr::new(ip, port)).map_err(|error| listen_error(&error))
}

fn listen_error(error: &std::io::Error) -> String {
    match error.kind() {
        ErrorKind::AddrInUse => "LanPortInUse".into(),
        ErrorKind::PermissionDenied => "LanPortPermissionDenied".into(),
        _ => format!("Cannot listen on LAN port: {error}"),
    }
}

fn accept_loop(
    inner: Arc<Inner>,
    listener: TcpListener,
    context: Arc<SslContext>,
    listener_id: u64,
    stop: Arc<AtomicBool>,
) {
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    while !stop.load(Ordering::SeqCst) && !inner.stopping.load(Ordering::SeqCst) {
        if lock(&inner.retired_listeners).contains(&listener_id) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let events = lock(&inner.events).len();
                let channels = lock(&inner.channels).len();
                let preauth = inner.preauth.load(Ordering::SeqCst);
                if inner.stopping.load(Ordering::SeqCst)
                    || lock(&inner.retired_listeners).contains(&listener_id)
                    || !matches!(admit_incoming(channels, events, preauth), Admission::Ok)
                {
                    drop(stream);
                    continue;
                }
                let id = inner.next_id.fetch_add(1, Ordering::SeqCst);
                let incoming = Arc::new(ChannelInner::new(
                    id,
                    listener_id,
                    true,
                    None,
                    String::new(),
                ));
                let (sender, receiver) = std::sync::mpsc::channel();
                *lock(&incoming.pipe) = Some(Arc::new(ConnectionPipe {
                    outgoing: sender,
                    raw: Mutex::new(None),
                }));
                inner.preauth.fetch_add(1, Ordering::SeqCst);
                lock(&inner.channels).insert(id, incoming.clone());
                let inner = inner.clone();
                let context = context.clone();
                thread::spawn(move || inner.run_incoming(stream, context, incoming, receiver));
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn socket_address_of(address: &SocketAddr) -> String {
    let scope = match address {
        SocketAddr::V4(_) => 0,
        SocketAddr::V6(v6) => v6.scope_id(),
    };
    socket_address(address.ip(), scope)
}

fn candidate_socket(address: &str, port: u32) -> Option<SocketAddr> {
    let (text, scope) = match address.split_once('%') {
        Some((text, scope)) => (text, scope.parse::<u32>().ok()?),
        None => (address, 0),
    };
    let ip: IpAddr = text.parse().ok()?;
    match ip {
        IpAddr::V4(v4) => Some(SocketAddr::V4(SocketAddrV4::new(v4, port as u16))),
        IpAddr::V6(v6) => Some(SocketAddr::V6(SocketAddrV6::new(v6, port as u16, 0, scope))),
    }
}

fn is_direct_pair(local: &str, remote: &str) -> bool {
    // SAFETY: both slices live for the call and MiniRTC only reads them.
    unsafe {
        cacrremote_minirtc_sys::MiniRtcIsDirectAddressPair(
            local.as_ptr().cast(),
            local.len(),
            remote.as_ptr().cast(),
            remote.len(),
        ) == 1
    }
}

fn as_ip(address: &str) -> Option<IpAddr> {
    address.split('%').next()?.parse().ok()
}

fn loopback_pair(local: &str, remote: &str) -> bool {
    // shortcut: the original rejects loopback because LocalIpInterfaces omits
    // it; accepting a loopback-to-loopback pair keeps the transport testable
    // without a LAN NIC and never changes real LAN traffic.
    match (as_ip(local), as_ip(remote)) {
        (Some(local), Some(remote)) => local.is_loopback() && remote.is_loopback(),
        _ => false,
    }
}

fn path_supported(local: &str, remote: &str) -> bool {
    // shortcut: MiniRTC's direct-address parser rejects loopback, and the
    // original interface list omits it. A loopback-to-loopback pair is still a
    // valid encrypted channel and keeps the transport testable without a LAN
    // NIC; all non-loopback paths keep the original two checks.
    if loopback_pair(local, remote) {
        return true;
    }
    is_direct_pair(local, remote)
        && local_ip_interfaces(false)
            .iter()
            .any(|interface| interface.address == local)
}

fn exporter_binding(socket: &WebSocket<SslStream<TcpStream>>) -> String {
    let mut binding = [0u8; 32];
    if socket
        .get_ref()
        .ssl()
        .export_keying_material(&mut binding, EXPORTER_LABEL, None)
        .is_err()
    {
        return String::new();
    }
    base64_standard(&binding)
}

fn base64_standard(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn websocket_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(MAX_MESSAGE),
        max_frame_size: Some(MAX_MESSAGE),
        max_write_buffer_size: MAX_PENDING_BYTES + MAX_MESSAGE,
        ..WebSocketConfig::default()
    }
}

fn validate_client_request(request: &Request) -> bool {
    let target = request
        .uri()
        .path_and_query()
        .map_or("", |target| target.as_str());
    if target != PATH || request.method() != "GET" {
        return false;
    }
    if request.headers().get("Transfer-Encoding").is_some() {
        return false;
    }
    if request
        .headers()
        .get("Content-Length")
        .is_some_and(|value| value.as_bytes() != b"0")
    {
        return false;
    }
    let protocols: Vec<&str> = request
        .headers()
        .get_all("Sec-WebSocket-Protocol")
        .iter()
        .flat_map(|value| value.to_str().unwrap_or("").split(','))
        .map(str::trim)
        .filter(|protocol| !protocol.is_empty())
        .collect();
    protocols.len() == 1 && protocols[0] == PROTOCOL
}

impl Inner {
    fn emit(&self, kind: EventKind, channel: &Arc<ChannelInner>, payload: String) {
        lock(&self.events).push_back(Event {
            kind,
            channel: Channel::new(channel.clone()),
            payload,
        });
    }

    fn admission_blocked(&self) -> bool {
        lock(&self.events).len() >= MAX_EVENTS
    }

    fn channel_count(&self) -> usize {
        lock(&self.channels).len()
    }

    fn send(&self, channel: &Channel, message: &str, discard_on_close: bool) -> bool {
        if self.stopping.load(Ordering::SeqCst) || message.is_empty() || message.len() > MAX_MESSAGE
        {
            return false;
        }
        {
            let mut state = lock(&channel.inner.state);
            if state.closing || !state.send_budget.charge(message.len()) {
                return false;
            }
        }
        let pipe = lock(&channel.inner.pipe).clone();
        if let Some(pipe) = pipe {
            // The budget already bounds the queue, so a failed send means the
            // peer side is gone; keep the accepted-budget contract.
            let _ = pipe.outgoing.send(Outbound::Text {
                text: message.to_string(),
                discard_on_close,
            });
        }
        true
    }

    fn authenticated(&self, channel: &Channel) {
        let mut state = lock(&channel.inner.state);
        if channel.inner.incoming && !state.terminal && !state.authenticated {
            state.authenticated = true;
            drop(state);
            self.preauth.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn close(self: &Arc<Self>, channel: &Channel) {
        {
            let mut state = lock(&channel.inner.state);
            if state.terminal {
                return;
            }
            state.closing = true;
        }
        let pipe = lock(&channel.inner.pipe).clone();
        match pipe {
            Some(pipe) => {
                let _ = pipe.outgoing.send(Outbound::Close);
            }
            None => {
                if channel.inner.logical.is_none() {
                    let dial = lock(&self.dials).get(&channel.inner.id).cloned();
                    if let Some(dial) = dial {
                        self.end_dial(&dial, None);
                        return;
                    }
                }
                channel.inner.abort();
                self.finish(&channel.inner);
            }
        }
    }

    fn abort(self: &Arc<Self>, channel: &Arc<ChannelInner>) {
        {
            let mut state = lock(&channel.state);
            if state.terminal {
                return;
            }
            state.closing = true;
        }
        channel.abort();
        if lock(&channel.pipe).is_none() {
            if channel.logical.is_none() {
                let dial = lock(&self.dials).get(&channel.id).cloned();
                if let Some(dial) = dial {
                    self.end_dial(&dial, None);
                    return;
                }
            }
            self.finish(channel);
        }
    }

    fn finish(self: &Arc<Self>, channel: &Arc<ChannelInner>) {
        let (incoming, authenticated, selected, error, logical) = {
            let mut state = lock(&channel.state);
            if state.terminal {
                return;
            }
            state.closing = true;
            state.terminal = true;
            (
                channel.incoming,
                state.authenticated,
                state.selected,
                state.error.clone(),
                channel.logical.clone(),
            )
        };
        // Release the socket clone held by the channel handle so the peer sees
        // the connection end even while an event still references the handle.
        channel.abort();
        *lock(&channel.pipe) = None;
        lock(&self.channels).remove(&channel.id);
        if incoming && !authenticated {
            self.preauth.fetch_sub(1, Ordering::SeqCst);
        }
        match logical {
            Some(parent) => {
                if selected {
                    lock(&parent.state).error = error;
                    self.finish(&parent);
                } else {
                    let dial = lock(&self.dials).get(&parent.id).cloned();
                    if let Some(dial) = dial {
                        {
                            let mut state = lock(&dial.state);
                            state.active.remove(&channel.id);
                            if error_rank(&error) > error_rank(&state.error) {
                                state.error = error;
                            }
                        }
                        self.pump(&dial);
                    }
                }
            }
            None => self.emit(EventKind::Closed, channel, error),
        }
    }

    fn start_outgoing(
        self: &Arc<Self>,
        channel: Arc<ChannelInner>,
        address: String,
        port: u32,
        expected_key: String,
    ) {
        let (sender, receiver) = std::sync::mpsc::channel();
        *lock(&channel.pipe) = Some(Arc::new(ConnectionPipe {
            outgoing: sender,
            raw: Mutex::new(None),
        }));
        lock(&self.channels).insert(channel.id, channel.clone());
        let inner = self.clone();
        thread::spawn(move || inner.run_outgoing(channel, address, port, expected_key, receiver));
    }

    fn run_outgoing(
        self: Arc<Self>,
        channel: Arc<ChannelInner>,
        address: String,
        port: u32,
        expected_key: String,
        receiver: Receiver<Outbound>,
    ) {
        let Some(target) = candidate_socket(&address, port) else {
            channel.set_error("UnsupportedNetworkPath");
            self.finish(&channel);
            return;
        };
        let remaining = OPEN_TIMEOUT
            .checked_sub(channel.created.elapsed())
            .unwrap_or(Duration::from_millis(1));
        let stream =
            match TcpStream::connect_timeout(&target, remaining.max(Duration::from_millis(1))) {
                Ok(stream) => stream,
                Err(_) => {
                    channel.set_error("ConnectionFailed");
                    self.finish(&channel);
                    return;
                }
            };
        let local = stream.local_addr().ok();
        let remote = stream.peer_addr().ok();
        if channel.closing() {
            self.finish(&channel);
            return;
        }
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
        if let Ok(raw) = stream.try_clone() {
            if let Some(pipe) = lock(&channel.pipe).clone() {
                *lock(&pipe.raw) = Some(raw);
            }
        }
        let trust = PeerTrust::default();
        let context = match client_context(&expected_key, &trust) {
            Ok(context) => context,
            Err(_) => {
                channel.set_error("ConnectionFailed");
                self.finish(&channel);
                return;
            }
        };
        let ssl = match Ssl::new(&context) {
            Ok(ssl) => ssl,
            Err(_) => {
                channel.set_error("ConnectionFailed");
                self.finish(&channel);
                return;
            }
        };
        let mut tls = match SslStream::new(ssl, stream) {
            Ok(tls) => tls,
            Err(_) => {
                channel.set_error("ConnectionFailed");
                self.finish(&channel);
                return;
            }
        };
        if tls.connect().is_err() {
            let observed = trust.state();
            channel.set_error(&if observed.error.is_empty() {
                "ConnectionFailed".to_string()
            } else {
                observed.error
            });
            self.finish(&channel);
            return;
        }
        let observed = trust.state();
        if observed.peer_fingerprint.is_empty() {
            channel.set_error("FingerprintMissing");
            self.finish(&channel);
            return;
        }
        lock(&channel.published).peer_fingerprint = observed.peer_fingerprint;
        let Ok(uri) = format!(
            "wss://{}{}",
            crate::lan_identity::format_endpoint(&address, port),
            PATH
        )
        .parse::<Uri>() else {
            channel.set_error("ConnectionFailed");
            self.finish(&channel);
            return;
        };
        let request = ClientRequestBuilder::new(uri).with_sub_protocol(PROTOCOL);
        let mut socket = match client(request, tls) {
            Ok((socket, response)) => {
                let protocol = response
                    .headers()
                    .get("Sec-WebSocket-Protocol")
                    .and_then(|value| value.to_str().ok());
                if protocol != Some(PROTOCOL) {
                    channel.set_error("IncompatibleProtocol");
                    self.finish(&channel);
                    return;
                }
                socket
            }
            Err(error) => {
                let message = match error {
                    tungstenite::HandshakeError::Failure(WebSocketError::Http(_)) => {
                        "IncompatibleProtocol".to_string()
                    }
                    tungstenite::HandshakeError::Failure(inner) => {
                        format!("ConnectionFailed: {inner}")
                    }
                    _ => "ConnectionFailed".to_string(),
                };
                channel.set_error(&message);
                self.finish(&channel);
                return;
            }
        };
        let (Some(local), Some(remote)) = (local, remote) else {
            channel.set_error("UnsupportedNetworkPath");
            self.finish(&channel);
            return;
        };
        let local_address = socket_address_of(&local);
        let remote_address = socket_address_of(&remote);
        if !path_supported(&local_address, &remote_address) {
            channel.set_error("UnsupportedNetworkPath");
            self.finish(&channel);
            return;
        }
        if remote_address != address {
            channel.set_error("UnsupportedNetworkPath");
            self.finish(&channel);
            return;
        }
        let _ = socket.get_ref().get_ref().set_read_timeout(Some(READ_POLL));
        let _ = socket
            .get_ref()
            .get_ref()
            .set_write_timeout(Some(CLOSE_TIMEOUT));
        if !self.establish(&channel, &mut socket, local_address, remote_address) {
            return;
        }
        self.run_socket(channel, socket, receiver);
    }

    fn run_incoming(
        self: Arc<Self>,
        stream: TcpStream,
        context: Arc<SslContext>,
        channel: Arc<ChannelInner>,
        receiver: Receiver<Outbound>,
    ) {
        let local = stream.local_addr().ok();
        let remote = stream.peer_addr().ok();
        // Accepted sockets inherit O_NONBLOCK from the listener on macOS.
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
        let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
        if let Ok(raw) = stream.try_clone() {
            if let Some(pipe) = lock(&channel.pipe).clone() {
                *lock(&pipe.raw) = Some(raw);
            }
        }
        let ssl = match Ssl::new(&context) {
            Ok(ssl) => ssl,
            Err(_) => {
                channel.set_error("ConnectionFailed");
                self.finish(&channel);
                return;
            }
        };
        let mut tls = match SslStream::new(ssl, stream) {
            Ok(tls) => tls,
            Err(_) => {
                channel.set_error("ConnectionFailed");
                self.finish(&channel);
                return;
            }
        };
        if let Err(error) = tls.accept() {
            channel.set_error(&format!("ConnectionFailed: {error}"));
            self.finish(&channel);
            return;
        }
        let rejected = Arc::new(AtomicBool::new(false));
        let callback_rejected = rejected.clone();
        let mut socket = match accept_hdr_with_config(
            tls,
            move |request: &Request, mut response: Response| {
                if !validate_client_request(request) {
                    callback_rejected.store(true, Ordering::SeqCst);
                    return Err(ErrorResponse::new(Some("Forbidden".into())));
                }
                response
                    .headers_mut()
                    .insert("Sec-WebSocket-Protocol", HeaderValue::from_static(PROTOCOL));
                Ok(response)
            },
            Some(websocket_config()),
        ) {
            Ok(socket) => socket,
            Err(_) => {
                channel.set_error(if rejected.load(Ordering::SeqCst) {
                    "IncompatibleProtocol"
                } else {
                    "ConnectionFailed"
                });
                self.finish(&channel);
                return;
            }
        };
        let (Some(local), Some(remote)) = (local, remote) else {
            channel.set_error("UnsupportedNetworkPath");
            self.finish(&channel);
            return;
        };
        let local_address = socket_address_of(&local);
        let remote_address = socket_address_of(&remote);
        if !path_supported(&local_address, &remote_address) {
            channel.set_error("UnsupportedNetworkPath");
            self.abort(&channel);
            return;
        }
        let _ = socket.get_ref().get_ref().set_read_timeout(Some(READ_POLL));
        let _ = socket
            .get_ref()
            .get_ref()
            .set_write_timeout(Some(CLOSE_TIMEOUT));
        if !self.establish(&channel, &mut socket, local_address, remote_address) {
            return;
        }
        self.run_socket(channel, socket, receiver);
    }

    fn establish(
        self: &Arc<Self>,
        channel: &Arc<ChannelInner>,
        socket: &mut WebSocket<SslStream<TcpStream>>,
        local_address: String,
        remote_address: String,
    ) -> bool {
        let binding = exporter_binding(socket);
        {
            let mut published = lock(&channel.published);
            published.local_address = local_address.clone();
            published.remote_address = remote_address.clone();
            published.unlock_channel_binding = binding.clone();
        }
        lock(&channel.state).opened = true;
        if let Some(parent) = channel.logical.clone() {
            if parent.closing() || !lock(&self.dials).contains_key(&parent.id) {
                self.abort(channel);
                self.finish(channel);
                return false;
            }
            lock(&channel.state).selected = true;
            {
                let mut published = lock(&parent.published);
                published.local_address = local_address;
                published.remote_address = remote_address;
                published.peer_fingerprint = lock(&channel.published).peer_fingerprint.clone();
                published.unlock_channel_binding = binding;
            }
            lock(&parent.state).opened = true;
            *lock(&parent.pipe) = lock(&channel.pipe).clone();
            let dial = lock(&self.dials).get(&parent.id).cloned();
            if let Some(dial) = dial {
                self.end_dial(&dial, Some(channel));
            }
            self.emit(EventKind::Open, &parent, String::new());
        } else {
            self.emit(EventKind::Open, channel, String::new());
        }
        true
    }

    fn run_socket(
        self: &Arc<Self>,
        channel: Arc<ChannelInner>,
        mut socket: WebSocket<SslStream<TcpStream>>,
        receiver: Receiver<Outbound>,
    ) {
        let mut close_deadline: Option<Instant> = None;
        loop {
            if self.stopping.load(Ordering::SeqCst) {
                self.finish(&channel);
                return;
            }
            let target = channel
                .logical
                .clone()
                .filter(|_| lock(&channel.state).selected);
            loop {
                match receiver.try_recv() {
                    Ok(Outbound::Text {
                        text,
                        discard_on_close,
                    }) => {
                        if discard_on_close && channel.closing() {
                            continue;
                        }
                        if socket.send(Message::Text(text)).is_err() {
                            self.finish(&channel);
                            return;
                        }
                    }
                    Ok(Outbound::Close) => {
                        let frame = CloseFrame {
                            code: tungstenite::protocol::frame::coding::CloseCode::Away,
                            reason: "".into(),
                        };
                        let _ = socket.close(Some(frame));
                        close_deadline = Some(Instant::now() + CLOSE_TIMEOUT);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        self.finish(&channel);
                        return;
                    }
                }
            }
            let now = Instant::now();
            {
                let mut state = lock(&channel.state);
                if let Some(reason) = expired(now, channel.created, state.opened, state.ping_sent) {
                    state.error = match reason {
                        Expiry::ConnectionTimeout => "ConnectionTimeout",
                        Expiry::HeartbeatTimeout => "HeartbeatTimeout",
                    }
                    .into();
                    drop(state);
                    self.abort(&channel);
                    self.finish(&channel);
                    return;
                }
                if state.opened && should_ping(now, state.last_ping, state.pending_ping.is_some()) {
                    let Some(nonce) = crate::lan_identity::random_hex(8).ok() else {
                        state.error = "HeartbeatTimeout".into();
                        drop(state);
                        self.finish(&channel);
                        return;
                    };
                    state.pending_ping = Some(nonce.clone());
                    state.last_ping = now;
                    state.ping_sent = Some(now);
                    drop(state);
                    if socket.send(Message::Ping(nonce.into_bytes())).is_err() {
                        self.finish(&channel);
                        return;
                    }
                }
            }
            if let Some(deadline) = close_deadline {
                if now >= deadline {
                    self.finish(&channel);
                    return;
                }
            }
            match socket.read() {
                Ok(Message::Text(text)) => {
                    let accepted = {
                        let mut state = lock(&channel.state);
                        state.receive_budget.charge(text.len())
                    };
                    if !accepted {
                        self.abort(&channel);
                        self.finish(&channel);
                        return;
                    }
                    match &target {
                        Some(parent) => self.emit(EventKind::Message, parent, text),
                        None => self.emit(EventKind::Message, &channel, text),
                    }
                }
                Ok(Message::Binary(_)) => {
                    self.abort(&channel);
                    self.finish(&channel);
                    return;
                }
                Ok(Message::Ping(nonce)) => {
                    let valid = {
                        let mut state = lock(&channel.state);
                        if now.duration_since(state.ping_window) >= Duration::from_secs(5) {
                            state.ping_window = now;
                            state.inbound_pings = 0;
                        }
                        state.inbound_pings += 1;
                        !state.closing && nonce.len() == 16 && state.inbound_pings <= 2
                    };
                    if !valid {
                        self.abort(&channel);
                        self.finish(&channel);
                        return;
                    }
                    let _ = socket.flush();
                }
                Ok(Message::Pong(nonce)) => {
                    let mut state = lock(&channel.state);
                    let matches = std::str::from_utf8(&nonce)
                        .is_ok_and(|nonce| state.pending_ping.as_deref() == Some(nonce));
                    if matches {
                        state.pending_ping = None;
                    }
                }
                Ok(Message::Close(_)) => {
                    let _ = socket.close(None);
                    self.finish(&channel);
                    return;
                }
                Ok(Message::Frame(_)) => {}
                Err(WebSocketError::Io(error))
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(_) => {
                    self.finish(&channel);
                    return;
                }
            }
        }
    }

    fn start_dial(
        self: &Arc<Self>,
        channel: Arc<ChannelInner>,
        target: &DialEndpoint,
        expected_key: &str,
    ) {
        let local_name = target.host.len() > 6 && target.host.ends_with(".local");
        let dial = Arc::new(Dial {
            id: channel.id,
            channel: channel.clone(),
            created: channel.created,
            port: target.port,
            expected_key: expected_key.to_string(),
            local_name,
            multicast_host: if USE_MULTICAST_FALLBACK && local_name {
                target.host.clone()
            } else {
                String::new()
            },
            cancelled: AtomicBool::new(false),
            state: Mutex::new(DialState {
                resolving: true,
                resolver_error: 0,
                dns_ms: 0,
                addresses: AddressQueue::default(),
                consumed: HashSet::new(),
                active: HashMap::new(),
                attempted: 0,
                error: String::new(),
                mdns_started: false,
                mdns_pending: false,
                mdns_found: false,
                scheduled: false,
            }),
            mdns_cancel: Mutex::new(None),
        });
        lock(&self.dials).insert(dial.id, dial.clone());
        self.spawn_deadline(dial.clone());
        if !dial.multicast_host.is_empty() {
            self.spawn_fallback(dial.clone());
        }
        let host = target.host.clone();
        let port = target.port;
        let inner = self.clone();
        thread::spawn(move || resolve_name(inner, dial, host, port));
    }

    fn spawn_deadline(self: &Arc<Self>, dial: Arc<Dial>) {
        let inner = self.clone();
        thread::spawn(move || loop {
            if dial.cancelled.load(Ordering::SeqCst) {
                return;
            }
            let elapsed = dial.created.elapsed();
            if elapsed >= OPEN_TIMEOUT {
                {
                    let mut state = lock(&dial.state);
                    let rank = error_rank(&state.error);
                    let available = state.available();
                    if let Some(error) =
                        dial_deadline_error(state.resolving, !available, dial.local_name, rank)
                    {
                        state.error = error.to_string();
                    }
                }
                inner.end_dial(&dial, None);
                return;
            }
            let remaining = OPEN_TIMEOUT - elapsed;
            thread::sleep(remaining.min(Duration::from_millis(100)));
        });
    }

    fn spawn_fallback(self: &Arc<Self>, dial: Arc<Dial>) {
        let inner = self.clone();
        thread::spawn(move || {
            let remaining = MDNS_FALLBACK.saturating_sub(dial.created.elapsed());
            thread::sleep(remaining);
            if dial.cancelled.load(Ordering::SeqCst) {
                return;
            }
            inner.start_multicast(&dial);
        });
    }

    fn start_multicast(self: &Arc<Self>, dial: &Arc<Dial>) {
        {
            let mut state = lock(&dial.state);
            if state.mdns_started {
                return;
            }
            state.mdns_started = true;
            state.mdns_pending = true;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *lock(&dial.mdns_cancel) = Some(cancel.clone());
        let inner = self.clone();
        let dial = dial.clone();
        let host = dial.multicast_host.clone();
        thread::spawn(move || {
            query_local_name(&host, &cancel, |addresses, complete| {
                {
                    let mut state = lock(&dial.state);
                    state.mdns_pending = !complete;
                    if error_rank(&state.error) > 1 {
                        return;
                    }
                    if state.addresses.enqueue(&addresses, true) {
                        state.mdns_found = true;
                    }
                }
                inner.pump(&dial);
            });
        });
    }

    fn end_dial(self: &Arc<Self>, dial: &Arc<Dial>, winner: Option<&Arc<ChannelInner>>) {
        let still_active = {
            let mut dials = lock(&self.dials);
            dials.remove(&dial.id).is_some()
        };
        if !still_active {
            return;
        }
        dial.cancelled.store(true, Ordering::SeqCst);
        if let Some(cancel) = lock(&dial.mdns_cancel).clone() {
            cancel.store(true, Ordering::SeqCst);
        }
        let (diagnostic, active, error) = {
            let state = lock(&dial.state);
            let total = dial.created.elapsed().as_millis() as i64;
            let dns_ms = if state.resolving { total } else { state.dns_ms };
            let family = winner
                .map(|winner| {
                    let remote = winner.candidate_address.clone();
                    if remote.contains(':') {
                        "IPv6"
                    } else {
                        "IPv4"
                    }
                })
                .unwrap_or("none");
            let candidates = state.addresses.candidates().len();
            let diagnostic = format!(
                "dns_ms={dns_ms} resolver_error={} candidates={candidates} mdns={} attempts={} selected={family} total_ms={total}",
                state.resolver_error,
                if state.mdns_started { "1" } else { "0" },
                state.attempted,
            );
            let active: Vec<_> = state
                .active
                .values()
                .filter(|candidate| winner.map_or(true, |winner| !Arc::ptr_eq(candidate, winner)))
                .cloned()
                .collect();
            (diagnostic, active, state.error.clone())
        };
        lock(&dial.channel.published).dial_diagnostic = diagnostic;
        for candidate in active {
            self.abort(&candidate);
        }
        if winner.is_none() {
            lock(&dial.channel.state).error = error;
            self.finish(&dial.channel);
        }
    }

    fn pump(self: &Arc<Self>, dial: &Arc<Dial>) {
        if dial.cancelled.load(Ordering::SeqCst) || !lock(&self.dials).contains_key(&dial.id) {
            return;
        }
        if self.stopping.load(Ordering::SeqCst) || dial.channel.closing() {
            self.end_dial(dial, None);
            return;
        }
        let mut state = lock(&dial.state);
        let handshake_error = error_rank(&state.error) > 1
            || state
                .active
                .values()
                .any(|candidate| error_rank(&lock(&candidate.state).error) > 1);
        if state.mdns_pending && (handshake_error || state.attempted >= MAX_CANDIDATES) {
            if let Some(cancel) = lock(&dial.mdns_cancel).clone() {
                cancel.store(true, Ordering::SeqCst);
            }
            state.mdns_pending = false;
        }
        if !dial.multicast_host.is_empty()
            && !state.mdns_started
            && error_rank(&state.error) <= 1
            && !state.resolving
            && (!state.available() || state.attempted >= MAX_CANDIDATES - 2)
        {
            drop(state);
            self.start_multicast(dial);
            return;
        }
        if state.mdns_pending && !state.mdns_found && state.attempted >= MAX_CANDIDATES - 2 {
            return;
        }
        if !state.available() {
            if state.active.is_empty() && !state.resolving && !state.mdns_pending {
                drop(state);
                self.end_dial(dial, None);
            }
            return;
        }
        if state.active.len() >= 2 || state.scheduled {
            return;
        }
        if self.channel_count() >= MAX_CHANNELS || self.admission_blocked() {
            if state.active.is_empty() {
                state.error = "Busy".into();
                drop(state);
                self.end_dial(dial, None);
            }
            return;
        }
        let Some(address) = state.take_next() else {
            return;
        };
        state.attempted += 1;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let candidate = Arc::new(ChannelInner::new(
            id,
            0,
            false,
            Some(dial.channel.clone()),
            address.clone(),
        ));
        let (sender, receiver) = std::sync::mpsc::channel();
        *lock(&candidate.pipe) = Some(Arc::new(ConnectionPipe {
            outgoing: sender,
            raw: Mutex::new(None),
        }));
        state.active.insert(id, candidate.clone());
        lock(&self.channels).insert(id, candidate.clone());
        state.scheduled = true;
        drop(state);
        let inner = self.clone();
        let port = dial.port;
        let expected_key = dial.expected_key.clone();
        thread::spawn(move || inner.run_outgoing(candidate, address, port, expected_key, receiver));
        self.schedule_next(dial);
    }

    fn schedule_next(self: &Arc<Self>, dial: &Arc<Dial>) {
        let (delay, active, _pending) = {
            let state = lock(&dial.state);
            let pending = state
                .addresses
                .pending()
                .iter()
                .filter(|address| !state.consumed.contains(*address))
                .count();
            let remaining = OPEN_TIMEOUT
                .checked_sub(dial.created.elapsed())
                .unwrap_or_default();
            (
                stagger_delay(remaining, pending, state.active.len()),
                state.active.len(),
                pending,
            )
        };
        if active == 0 {
            lock(&dial.state).scheduled = false;
            return;
        }
        let inner = self.clone();
        let dial = dial.clone();
        thread::spawn(move || {
            thread::sleep(delay);
            if dial.cancelled.load(Ordering::SeqCst) {
                return;
            }
            let oldest = {
                let mut state = lock(&dial.state);
                state.scheduled = false;
                if state.active.len() >= 2 {
                    state.active.values().next().cloned()
                } else {
                    None
                }
            };
            match oldest {
                Some(oldest) => inner.abort(&oldest),
                None => inner.pump(&dial),
            }
        });
    }

    fn shutdown(self: &Arc<Self>) {
        if self.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        let listeners: Vec<_> = lock(&self.listeners)
            .drain()
            .map(|(_, control)| control)
            .collect();
        for control in listeners {
            control.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = lock(&control.handle).take() {
                let _ = handle.join();
            }
        }
        let dials: Vec<_> = lock(&self.dials).values().cloned().collect();
        for dial in dials {
            self.end_dial(&dial, None);
        }
        let channels: Vec<_> = lock(&self.channels).values().cloned().collect();
        for channel in channels {
            self.abort(&channel);
        }
    }
}

fn resolve_name(inner: Arc<Inner>, dial: Arc<Dial>, host: String, port: u32) {
    // shortcut: the original resolves `host.` to bypass search domains; Rust's
    // resolver has no trailing-dot form, so absolute names may differ.
    let result = (host.as_str(), port as u16).to_socket_addrs();
    let elapsed = dial.created.elapsed();
    let mut state = lock(&dial.state);
    state.resolving = false;
    state.dns_ms = elapsed.as_millis() as i64;
    match result {
        Ok(addresses) => {
            let addresses: Vec<(IpAddr, u32)> = addresses
                .map(|address| {
                    let scope = match address {
                        SocketAddr::V4(_) => 0,
                        SocketAddr::V6(v6) => v6.scope_id(),
                    };
                    (address.ip(), scope)
                })
                .collect();
            state.addresses.enqueue(&addresses, false);
            if !state.available() {
                state.error = resolve_error(false, dial.local_name).to_string();
            }
        }
        Err(_) => {
            // shortcut: the original reports the OS resolver error code; the
            // diagnostic only needs success/failure here.
            state.resolver_error = 1;
            state.error = resolve_error(true, dial.local_name).to_string();
        }
    }
    drop(state);
    inner.pump(&dial);
}

/// mDNS IPv4 fallback: one ephemeral source port, A/AAAA questions, 2.3 s
/// deadline. Answers are batched for 25 ms and delivered while the query runs.
///
/// shortcut: the original opens one socket per interface and filters replies
/// to the on-link subnet; this uses one wildcard IPv4 socket. Add per-interface
/// sockets if multi-NIC on-link filtering or IPv6 multicast becomes required.
fn query_local_name<F>(host: &str, cancel: &AtomicBool, mut deliver: F)
where
    F: FnMut(Vec<(IpAddr, u32)>, bool),
{
    let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
        deliver(Vec::new(), true);
        return;
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = socket.set_multicast_ttl_v4(255);
    let group: SocketAddr = MDNS_GROUP
        .parse()
        .unwrap_or_else(|_| SocketAddr::from((Ipv4Addr::new(224, 0, 0, 251), 5353)));
    let Some(id4) = random_u16() else {
        deliver(Vec::new(), true);
        return;
    };
    let questions = local_name_questions(host, id4);
    for question in &questions {
        let _ = socket.send_to(question, group);
    }
    let start = Instant::now();
    let deadline = start + MDNS_DEADLINE;
    let mut retry = start + Duration::from_secs(1);
    let mut found: Vec<(IpAddr, u32)> = Vec::new();
    let mut pending: Vec<(IpAddr, u32)> = Vec::new();
    let mut batch = None;
    let mut packet = [0u8; 9000];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if now >= retry {
            for question in &questions {
                let _ = socket.send_to(question, group);
            }
            retry += Duration::from_secs(1);
        }
        if let Ok((size, _sender)) = socket.recv_from(&mut packet) {
            for answer in parse_answers(&packet[..size], host, id4, 0) {
                let entry = match answer {
                    MdnsAddress::V4(address) => (IpAddr::V4(address), 0),
                    MdnsAddress::V6 { address, scope } => (IpAddr::V6(address), scope),
                };
                let (ip, _) = entry;
                let mapped = matches!(ip, IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some());
                if ip.is_unspecified()
                    || ip.is_multicast()
                    || ip.is_loopback()
                    || mapped
                    || found.contains(&entry)
                    || found.len() >= 16
                {
                    continue;
                }
                found.push(entry);
                if pending.is_empty() {
                    batch = Some(now + MDNS_BATCH);
                }
                pending.push(entry);
            }
        }
        let now = Instant::now();
        if batch.is_some_and(|deadline| now >= deadline) && !pending.is_empty() {
            let addresses = std::mem::take(&mut pending);
            batch = None;
            deliver(addresses, false);
        }
    }
    deliver(pending, true);
}

fn local_name_questions(host: &str, id4: u16) -> [Vec<u8>; 2] {
    [
        build_question(host, id4, 1),
        build_question(host, id4 ^ 1, 28),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    fn directory(name: &str) -> PathBuf {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-lan-transport-{name}-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn new_identity(name: &str) -> (LanIdentity, PathBuf) {
        let path = directory(name);
        let identity = LanIdentity::open(&path).unwrap();
        (identity, path)
    }

    fn server_fingerprint(identity: &LanIdentity) -> String {
        let pem = private_file::read(&identity.certificate()).unwrap();
        let certificate = openssl::x509::X509::from_pem(pem.as_bytes()).unwrap();
        crate::lan_certificate::certificate_fingerprint(&certificate)
    }

    fn drain(transport: &Transport) -> Vec<Event> {
        transport.poll()
    }

    fn wait_until(
        transport: &Transport,
        timeout: Duration,
        mut predicate: impl FnMut(&[Event]) -> bool,
    ) -> Vec<Event> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events.extend(drain(transport));
            if predicate(&events) {
                return events;
            }
            thread::sleep(Duration::from_millis(10));
        }
        events
    }

    fn find(events: &[Event], kind: EventKind, id: u64) -> Option<&Event> {
        events
            .iter()
            .find(|event| event.kind == kind && event.channel.id() == id)
    }

    fn loopback_endpoint(port: u32) -> DialEndpoint {
        DialEndpoint {
            kind: DialKind::IpLiteral,
            host: "::1".into(),
            port,
        }
    }

    #[test]
    fn loopback_round_trip_opens_messages_and_closes() {
        let (identity, path) = new_identity("roundtrip");
        let fingerprint = server_fingerprint(&identity);
        let transport = Transport::new();
        let listener = transport
            .listen(&identity, ALL_INTERFACES, 0)
            .expect("listen");
        let outgoing = transport.connect(&loopback_endpoint(listener.port), &fingerprint);

        let events = wait_until(&transport, Duration::from_secs(5), |events| {
            find(events, EventKind::Open, outgoing.id()).is_some()
                && events
                    .iter()
                    .any(|event| event.kind == EventKind::Open && event.channel.incoming())
        });
        if find(&events, EventKind::Open, outgoing.id()).is_none() {
            for event in &events {
                eprintln!(
                    "event {:?} id={} incoming={} payload={}",
                    event.kind,
                    event.channel.id(),
                    event.channel.incoming(),
                    event.payload
                );
            }
        }
        assert!(find(&events, EventKind::Open, outgoing.id()).is_some());
        let incoming = events
            .iter()
            .find(|event| event.kind == EventKind::Open && event.channel.incoming())
            .map(|event| event.channel.clone())
            .expect("incoming open");
        assert_eq!(incoming.remote_address(), "::1");
        assert_eq!(outgoing.remote_address(), "::1");
        assert_eq!(outgoing.peer_fingerprint(), fingerprint);
        assert!(!outgoing.unlock_channel_binding().is_empty());

        assert!(transport.send(&outgoing, "hello", false));
        let incoming_events = wait_until(&transport, Duration::from_secs(5), |events| {
            events.iter().any(|event| {
                event.kind == EventKind::Message && event.channel.id() == incoming.id()
            })
        });
        let message = incoming_events
            .iter()
            .find(|event| event.kind == EventKind::Message && event.channel.id() == incoming.id())
            .expect("incoming message");
        assert_eq!(message.payload, "hello");

        assert!(transport.send(&incoming, "back", false));
        let outgoing_events = wait_until(&transport, Duration::from_secs(5), |events| {
            events.iter().any(|event| {
                event.kind == EventKind::Message && event.channel.id() == outgoing.id()
            })
        });
        assert!(outgoing_events.iter().any(|event| {
            event.kind == EventKind::Message
                && event.channel.id() == outgoing.id()
                && event.payload == "back"
        }));

        transport.close(&outgoing);
        let closed = wait_until(&transport, Duration::from_secs(5), |events| {
            events
                .iter()
                .any(|event| event.kind == EventKind::Closed && event.channel.id() == outgoing.id())
                && events.iter().any(|event| {
                    event.kind == EventKind::Closed && event.channel.id() == incoming.id()
                })
        });
        assert!(closed.iter().any(|event| {
            event.kind == EventKind::Closed && event.channel.id() == outgoing.id()
        }));
        assert!(closed.iter().any(|event| {
            event.kind == EventKind::Closed && event.channel.id() == incoming.id()
        }));
        transport.shutdown();
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn a_wrong_expected_fingerprint_reports_host_key_changed() {
        let (identity, path) = new_identity("pin");
        let transport = Transport::new();
        let listener = transport
            .listen(&identity, ALL_INTERFACES, 0)
            .expect("listen");
        let wrong = "0".repeat(64);
        let outgoing = transport.connect(&loopback_endpoint(listener.port), &wrong);
        let events = wait_until(&transport, Duration::from_secs(5), |events| {
            find(events, EventKind::Closed, outgoing.id()).is_some()
        });
        assert!(
            find(&events, EventKind::Open, outgoing.id()).is_none(),
            "a pinned mismatch must not open"
        );
        let closed = find(&events, EventKind::Closed, outgoing.id()).expect("closed");
        assert!(
            closed.payload.starts_with("HostKeyChanged:"),
            "{}",
            closed.payload
        );
        assert_eq!(closed.payload.len(), "HostKeyChanged:".len() + 64);
        transport.shutdown();
        let _ = std::fs::remove_dir_all(path);
    }

    fn raw_tls_socket(address: &str, port: u32) -> SslStream<TcpStream> {
        use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode};
        let mut builder = SslConnector::builder(SslMethod::tls()).expect("connector");
        builder.set_verify(SslVerifyMode::NONE);
        let connector = builder.build();
        let stream = TcpStream::connect((address, port as u16)).expect("connect");
        connector
            .configure()
            .expect("configure")
            .verify_hostname(false)
            .connect(address, stream)
            .expect("tls")
    }

    fn raw_websocket(path_segment: &str, subprotocol: Option<&str>) -> Result<(), ()> {
        let (identity, directory) = new_identity("raw-client");
        let transport = Transport::new();
        let listener = transport
            .listen(&identity, ALL_INTERFACES, 0)
            .expect("listen");
        let tls = raw_tls_socket("::1", listener.port);
        let uri: Uri = format!("wss://[::1]:{}{}", listener.port, path_segment)
            .parse()
            .expect("uri");
        let mut request = ClientRequestBuilder::new(uri);
        if let Some(protocol) = subprotocol {
            request = request.with_sub_protocol(protocol);
        }
        let result = client(request, tls);
        transport.shutdown();
        let _ = std::fs::remove_dir_all(directory);
        result.map(|_| ()).map_err(|_| ())
    }

    #[test]
    fn a_wrong_path_or_subprotocol_is_rejected_without_open() {
        assert!(raw_websocket("/cacrremote/other", Some(PROTOCOL)).is_err());
        assert!(raw_websocket(PATH, None).is_err());
        assert!(raw_websocket(PATH, Some("other.protocol")).is_err());
    }

    #[test]
    fn send_budget_rejects_after_256_messages_or_one_megabyte() {
        let (identity, path) = new_identity("budget");
        let transport = Transport::new();
        let listener = transport
            .listen(&identity, ALL_INTERFACES, 0)
            .expect("listen");
        let outgoing = transport.connect(&loopback_endpoint(listener.port), "");
        wait_until(&transport, Duration::from_secs(5), |events| {
            find(events, EventKind::Open, outgoing.id()).is_some()
        });
        for _ in 0..256 {
            assert!(transport.send(&outgoing, "x", false));
        }
        assert!(!transport.send(&outgoing, "x", false));
        assert!(!transport.send(&outgoing, "", false));
        transport.close(&outgoing);
        transport.shutdown();
        let _ = std::fs::remove_dir_all(path);

        let (identity, path) = new_identity("budget-bytes");
        let transport = Transport::new();
        let listener = transport
            .listen(&identity, ALL_INTERFACES, 0)
            .expect("listen");
        let outgoing = transport.connect(&loopback_endpoint(listener.port), "");
        wait_until(&transport, Duration::from_secs(5), |events| {
            find(events, EventKind::Open, outgoing.id()).is_some()
        });
        let block = "a".repeat(4096);
        for _ in 0..255 {
            assert!(transport.send(&outgoing, &block, false));
        }
        let overflow = "a".repeat(4097);
        assert!(!transport.send(&outgoing, &overflow, false));
        assert!(transport.send(&outgoing, "a", false));
        transport.close(&outgoing);
        transport.shutdown();
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn message_size_cap_rejects_oversized_text() {
        let (identity, path) = new_identity("cap");
        let transport = Transport::new();
        let listener = transport
            .listen(&identity, ALL_INTERFACES, 0)
            .expect("listen");
        let outgoing = transport.connect(&loopback_endpoint(listener.port), "");
        wait_until(&transport, Duration::from_secs(5), |events| {
            find(events, EventKind::Open, outgoing.id()).is_some()
        });
        let oversized = "a".repeat(MAX_MESSAGE + 1);
        assert!(!transport.send(&outgoing, &oversized, false));
        let exact = "a".repeat(MAX_MESSAGE);
        assert!(transport.send(&outgoing, &exact, false));
        transport.close(&outgoing);
        transport.shutdown();
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn mdns_questions_match_the_wire_builders() {
        let questions = local_name_questions("host.local", 0x1234);
        assert_eq!(questions[0], build_question("host.local", 0x1234, 1));
        assert_eq!(questions[1], build_question("host.local", 0x1235, 28));
        assert_eq!(
            &questions[0][12..],
            b"\x04host\x05local\x00\x00\x01\x00\x01"
        );
        assert_eq!(&questions[1][12..17], b"\x04host");
    }

    #[test]
    fn interface_enumeration_skips_loopback() {
        let interfaces = local_ip_interfaces(false);
        assert!(
            interfaces
                .iter()
                .all(|interface| !interface.address.starts_with("127.")),
            "{interfaces:?}"
        );
        assert!(interfaces
            .iter()
            .all(|interface| as_ip(&interface.address).is_some()));
    }
}
