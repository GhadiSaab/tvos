//! Which DNS servers /run/dns/resolv.conf lists (decision 0051).
//!
//! - A link's own: the ones typed for it in Settings, which replace the
//!   network's; else its DHCPv4 server's, then those its IPv6 router
//!   announces (RFC 8106, ra.rs) for as long as it says.
//! - Of the links, Ethernet's, then Wi-Fi's.
//! - A connected VPN's come before all of these; its kill switch blocks
//!   them (decision 0032).
//! - Tailscale, signed in with MagicDNS on, puts its resolver before the
//!   links' and the tailnet's domain in `search` (decision 0059): it
//!   answers the tailnet's names, and the links' servers the rest.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};
use matte_ipc::LinkKind;

/// glibc reads this many `nameserver` lines (MAXNS).
pub const MAXNS: usize = 3;

/// A server that doesn't answer costs 2 s before the next is asked, not 5;
/// each is asked twice. No `rotate`: the order is the priority.
const OPTIONS: &str = "options timeout:2 attempts:2\n";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nameserver {
    pub addr: IpAddr,
    /// The link a link-local IPv6 address is on (its scope).
    pub scope: Option<String>,
}

impl Nameserver {
    fn on(addr: IpAddr, link: &str) -> Self {
        let local = matches!(addr, IpAddr::V6(a) if a.is_unicast_link_local());
        Self {
            addr,
            scope: local.then(|| link.to_string()),
        }
    }
}

impl std::fmt::Display for Nameserver {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.scope {
            Some(link) => write!(f, "{}%{link}", self.addr),
            None => write!(f, "{}", self.addr),
        }
    }
}

/// Tailscale's resolver (MagicDNS).
pub const MAGIC_DNS: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 100);

/// resolv.conf's text; `search`: a domain short names are tried in.
pub fn resolv_conf(servers: &[Nameserver], search: Option<&str>) -> String {
    if servers.is_empty() {
        return String::new();
    }
    let mut text: String = search.map(|d| format!("search {d}\n")).unwrap_or_default();
    for s in servers.iter().take(MAXNS) {
        text.push_str(&format!("nameserver {s}\n"));
    }
    text.push_str(OPTIONS);
    text
}

#[derive(Debug)]
struct Link {
    name: String,
    kind: LinkKind,
    /// Its DHCPv4 lease's servers; `None` without a lease.
    lease: Option<Vec<Ipv4Addr>>,
    /// Announced by its router, until when (`None`: while the link is up).
    announced: Vec<(Ipv6Addr, Option<Instant>)>,
}

impl Link {
    fn connected(&self) -> bool {
        self.lease.is_some() || !self.announced.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct Resolvers {
    links: Vec<Link>,
    /// Typed in Settings, per link.
    manual: BTreeMap<String, Vec<IpAddr>>,
    vpn: Vec<Ipv4Addr>,
    /// The kill switch keeps the links' from being used.
    blocked: bool,
    /// Tailscale's MagicDNS is on, for this tailnet domain.
    magic: Option<String>,
}

impl Resolvers {
    fn link(&mut self, name: &str, kind: LinkKind) -> &mut Link {
        match self.links.iter().position(|l| l.name == name) {
            Some(i) => &mut self.links[i],
            None => {
                self.links.push(Link {
                    name: name.into(),
                    kind,
                    lease: None,
                    announced: Vec::new(),
                });
                self.links.last_mut().unwrap()
            }
        }
    }

    fn tidy(&mut self) {
        self.links.retain(Link::connected);
    }

    /// A link's lease, with its servers, or none any more.
    pub fn set_lease(&mut self, name: &str, kind: LinkKind, servers: Option<Vec<Ipv4Addr>>) {
        self.link(name, kind).lease = servers;
        self.tidy();
    }

    /// A router advertisement's RDNSS option: `servers` for `lifetime`
    /// seconds (0: no longer, `u32::MAX`: while the link is up). Returns
    /// whether that changes anything.
    pub fn announce(
        &mut self,
        name: &str,
        kind: LinkKind,
        servers: &[Ipv6Addr],
        lifetime: u32,
        now: Instant,
    ) -> bool {
        let until = (lifetime != u32::MAX).then(|| now + Duration::from_secs(lifetime.into()));
        let link = self.link(name, kind);
        let before = link.announced.clone();
        for s in servers {
            match link.announced.iter().position(|(a, _)| a == s) {
                Some(i) if lifetime == 0 => {
                    link.announced.remove(i);
                }
                Some(i) => link.announced[i].1 = until,
                None if lifetime > 0 && link.announced.len() < MAXNS => {
                    link.announced.push((*s, until))
                }
                None => {}
            }
        }
        // Only what is in use counts: not a lifetime renewed.
        let changed = link
            .announced
            .iter()
            .map(|a| a.0)
            .ne(before.iter().map(|a| a.0));
        self.tidy();
        changed
    }

    /// The link is down: what its router announced no longer holds.
    pub fn forget_announced(&mut self, name: &str) -> bool {
        let Some(l) = self.links.iter_mut().find(|l| l.name == name) else {
            return false;
        };
        let had = !l.announced.is_empty();
        l.announced.clear();
        self.tidy();
        had
    }

    /// Drops what has outlived its lifetime; whether anything did.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for l in &mut self.links {
            let before = l.announced.len();
            l.announced
                .retain(|(_, until)| until.is_none_or(|u| u > now));
            changed |= l.announced.len() != before;
        }
        self.tidy();
        changed
    }

