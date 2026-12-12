//! Drives a real tailscaled as netd will: starts it, asks to sign in,
//! follows its events, prints the status once connected.
//!   cargo run -p matte-tailscale --example drive -- <socket> [control URL]
//! `.dev/tailscale-spike.sh` runs it against Headscale (CLIENT=...).

use matte_tailscale::{Client, Prefs, State};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let socket = args.next().ok_or("usage: drive <socket> [control URL]")?;
    let c = Client::new(socket);

    let mut prefs = Prefs::new("matte");
    prefs.control_url = args.next().unwrap_or_default();
    let watch = c.watch()?;
    c.start(&prefs)?;
    for n in watch {
        let n = n?;
        if let Some(url) = &n.browse_to_url {
            println!("sign in at: {url}");
        }
        if let Some(e) = &n.err_message {
            println!("error: {e}");
        }
        match n.state {
            Some(State::NeedsLogin) => c.login()?,
            Some(State::Running) => break,
            Some(s) => println!("state: {s:?}"),
            None => {}
        }
    }

    let s = c.status()?;
    println!("state: {:?}", s.backend_state);
    if let Some(u) = s.account() {
        println!("account: {}", u.login_name);
    }
    if let Some(t) = &s.current_tailnet {
        println!("tailnet: {} (MagicDNS {})", t.name, t.magic_dns_suffix);
    }
    println!("addresses: {:?}", s.tailscale_ips);
    for p in s.peers() {
        let online = if p.online { "online" } else { "offline" };
        println!("device: {} {:?} {online}", p.host_name, p.tailscale_ips);
    }
    Ok(())
}
