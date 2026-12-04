// SPDX-License-Identifier: MPL-2.0
//! Every socket the installer opens, to the car or to the activation service.
//!
//! A computer leaves [`Networks`] unset: the car is on the ENET cable or the
//! adapter's Wi-Fi, the activation service on whatever has internet, and the
//! system's routes pick. A phone cannot rely on that. A Wi-Fi ENET adapter
//! gives no internet, so Android may keep mobile data as its default network
//! and send car traffic there, or make the adapter's Wi-Fi the default and
//! lose the internet. The phone app therefore passes both networks' handles
//! (`android.net.Network.getNetworkHandle()`): car sockets are tied to the
//! adapter's Wi-Fi and the activation service's to mobile data, with its
//! name resolved there too.
//!
//! On iOS the handles are interface indexes (`if_nametoindex`): car sockets
//! are bound to the adapter's Wi-Fi or the USB Ethernet cable with
//! `IP_BOUND_IF`. iOS keeps its default route on mobile data while the Wi-Fi
//! has no internet, so the activation service needs no handle there.

use std::{
    io,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::RwLock,
};
use tokio::net::{TcpSocket, TcpStream};

/// The networks to use on a phone; everything unset on a computer.
#[derive(Clone, Debug, Default)]
pub struct Networks {
    /// The network the car is on (the Wi-Fi ENET adapter's Wi-Fi, or the ENET
    /// cable on a USB Ethernet adapter). `None` with `car_addresses` set: the
    /// phone shares its Ethernet with the cable (tethering), which is no
    /// network of Android's, so sockets follow the routing table, which
    /// reaches the shared subnet.
    pub car: Option<u64>,
    /// That network's own IPv4 addresses and netmasks. When set, they replace
    /// the interface list for the gateway search and the head-unit search,
    /// which then never look at mobile data's addresses.
    pub car_addresses: Option<Vec<(Ipv4Addr, Ipv4Addr)>>,
    /// A network with internet (mobile data), for the activation service.
    pub internet: Option<u64>,
}

static NETWORKS: RwLock<Networks> = RwLock::new(Networks {
    car: None,
    car_addresses: None,
    internet: None,
});

/// Sets the networks for every socket opened from now on.
pub fn configure(networks: Networks) {
    *NETWORKS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = networks;
}

/// Whether a phone configured the car's network (the phone app always does).
pub fn is_phone() -> bool {
    phone(&networks())
}

fn phone(networks: &Networks) -> bool {
    networks.car.is_some() || networks.car_addresses.is_some()
}

fn networks() -> Networks {
    NETWORKS
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The local IPv4 addresses and netmasks the car can be reached from: the car
/// network's when configured, else every up interface's, link-local included.
pub fn local_addresses() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    if let Some(addresses) = networks().car_addresses {
        return addresses;
    }
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|interface| interface.oper_status != if_addrs::IfOperStatus::Down)
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(v4) => Some((v4.ip, v4.netmask)),
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect()
}

/// A TCP connection to the car. Callers bound the wait.
pub async fn car_tcp(target: SocketAddr) -> io::Result<TcpStream> {
    let cfg = networks();
    if phone(&cfg) && !allowed_car(target, &cfg) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    tcp(target, cfg.car).await
}

fn allowed_car(target: SocketAddr, cfg: &Networks) -> bool {
    let std::net::IpAddr::V4(ip) = target.ip() else {
        return false;
    };
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
        return false;
    }
    cfg.car_addresses.as_ref().is_some_and(|locals| {
        locals.iter().any(|(local, mask)| {
            let mask = u32::from(*mask);
            u32::from(ip) & mask == u32::from(*local) & mask
                && ip != *local
                && u32::from(ip) & !mask != !mask
                && u32::from(ip) & !mask != 0
        })
    })
}

/// A UDP socket from `local` (unspecified: the system picks) on the car's
/// network, with broadcasts allowed.
pub fn car_udp(local: Ipv4Addr) -> io::Result<UdpSocket> {
    let socket = UdpSocket::bind((local, 0))?;
    socket.set_broadcast(true)?;
    tie(&socket, networks().car)?;
    Ok(socket)
}