    /// When something announced runs out next.
    pub fn next_expiry(&self) -> Option<Instant> {
        self.links
            .iter()
            .flat_map(|l| l.announced.iter().filter_map(|a| a.1))
            .min()
    }

    pub fn set_manual(&mut self, manual: BTreeMap<String, Vec<IpAddr>>) -> bool {
        let changed = self.manual != manual;
        self.manual = manual;
        changed
    }

    /// The VPN's servers, if any; without them, whether the links' are kept
    /// from being used.
    pub fn set_vpn(&mut self, servers: Vec<Ipv4Addr>, blocked: bool) -> bool {
        let changed = self.vpn != servers || self.blocked != blocked;
        self.vpn = servers;
        self.blocked = blocked;
        changed
    }

    /// MagicDNS on, for this tailnet domain, or off.
    pub fn set_magic(&mut self, domain: Option<String>) -> bool {
        let changed = self.magic != domain;
        self.magic = domain;
        changed
    }

    /// The domain short names are tried in: the tailnet's, while its
    /// resolver is used.
    pub fn search(&self) -> Option<&str> {
        self.magic
            .as_deref()
            .filter(|_| self.vpn.is_empty() && !self.blocked)
    }

    pub fn announced(&self, name: &str) -> Vec<Nameserver> {
        self.links
            .iter()
            .filter(|l| l.name == name)
            .flat_map(|l| l.announced.iter().map(|a| Nameserver::on(a.0.into(), name)))
            .collect()
    }

    pub fn manual(&self, name: &str) -> Vec<Nameserver> {
        self.manual
            .get(name)
            .into_iter()
            .flatten()
            .map(|a| Nameserver::on(*a, name))
            .collect()
    }

    /// One link's: typed, or the network's.
    fn of(&self, l: &Link) -> Vec<Nameserver> {
        if let Some(m) = self.manual.get(&l.name).filter(|m| !m.is_empty()) {
            return m
                .iter()
                .take(MAXNS)
                .map(|a| Nameserver::on(*a, &l.name))
                .collect();
        }
        let v6: Vec<IpAddr> = l.announced.iter().map(|a| a.0.into()).collect();
        // The router's are another way to names, should the DHCP server's
        // fail: one place is kept for them.
        let room = if v6.is_empty() { MAXNS } else { MAXNS - 1 };
        let mut all: Vec<IpAddr> = l
            .lease
            .iter()
            .flatten()
            .take(room)
            .map(|&a| a.into())
            .collect();
        for a in v6 {
            if !all.contains(&a) {
                all.push(a);
            }
        }
        all.truncate(MAXNS);
        all.into_iter()
            .map(|a| Nameserver::on(a, &l.name))
            .collect()
    }

