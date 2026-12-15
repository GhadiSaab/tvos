//! Phase 1's acceptance: `matte-appctl inspect` against a registry fetches
//! the manifest, the signature and the config blob only, and says whether
//! the signature verifies with the repository's key.

#![cfg(feature = "signing")]

use std::process::Command;
use matte_oci::testing::TestRegistry;

fn appctl(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_matte-appctl"))
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr),
    )
}

#[test]
fn keygen_pack_inspect() {
    let dir = std::env::temp_dir().join(format!("matte-appctl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("payload/app/bin")).unwrap();
    std::fs::write(dir.join("payload/app/bin/player"), "#!/bin/sh\n").unwrap();
    let manifest = dir.join("manifest.json");
    std::fs::write(
        &manifest,
        r#"{"schemaVersion":1,"id":"com.example.player","version":"1.0.0","name":"P",
            "entrypoint":["/app/bin/player"],"arch":"x86_64","min_api":{"ui":1},
            "permissions":["storage.shared.media:ro"],"limits":{"memory_mib":64,"pids":16}}"#,
    )
    .unwrap();
    let s = |p: &std::path::Path| p.display().to_string();
    for k in ["good", "other"] {
        let (ok, out) = appctl(&["keygen", &s(&dir.join(k))]);
        assert!(ok, "{out}");
    }
    let oci = dir.join("oci");
    let (ok, out) = appctl(&[
        "pack",
        &s(&manifest),
        &s(&dir.join("payload")),
        &s(&oci),
        "--tag",
        "1.0.0",
        "--key",
        &s(&dir.join("good/key.pem")),
    ]);
    assert!(ok, "{out}");
    let pem = |k: &str| std::fs::read_to_string(dir.join(k).join("key.pub")).unwrap();
    let repo = |key: &str| {
        let p = dir.join(format!("repo-{key}.toml"));
        std::fs::write(
            &p,
            format!(
                "format = 2\nname = \"t\"\n[[apps]]\nid = \"com.example.player\"\noci = \"127.0.0.1:1/example/player\"\nkeys = [{{ id = \"{key}\", pem = \"\"\"\n{}\"\"\" }}]\n",
                pem(key)
            ),
        )
        .unwrap();
        s(&p)
    };
    let reg = TestRegistry::start(&oci, true);
    let reference = format!("{}/example/player:1.0.0", reg.host);

    let (ok, out) = appctl(&[
        "inspect",
        &reference,
        "--repo",
        &repo("good"),
        "--insecure",
        &reg.host,
    ]);
    assert!(ok, "{out}");
    assert!(out.contains("verified with key \"good\""), "{out}");
    assert!(out.contains("storage.shared.media:ro"), "{out}");
    assert!(out.contains("not downloaded"), "{out}");
    // Only the config blob and the signature payload were fetched as blobs.
    assert_eq!(
        reg.blob_requests.lock().unwrap().len(),
        2,
        "{:?}",
        reg.blob_requests
    );

    let (ok, out) = appctl(&[
        "inspect",
        &reference,
        "--repo",
        &repo("other"),
        "--insecure",
        &reg.host,
    ]);
    assert!(!ok);
    assert!(out.contains("NOT VERIFIED"), "{out}");
}