/// A TCP connection to `host:port` on the internet, its name resolved on the
/// same network. Callers bound the wait.
pub async fn internet_tcp(host: &str, port: u16) -> io::Result<TcpStream> {
    let cfg = networks();
    if phone(&cfg) && (host != "pretzel.bavarian-aa.uk" || port != 8443) {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    match internet_tcp_on(host, port, cfg.internet).await {
        Ok(stream) => Ok(stream),
        // Over tethered Ethernet (`car` is None), Android's default network is
        // the phone's own internet (Wi-Fi or cellular), never a car Wi-Fi:
        // fall back to it if the selected handle failed DNS or connect.
        Err(_) if cfg.internet.is_some() && cfg.car.is_none() => {
            internet_tcp_on(host, port, None).await
        }
        Err(error) => Err(error),
    }
}

async fn internet_tcp_on(host: &str, port: u16, network: Option<u64>) -> io::Result<TcpStream> {
    let addresses = resolve(host, port, network).await?;
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the name has no address");
    for address in addresses {
        match tcp(address, network).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

async fn tcp(target: SocketAddr, network: Option<u64>) -> io::Result<TcpStream> {
    let socket = if target.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    tie(&socket, network)?;
    socket.connect(target).await
}

#[cfg(not(target_os = "android"))]
async fn resolve(host: &str, port: u16, _network: Option<u64>) -> io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host, port)).await?.collect())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn tie<S>(_socket: &S, _network: Option<u64>) -> io::Result<()> {
    Ok(())
}

#[cfg(target_os = "ios")]
fn tie<S: std::os::fd::AsRawFd>(socket: &S, network: Option<u64>) -> io::Result<()> {
    match network {
        Some(index) => ios::tie(index, socket.as_raw_fd()),
        None => Ok(()),
    }
}

/// iOS: a socket leaves through one interface only (`IP_BOUND_IF`, or
/// `IPV6_BOUND_IF` for an IPv6 socket), so the routing table cannot send car
/// traffic over mobile data.
#[cfg(target_os = "ios")]
mod ios {
    use std::{
        ffi::{c_int, c_uint, c_void},
        io,
    };