    /// The links': Ethernet's, then Wi-Fi's.
    pub fn link_servers(&self) -> Vec<Nameserver> {
        let all: Vec<(LinkKind, Vec<Nameserver>)> = self
            .links
            .iter()
            .map(|l| (l.kind, self.of(l)))
            .filter(|(_, s)| !s.is_empty())
            .collect();
        all.iter()
            .find(|(k, _)| *k == LinkKind::Ethernet)
            .or(all.first())
            .map(|(_, s)| s.clone())
            .unwrap_or_default()
    }

    /// The ones to use: the VPN's, else (unless its kill switch blocks
    /// them) the links'.
    pub fn servers(&self) -> Vec<Nameserver> {
        if !self.vpn.is_empty() {
            return self
                .vpn
                .iter()
                .map(|&a| Nameserver {
                    addr: a.into(),
                    scope: None,
                })
                .collect();
        }
        if self.blocked {
            return Vec::new();
        }
        let mut all = self.link_servers();
        if self.magic.is_some() {
            all.insert(
                0,
                Nameserver {
                    addr: MAGIC_DNS.into(),
                    scope: None,
                },
            );
            all.truncate(MAXNS);
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }
    fn v6(s: &str) -> Ipv6Addr {
        s.parse().unwrap()
    }
    fn list(r: &Resolvers) -> Vec<String> {
        r.servers().iter().map(|s| s.to_string()).collect()
    }
    fn manual(name: &str, servers: &[&str]) -> BTreeMap<String, Vec<IpAddr>> {
        [(
            name.into(),
            servers.iter().map(|s| s.parse().unwrap()).collect(),
        )]
        .into()
    }

    #[test]
    fn vpn_then_typed_then_dhcp_and_the_router() {
        let now = Instant::now();
        let mut r = Resolvers::default();
        r.set_lease("eth0", LinkKind::Ethernet, Some(vec![v4("192.168.1.2")]));
        assert_eq!(list(&r), ["192.168.1.2"]);
        assert!(r.announce("eth0", LinkKind::Ethernet, &[v6("2a01:cb00::1")], 600, now));
        assert_eq!(list(&r), ["192.168.1.2", "2a01:cb00::1"], "after DHCP's");
        assert!(r.set_manual(manual("eth0", &["1.1.1.1", "2606:4700:4700::1111"])));
        assert_eq!(list(&r), ["1.1.1.1", "2606:4700:4700::1111"], "instead");
        r.set_vpn(vec![v4("10.9.0.1")], false);
        assert_eq!(list(&r), ["10.9.0.1"], "the VPN's first");
        r.set_vpn(vec![], true);
        assert!(list(&r).is_empty(), "the kill switch blocks them");
        r.set_vpn(vec![], false);
        r.set_manual(BTreeMap::new());
        assert_eq!(list(&r), ["192.168.1.2", "2a01:cb00::1"], "Automatic again");
    }

    #[test]
    fn ethernet_then_wifi() {
        let mut r = Resolvers::default();
        r.set_lease("wlan0", LinkKind::Wifi, Some(vec![v4("192.168.1.1")]));
        r.set_lease("eth0", LinkKind::Ethernet, Some(vec![v4("192.168.2.1")]));
        assert_eq!(list(&r), ["192.168.2.1"]);
        // Typed for Wi-Fi: used while Wi-Fi is the link used.
        r.set_manual(manual("wlan0", &["9.9.9.9"]));
        assert_eq!(list(&r), ["192.168.2.1"]);
        r.set_lease("eth0", LinkKind::Ethernet, None);
        assert_eq!(list(&r), ["9.9.9.9"]);
    }

    #[test]
    fn typed_ones_need_the_link_connected() {
        let mut r = Resolvers::default();
        r.set_manual(manual("eth0", &["1.1.1.1"]));
        assert!(list(&r).is_empty(), "no cable");
        r.set_lease("eth0", LinkKind::Ethernet, Some(vec![]));
        assert_eq!(list(&r), ["1.1.1.1"], "also when DHCP gives none");
    }

    #[test]
    fn the_router_keeps_a_place() {
        let mut r = Resolvers::default();
        let three = ["10.0.0.1", "10.0.0.2", "10.0.0.3"].map(v4).to_vec();
        r.set_lease("eth0", LinkKind::Ethernet, Some(three));
        assert_eq!(list(&r).len(), 3);
        r.announce(
            "eth0",
            LinkKind::Ethernet,
            &[v6("fe80::1")],
            600,
            Instant::now(),
        );
        assert_eq!(list(&r), ["10.0.0.1", "10.0.0.2", "fe80::1%eth0"]);
    }

    #[test]
    fn announced_servers_run_out() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut r = Resolvers::default();
        let (a, b) = (v6("fe80::1"), v6("2001:db8::53"));
        assert!(r.announce("eth0", LinkKind::Ethernet, &[a, b], 300, t0));
        assert_eq!(r.next_expiry(), Some(t0 + s(300)));
        assert_eq!(list(&r), ["fe80::1%eth0", "2001:db8::53"], "IPv6 only");
        // Announced again: for longer, nothing else changes.
        assert!(!r.announce("eth0", LinkKind::Ethernet, &[a], 600, t0 + s(200)));
        assert!(!r.expire(t0 + s(299)));
        assert!(r.expire(t0 + s(300)));
        assert_eq!(list(&r), ["fe80::1%eth0"], "b ran out");
        assert_eq!(r.next_expiry(), Some(t0 + s(800)));
        // Lifetime 0: no longer.
        assert!(r.announce("eth0", LinkKind::Ethernet, &[a], 0, t0 + s(300)));
        assert!(list(&r).is_empty());
        assert_eq!(r.next_expiry(), None);
        // Infinite: until the link goes down.
        r.announce("eth0", LinkKind::Ethernet, &[b], u32::MAX, t0);
        assert_eq!(r.next_expiry(), None);
        assert!(!r.expire(t0 + s(1 << 30)));
        assert!(r.forget_announced("eth0"));
        assert!(list(&r).is_empty());
    }

