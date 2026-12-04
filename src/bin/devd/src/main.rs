//! tvos-devd: device hotplug.
//!
//! Listens to kernel uevents on netlink. Every USB device is accepted: the
//! kernel binds whichever built-in driver fits (keyboards, game
//! controllers, drives, network adapters, the CEC adapter), and devd tells
//! subscribers what was plugged in (decision 0005).
//!
//! It owns storage (see `storage.rs`): with `--manage`, drives that aren't
//! part of the system are mounted as `policy/storage.toml` says and
//! published to subscribers as a volume list. Without it (development) it
//! only reports.

mod hdmi;
mod storage;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tvos_ipc::*;
use tvos_policy::{HdmiPolicy, StoragePolicy};

#[derive(Default)]
struct Inventory {
    volumes: Vec<Volume>,
    inputs: Vec<HdmiInput>,
}

impl Inventory {
    fn snapshots(&self) -> [DevEvent; 2] {
        [
            DevEvent::Volumes {
                volumes: self.volumes.clone(),
            },
            DevEvent::HdmiInputs {
                inputs: self.inputs.clone(),
            },
        ]
    }

    fn update_inputs(&mut self, subs: &Publisher, inputs: Vec<HdmiInput>) {
        if self.inputs == inputs {
            return;
        }
        log::info!(
            "HDMI inputs: {}",
            inputs
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        self.inputs = inputs;
        subs.publish(&DevEvent::HdmiInputs {
            inputs: self.inputs.clone(),
        });
    }

    fn update_volumes(&mut self, subs: &Publisher, volumes: Vec<Volume>) {
        self.volumes = volumes;
        subs.publish(&DevEvent::Volumes {
            volumes: self.volumes.clone(),
        });
    }
}

/// Interface classes from a device's `descriptors` sysfs file (the device
/// descriptor followed by its configuration descriptors). The kernel reads
/// these before the device is authorized, so they can be checked first.
pub fn interface_classes(desc: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i + 2 <= desc.len() {
        let len = desc[i] as usize;
        if len < 2 {
            break;
        }
        // INTERFACE descriptor: bInterfaceClass at offset 5.
        if desc[i + 1] == 4 && len >= 9 && i + 5 < desc.len() {
            let c = format!("{:02x}", desc[i + 5]);
            if !out.contains(&c) {
                out.push(c);
            }
        }
        i += len;
    }
    out
}

/// Parse a uevent datagram: "action@devpath\0KEY=VALUE\0...".
pub fn parse_uevent(buf: &[u8]) -> Option<HashMap<String, String>> {
    let mut parts = buf.split(|&b| b == 0).filter(|p| !p.is_empty());
    let head = std::str::from_utf8(parts.next()?).ok()?;
    if !head.contains('@') {
        return None; // libudev-formatted messages; we only read the kernel's
    }
    let mut map = HashMap::new();
    for p in parts {
        if let Some((k, v)) = std::str::from_utf8(p).ok()?.split_once('=') {
            map.insert(k.to_string(), v.to_string());
        }
    }
    Some(map)
}

/// "PRODUCT=46d/c52b/1201" -> ("046d", "c52b")
fn ids_from_product(p: &str) -> Option<(String, String)> {
    let mut it = p.split('/');
    let v = u16::from_str_radix(it.next()?, 16).ok()?;
    let d = u16::from_str_radix(it.next()?, 16).ok()?;
    Some((format!("{v:04x}"), format!("{d:04x}")))
}

fn read(path: &Path, file: &str) -> Option<String> {
    std::fs::read_to_string(path.join(file)).ok().map(|s| s.trim().to_string())
}

/// A USB device was plugged in (or was there at boot): log what it is and
/// tell subscribers.
fn connected(sys: &Path, vendor: &str, product: &str, class: &str, subs: Option<&Publisher>) {
    let id = format!("{vendor}:{product}");
    let name = read(sys, "product").unwrap_or_else(|| format!("USB device {id}"));
    let interfaces = std::fs::read(sys.join("descriptors")).map(|d| interface_classes(&d)).unwrap_or_default();
    log::info!("connected {id} ({name}, class {class}, interfaces {interfaces:?})");
    // Hubs say nothing; drives are announced as volumes once mounted.
    let drive = !interfaces.is_empty() && interfaces.iter().all(|i| i == "08");
    if class != "09" && !drive {
        if let Some(s) = subs {
            s.publish(&DevEvent::Connected { id, name });
        }
    }
}

/// Devices present at boot: logged, not announced.
fn coldplug() {
    let Ok(entries) = std::fs::read_dir("/sys/bus/usb/devices") else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let sys = e.path();
        // Root hubs ("usb1") and interfaces ("1-1:1.0") aren't devices.
        if name.starts_with("usb") || name.contains(':') {
            continue;
        }
        let (Some(v), Some(p)) = (read(&sys, "idVendor"), read(&sys, "idProduct")) else { continue };
        let class = read(&sys, "bDeviceClass").unwrap_or_default();
        connected(&sys, &v, &p, &class, None);
    }
}

