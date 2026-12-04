use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tvos_ipc::HdmiInput;
use tvos_policy::HdmiPolicy;
use tvos_v4l2::Probe;

/// The nearest USB *device*, not its video/audio interface or a hub
/// further up the tree. Other transports must share the exact backing node.
fn physical_device(device: &Path) -> &Path {
    device
        .ancestors()
        .find(|p| p.join("idVendor").is_file() && p.join("idProduct").is_file())
        .unwrap_or(device)
}

fn pcm_number(name: &str) -> Option<(u32, u32)> {
    let (card, dev) = name
        .strip_prefix("pcmC")?
        .strip_suffix('c')?
        .split_once('D')?;
    Some((card.parse().ok()?, dev.parse().ok()?))
}

fn capture_pcms(sound: &Path, dev: &Path) -> BTreeMap<PathBuf, Vec<String>> {
    let mut pcms: BTreeMap<PathBuf, Vec<String>> = BTreeMap::new();
    let Ok(entries) = fs::read_dir(sound) else {
        return pcms;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some((card, pcm)) = name.to_str().and_then(pcm_number) else {
            continue;
        };
        if !dev.join("snd").join(&name).exists() {
            continue;
        }
        let Ok(device) = fs::canonicalize(sound.join(format!("card{card}/device"))) else {
            continue;
        };
        pcms.entry(physical_device(&device).to_owned())
            .or_default()
            .push(format!("hw:{card},{pcm}"));
    }
    pcms
}

fn paired_pcm(
    policy: &HdmiPolicy,
    bus: &str,
    backing: &Path,
    pcms: &BTreeMap<PathBuf, Vec<String>>,
) -> Option<String> {
    if !policy.audio {
        return None;
    }
    if let Some(pcm) = policy.audio_pcm.get(bus) {
        return Some(pcm.clone());
    }
    match pcms.get(physical_device(backing)).map(Vec::as_slice) {
        Some([pcm]) => Some(pcm.clone()),
        _ => None,
    }
}

fn supported(policy: &HdmiPolicy, probe: &Probe) -> bool {
    (probe.digital
        || (probe.driver == "uvcvideo" && policy.allow_generic_uvc)
        || policy.extra_capture_buses.contains(&probe.bus))
        && probe.formats.iter().any(|f| policy.formats.contains(f))
}

pub fn scan(policy: &HdmiPolicy) -> Vec<HdmiInput> {
    let sys = Path::new("/sys/class");
    let dev = Path::new("/dev");
    let pcms = if policy.audio {
        capture_pcms(&sys.join("sound"), dev)
    } else {
        BTreeMap::new()
    };
    let Ok(entries) = fs::read_dir(sys.join("video4linux")) else {
        return Vec::new();
    };
    let mut inputs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|n| tvos_v4l2::video_node(n)) else {
            continue;
        };
        let node = dev.join(name).display().to_string();
        let Ok(probe) = tvos_v4l2::probe(&node) else {
            continue;
        };
        if !supported(policy, &probe) {
            continue;
        }
        let sys_node = entry.path();
        let Ok(device) = fs::canonicalize(sys_node.join("device")) else {
            continue;
        };
        let index = super::read(&sys_node, "index").unwrap_or_else(|| name.into());
        let id = format!("{}:{index}:{}", device.display(), probe.connector);
        inputs.push(HdmiInput {
            id,
            node,
            name: probe.name,
            driver: probe.driver,
            audio_pcm: paired_pcm(policy, &probe.bus, &device, &pcms),
            bus: probe.bus,
            connector: probe.connector,
            formats: probe.formats,
            multiplanar: probe.multiplanar,
        });
    }
    inputs.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    inputs
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tvos_ipc::CaptureFormat;

    fn policy() -> HdmiPolicy {
        HdmiPolicy::parse(
            Path::new("hdmi-input.toml"),
            include_str!("../../../../policy/hdmi-input.toml"),
        )
        .unwrap()
    }

    #[test]
    fn only_pairs_capture_pcms_on_the_same_usb_device() {
        let root = std::env::temp_dir().join(format!("tvos-hdmi-pair-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let port = root.join("1-2");
        let video = port.join("1-2:1.0");
        let audio = port.join("1-2:1.1");
        let other = root.join("1-3");
        let sound = root.join("sound");
        for p in [
            &video,
            &audio,
            &other,
            &sound.join("card2"),
            &sound.join("card3"),
            &root.join("snd"),
        ] {
            fs::create_dir_all(p).unwrap();
        }
        for usb in [&port, &other] {
            for id in ["idVendor", "idProduct"] {
                fs::write(usb.join(id), "1234").unwrap();
            }
        }
        symlink(&audio, sound.join("card2/device")).unwrap();
        symlink(&other, sound.join("card3/device")).unwrap();
        for pcm in ["pcmC2D0p", "pcmC2D1c", "pcmC3D0c"] {
            fs::write(sound.join(pcm), "").unwrap();
            fs::write(root.join("snd").join(pcm), "").unwrap();
        }
        let mut p = policy();
        let pcms = capture_pcms(&sound, &root);
        assert_eq!(
            paired_pcm(&p, "capture", &video, &pcms).as_deref(),
            Some("hw:2,1")
        );
        assert_eq!(paired_pcm(&p, "capture", &root, &pcms), None);

        fs::write(sound.join("pcmC2D2c"), "").unwrap();
        fs::write(root.join("snd/pcmC2D2c"), "").unwrap();
        let pcms = capture_pcms(&sound, &root);
        assert_eq!(paired_pcm(&p, "capture", &video, &pcms), None);
        p.audio_pcm
            .insert("capture".into(), "hw:CARD=Capture,DEV=2".into());
        assert_eq!(
            paired_pcm(&p, "capture", &video, &pcms).as_deref(),
            Some("hw:CARD=Capture,DEV=2")
        );
        p.audio = false;
        assert_eq!(paired_pcm(&p, "capture", &video, &pcms), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn follows_policy_for_generic_uvc_and_native_inputs() {
        let mut p = policy();
        let mut node = Probe {
            name: "USB capture".into(),
            driver: "uvcvideo".into(),
            bus: "usb-port".into(),
            formats: vec![CaptureFormat::Mjpg],
            connector: 0,
            digital: false,
            multiplanar: false,
        };
        assert!(supported(&p, &node));
        p.allow_generic_uvc = false;
        assert!(!supported(&p, &node));
        p.extra_capture_buses.push(node.bus.clone());
        assert!(supported(&p, &node));
        p.extra_capture_buses.clear();
        node.digital = true;
        assert!(supported(&p, &node));
        node.formats.clear();
        assert!(!supported(&p, &node));
    }
}