    #[test]
    fn the_file() {
        assert_eq!(resolv_conf(&[], None), "", "blocked: none");
        let ns = |a: &str, l| Nameserver::on(a.parse().unwrap(), l);
        let servers = [
            ns("192.168.1.1", "eth0"),
            ns("fe80::1", "eth0"),
            ns("2001:db8::1", "eth0"),
            ns("2001:db8::2", "eth0"),
        ];
        assert_eq!(
            resolv_conf(&servers, None),
            "nameserver 192.168.1.1\nnameserver fe80::1%eth0\nnameserver 2001:db8::1\n\
             options timeout:2 attempts:2\n"
        );
    }

    #[test]
    fn magic_dns_before_the_links() {
        let mut r = Resolvers::default();
        r.set_lease(
            "eth0",
            LinkKind::Ethernet,
            Some(vec![
                v4("192.168.1.1"),
                v4("192.168.1.2"),
                v4("192.168.1.3"),
            ]),
        );
        assert!(r.set_magic(Some("tail1.ts.net".into())));
        assert!(!r.set_magic(Some("tail1.ts.net".into())));
        assert_eq!(list(&r), ["100.100.100.100", "192.168.1.1", "192.168.1.2"]);
        assert_eq!(r.search(), Some("tail1.ts.net"));
        assert_eq!(
            resolv_conf(&r.servers(), r.search()),
            "search tail1.ts.net\nnameserver 100.100.100.100\nnameserver 192.168.1.1\n\
             nameserver 192.168.1.2\noptions timeout:2 attempts:2\n"
        );
        // A WireGuard tunnel's servers, or its kill switch, win.
        r.set_vpn(vec![v4("10.0.0.53")], false);
        assert_eq!(
            (list(&r), r.search()),
            (vec!["10.0.0.53".to_string()], None)
        );
        r.set_vpn(vec![], true);
        assert_eq!((list(&r).len(), r.search()), (0, None));
        r.set_vpn(vec![], false);
        assert!(r.set_magic(None));
        assert_eq!(list(&r), ["192.168.1.1", "192.168.1.2", "192.168.1.3"]);
    }
}