    pub fn tie(index: u64, fd: c_int) -> io::Result<()> {
        let index = c_uint::try_from(index)
            .ok()
            .filter(|index| *index != 0)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let set = |level: c_int, option: c_int| {
            // SAFETY: `fd` is an open socket owned by the caller for this
            // call; the value is a c_uint of the size passed.
            unsafe {
                libc::setsockopt(
                    fd,
                    level,
                    option,
                    (&index as *const c_uint).cast::<c_void>(),
                    size_of::<c_uint>() as libc::socklen_t,
                )
            }
        };
        if set(libc::IPPROTO_IP, libc::IP_BOUND_IF) == 0
            || set(libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF) == 0
        {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(target_os = "android")]
async fn resolve(host: &str, port: u16, network: Option<u64>) -> io::Result<Vec<SocketAddr>> {
    let Some(network) = network else {
        return Ok(tokio::net::lookup_host((host, port)).await?.collect());
    };
    let host = host.to_owned();
    tokio::task::spawn_blocking(move || android::resolve(network, &host, port))
        .await
        .map_err(io::Error::other)?
}

#[cfg(target_os = "android")]
fn tie<S: std::os::fd::AsRawFd>(socket: &S, network: Option<u64>) -> io::Result<()> {
    match network {
        Some(network) => android::tie(network, socket.as_raw_fd()),
        None => Ok(()),
    }
}

/// libandroid's network calls, in the NDK since API 23.
#[cfg(target_os = "android")]
mod android {
    use std::{
        ffi::{CStr, CString, c_char, c_int},
        io,
        net::{IpAddr, SocketAddr},
        ptr,
    };

    #[link(name = "android")]
    unsafe extern "C" {
        fn android_setsocknetwork(network: u64, fd: c_int) -> c_int;
        fn android_getaddrinfofornetwork(
            network: u64,
            node: *const c_char,
            service: *const c_char,
            hints: *const libc::addrinfo,
            result: *mut *mut libc::addrinfo,
        ) -> c_int;
    }

    pub fn tie(network: u64, fd: c_int) -> io::Result<()> {
        // SAFETY: `fd` is an open socket owned by the caller for this call.
        if unsafe { android_setsocknetwork(network, fd) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn resolve(network: u64, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let node = CString::new(host).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: a zeroed addrinfo is the documented empty hints value.
        let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
        hints.ai_family = libc::AF_UNSPEC;
        hints.ai_socktype = libc::SOCK_STREAM;
        let mut list: *mut libc::addrinfo = ptr::null_mut();
        // SAFETY: valid C strings and hints; `list` receives an allocation
        // freed below with freeaddrinfo.
        let status = unsafe {
            android_getaddrinfofornetwork(network, node.as_ptr(), ptr::null(), &hints, &mut list)
        };
        if status != 0 {
            // SAFETY: gai_strerror returns a static string.
            let text = unsafe { CStr::from_ptr(libc::gai_strerror(status)) };
            return Err(io::Error::other(format!(
                "name lookup failed: {}",
                text.to_string_lossy()
            )));
        }
        let mut found = Vec::new();
        let mut entry = list;
        while !entry.is_null() {
            // SAFETY: entries of the list getaddrinfo returned, read before
            // it is freed; the address length is checked against its family.
            unsafe {
                let info = &*entry;
                let address = info.ai_addr;
                if !address.is_null() {
                    match (*address).sa_family as c_int {
                        libc::AF_INET
                            if info.ai_addrlen as usize >= size_of::<libc::sockaddr_in>() =>
                        {
                            let v4 = &*(address as *const libc::sockaddr_in);
                            let ip = u32::from_be(v4.sin_addr.s_addr);
                            found.push(SocketAddr::new(IpAddr::from(ip.to_be_bytes()), port));
                        }
                        libc::AF_INET6
                            if info.ai_addrlen as usize >= size_of::<libc::sockaddr_in6>() =>
                        {
                            let v6 = &*(address as *const libc::sockaddr_in6);
                            found.push(SocketAddr::new(IpAddr::from(v6.sin6_addr.s6_addr), port));
                        }
                        _ => {}
                    }
                }
                entry = info.ai_next;
            }
        }
        // SAFETY: `list` came from getaddrinfo and is freed once.
        unsafe { libc::freeaddrinfo(list) };
        // IPv4 first: mobile networks often have both.
        found.sort_by_key(|address| !address.is_ipv4());
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_route_policy_rejects_other_networks_and_local_services() {
        let cfg = Networks {
            car_addresses: Some(vec![(
                Ipv4Addr::new(192, 168, 16, 2),
                Ipv4Addr::new(255, 255, 255, 0),
            )]),
            ..Networks::default()
        };
        let allowed = |ip: &str| allowed_car(format!("{ip}:22").parse().unwrap(), &cfg);
        assert!(allowed("192.168.16.119"));
        for host in [
            "127.0.0.1",
            "192.168.16.2",
            "192.168.16.255",
            "192.168.16.0",
            "192.168.17.1",
            "8.8.8.8",
        ] {
            assert!(!allowed(host), "{host}");
        }
    }

    #[test]
    fn shared_ethernet_is_a_phone_without_a_network() {
        assert!(!phone(&Networks::default()));
        assert!(phone(&Networks {
            car: Some(7),
            ..Networks::default()
        }));
        assert!(phone(&Networks {
            car_addresses: Some(vec![(
                Ipv4Addr::new(192, 168, 49, 1),
                Ipv4Addr::new(255, 255, 255, 0)
            )]),
            ..Networks::default()
        }));
    }

    #[tokio::test]
    async fn sockets_open_without_networks_configured() {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        car_tcp(address).await.unwrap();
        internet_tcp("127.0.0.1", address.port()).await.unwrap();
        let udp = car_udp(Ipv4Addr::LOCALHOST).unwrap();
        assert!(udp.broadcast().unwrap());
    }
}