fn netlink_socket() -> std::io::Result<i32> {
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as u16;
    addr.nl_groups = 1; // kernel uevents
    let r = unsafe { libc::bind(fd, &addr as *const _ as *const libc::sockaddr, std::mem::size_of::<libc::sockaddr_nl>() as u32) };
    if r < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // A stick with several partitions, or a hub full of devices, is a
    // burst of uevents: room for it (FORCE, as root, past rmem_max).
    let size: libc::c_int = 4 << 20;
    unsafe {
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_RCVBUFFORCE, &size as *const _ as *const libc::c_void, std::mem::size_of::<libc::c_int>() as u32)
    };
    Ok(fd)
}

fn main() {
    tvos_ipc::logger::init("devd");
    let manage = std::env::args().any(|a| a == "--manage");
    let storage_policy = match StoragePolicy::load() {
        Ok(p) => p,
        Err(e) => {
            log::error!("{e}");
            std::process::exit(1);
        }
    };
    let hdmi_policy = HdmiPolicy::load().unwrap_or_else(|e| {
        log::error!("{e}");
        std::process::exit(1);
    });
    let subs = Publisher::new();
    let fd = match netlink_socket() {
        Ok(fd) => fd,
        Err(e) => {
            log::error!("netlink: {e}");
            std::process::exit(1);
        }
    };
    // Subscribe to the kernel before coldplug. Clients get both complete
    // snapshots together once scanning is done.
    coldplug();
    if !manage {
        log::info!("observe-only mode (pass --manage to mount drives)");
    }
    let mut storage = storage::Storage::new(storage_policy, manage);
    storage.scan();
    let mut initial = Inventory {
        volumes: storage.volumes(),
        ..Inventory::default()
    };
    initial.update_inputs(&subs, hdmi::scan(&hdmi_policy));
    let inventory = Arc::new(Mutex::new(initial));

    {
        let subs = subs.clone();
        let inventory = inventory.clone();
        std::thread::spawn(move || {
            let server = match Server::bind("devd") {
                Ok(s) => s,
                Err(e) => return log::error!("cannot bind socket: {e}"),
            };
            server.serve(move |mut c| {
                if let Ok(Some(DevRequest::Subscribe)) = c.recv::<DevRequest>() {
                    let inventory = inventory.lock().unwrap();
                    subs.subscribe_with(&c, &inventory.snapshots());
                }
            });
        });
    }

    let mut buf = vec![0u8; 8192];
    // Volume changes are published once per burst of uevents (a stick with
    // two partitions is one change for the user, not two).
    let mut dirty = false;
    let mut inputs_dirty = false;
    loop {
        if dirty || inputs_dirty {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut pfd, 1, 300) } == 0 {
                let inputs = inputs_dirty.then(|| hdmi::scan(&hdmi_policy));
                let mut inv = inventory.lock().unwrap();
                if let Some(inputs) = inputs {
                    inv.update_inputs(&subs, inputs);
                }
                if dirty {
                    inv.update_volumes(&subs, storage.volumes());
                }
                dirty = false;
                inputs_dirty = false;
                continue;
            }
        }
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut _, buf.len(), 0) };
        if n <= 0 {
            if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOBUFS) {
                // Uevents were lost: a drive may have come or gone unseen.
                log::warn!("netlink: uevents lost; looking at the drives again");
                dirty |= storage.rescan();
                inputs_dirty = true;
            }
            continue;
        }
        let Some(ev) = parse_uevent(&buf[..n as usize]) else { continue };
        let get = |k: &str| ev.get(k).map(String::as_str).unwrap_or("");
        if matches!(get("SUBSYSTEM"), "video4linux" | "sound")
            && matches!(
                get("ACTION"),
                "add" | "remove" | "change" | "bind" | "unbind"
            )
        {
            inputs_dirty = true;
            continue;
        }
        if get("SUBSYSTEM") == "block" {
            let name = get("DEVNAME").trim_start_matches("/dev/");
            let changed = match get("ACTION") {
                "add" => storage.add(name),
                "remove" => storage.remove(name),
                "change" if get("DEVTYPE") == "disk" => storage.change(name),
                _ => false,
            };
            dirty |= changed;
            continue;
        }
        if get("SUBSYSTEM") != "usb" || get("DEVTYPE") != "usb_device" {
            continue;
        }
        let sys = Path::new("/sys").join(get("DEVPATH").trim_start_matches('/'));
        match get("ACTION") {
            "add" => {
                let Some((v, p)) = ids_from_product(get("PRODUCT")) else { continue };
                let class = get("TYPE").split('/').next().map(|c| format!("{:02x}", c.parse::<u8>().unwrap_or(0))).unwrap_or_default();
                connected(&sys, &v, &p, &class, Some(&subs));
            }
            "remove" => {
                if let Some((v, p)) = ids_from_product(get("PRODUCT")) {
                    subs.publish(&DevEvent::Removed { id: format!("{v}:{p}") });
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kernel_uevent() {
        let raw = b"add@/devices/pci0000:00/usb1/1-1\0ACTION=add\0DEVPATH=/devices/pci0000:00/usb1/1-1\0SUBSYSTEM=usb\0DEVTYPE=usb_device\0PRODUCT=46d/c52b/1201\0TYPE=0/0/0\0";
        let m = parse_uevent(raw).unwrap();
        assert_eq!(m["SUBSYSTEM"], "usb");
        assert_eq!(ids_from_product(&m["PRODUCT"]), Some(("046d".into(), "c52b".into())));
    }

    #[test]
    fn reads_interface_classes_from_descriptors() {
        // Device descriptor (18 bytes, class 00), config (9), mass-storage
        // interface (9), two endpoints (7 each).
        let mut d = vec![18, 1, 0, 2, 0, 0, 0, 64, 0x81, 0x07, 0x81, 0x55, 0, 1, 1, 2, 3, 1];
        d.extend([9, 2, 32, 0, 1, 1, 0, 0x80, 50]);
        d.extend([9, 4, 0, 0, 2, 0x08, 0x06, 0x50, 0]);
        d.extend([7, 5, 0x81, 2, 0, 2, 0]);
        d.extend([7, 5, 0x02, 2, 0, 2, 0]);
        assert_eq!(interface_classes(&d), vec!["08".to_string()]);
        // Add a HID interface: both classes are reported.
        d.extend([9, 4, 1, 0, 1, 0x03, 0x01, 0x01, 0]);
        assert_eq!(interface_classes(&d), vec!["08".to_string(), "03".to_string()]);
    }

    #[test]
    fn ignores_udev_messages() {
        assert!(parse_uevent(b"libudev\0\xfe\xed\xca\xfe").is_none());
    }
}
