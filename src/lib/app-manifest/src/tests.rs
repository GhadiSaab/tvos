use super::*;

const PLAN_EXAMPLE: &str = r#"{
  "schemaVersion": 1,
  "id": "com.example.player",
  "version": "1.4.2",
  "name": "Example Player",
  "entrypoint": ["/app/bin/player"],
  "env": { "RUST_LOG": "info" },
  "arch": "x86_64",
  "min_api": { "ui": 1, "storage": 1, "lifecycle": 1 },
  "permissions": [
    "ui",
    "storage.shared.media:ro"
  ],
  "limits": { "memory_mib": 256, "pids": 64 }
}"#;

fn with(key: &str, value: serde_json::Value) -> Vec<u8> {
    let mut v: serde_json::Value = serde_json::from_str(PLAN_EXAMPLE).unwrap();
    v[key] = value;
    serde_json::to_vec(&v).unwrap()
}

fn err(bytes: &[u8]) -> String {
    parse(bytes).unwrap_err().to_string()
}

#[test]
fn the_plans_example_parses() {
    let m = parse(PLAN_EXAMPLE.as_bytes()).unwrap();
    assert_eq!(m.id, "com.example.player");
    assert_eq!(m.version_numbers(), (1, 4, 2));
    assert_eq!(m.media_access(), Access::Read);
    assert_eq!(m.apis(), vec![Api::Ui, Api::Lifecycle, Api::Storage]);
    assert!(!m.network());
}

#[test]
fn round_trips() {
    let m = parse(PLAN_EXAMPLE.as_bytes()).unwrap();
    assert_eq!(parse(m.to_json().as_bytes()).unwrap(), m);
}

#[test]
fn unknown_keys_are_refused_everywhere() {
    assert!(err(&with("signature", "x".into())).contains("unknown field"));
    assert!(err(&with(
        "limits",
        serde_json::json!({"memory_mib": 64, "pids": 8, "cpu": 1})
    ))
    .contains("unknown field"));
}

#[test]
fn unknown_permission_is_refused() {
    assert!(parse(&with("permissions", serde_json::json!(["camera"]))).is_err());
    assert!(parse(&with(
        "permissions",
        serde_json::json!(["network", "network"])
    ))
    .is_err());
    assert!(parse(&with(
        "permissions",
        serde_json::json!(["storage.shared.media:ro", "storage.shared.media:rw"])
    ))
    .is_err());
}

#[test]
fn another_schema_version_says_so() {
    let b = with("schemaVersion", 2.into());
    assert_eq!(parse(&b), Err(Error::SchemaVersion(2)));
    // Even with keys this version doesn't know.
    let mut v: serde_json::Value = serde_json::from_slice(&b).unwrap();
    v["future"] = true.into();
    assert_eq!(
        parse(&serde_json::to_vec(&v).unwrap()),
        Err(Error::SchemaVersion(2))
    );
}

#[test]
fn too_large_is_refused_before_parsing() {
    let big = vec![b' '; MAX_BYTES + 1];
    assert_eq!(parse(&big), Err(Error::TooLarge(MAX_BYTES + 1)));
}

#[test]
fn ids() {
    for ok in [
        "com.example.player",
        "matte.files",
        "dev.dimmarr.jellyfin",
        "a.b-c.d1",
    ] {
        assert!(valid_id(ok), "{ok}");
    }
    for bad in [
        "",
        "player",
        "Com.example",
        "com..example",
        "com.-x",
        "com.x/y",
        ".a.b",
        "a.b.",
    ] {
        assert!(!valid_id(bad), "{bad}");
    }
}

#[test]
fn versions() {
    assert_eq!(parse_version("0.10.3"), Some((0, 10, 3)));
    for bad in ["1.2", "1.2.3.4", "01.2.3", "1.2.x", "", "1..2", "-1.2.3"] {
        assert_eq!(parse_version(bad), None, "{bad}");
    }
}

#[test]
fn entrypoint_must_be_absolute_and_inside() {
    for bad in [
        serde_json::json!([]),
        serde_json::json!(["bin/player"]),
        serde_json::json!(["/app/../etc/x"]),
        serde_json::json!(["/"]),
        serde_json::json!(["/app//x"]),
    ] {
        assert!(parse(&with("entrypoint", bad.clone())).is_err(), "{bad}");
    }
}

#[test]
fn env_cannot_touch_what_the_system_sets() {
    for name in ["LD_PRELOAD", "PATH", "MATTE_APP_ID", "lower", "1X", "HOME"] {
        let b = with("env", serde_json::json!({ name: "x" }));
        assert!(parse(&b).is_err(), "{name}");
    }
}

#[test]
fn min_api_must_be_served() {
    assert!(parse(&with("min_api", serde_json::json!({"ui": 2}))).is_err());
    assert!(parse(&with("min_api", serde_json::json!({"media": 1}))).is_err());
    assert!(parse(&with("min_api", serde_json::json!({"ui": 0}))).is_err());
}

#[test]
fn limits_are_bounded() {
    assert!(parse(&with(
        "limits",
        serde_json::json!({"memory_mib": 8, "pids": 64})
    ))
    .is_err());
    assert!(parse(&with(
        "limits",
        serde_json::json!({"memory_mib": 64, "pids": 100000})
    ))
    .is_err());
}

#[test]
fn tile_fields() {
    assert!(parse(&with("color", "#6A4BC4".into())).is_ok());
    assert!(parse(&with("color", "red".into())).is_err());
    // The banner is a layer of the artifact, not a key (decision 0035).
    assert!(parse(&with("banner", "share/banner.png".into())).is_err());
    assert!(parse(&with("icon", "icon.png".into())).is_err());
    assert!(parse(&with("mono", "Abc".into())).is_err());
}

#[test]
fn installing_apps_is_a_socket_of_appd() {
    let m = parse(&with("permissions", serde_json::json!(["apps.install"]))).unwrap();
    assert_eq!(m.apis(), vec![Api::Ui, Api::Lifecycle, Api::Apps]);
    assert!(!Api::Apps.shells());
}

#[test]
fn network_permission_adds_no_socket() {
    let m = parse(&with("permissions", serde_json::json!(["network"]))).unwrap();
    assert!(m.network());
    assert_eq!(m.apis(), vec![Api::Ui, Api::Lifecycle]);
}

#[test]
fn audio_comes_with_min_api() {
    let m = parse(&with(
        "min_api",
        serde_json::json!({ "ui": 1, "lifecycle": 1, "audio": 1 }),
    ))
    .unwrap();
    assert_eq!(
        m.apis(),
        vec![Api::Ui, Api::Lifecycle, Api::Storage, Api::Audio]
    );
    assert!(Api::Audio.shells());
    assert!(parse(&with("min_api", serde_json::json!({ "audio": 2 }))).is_err());
}

#[test]
fn json_schema_lists_every_served_api() {
    let schema: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/apps/oci-manifest.schema.json"
    ))
    .unwrap();
    let apis = schema["properties"]["min_api"]["properties"]
        .as_object()
        .unwrap();
    assert_eq!(apis.len(), SERVED_APIS.len());
    for (name, version) in SERVED_APIS {
        assert_eq!(apis[*name]["const"], *version, "{name}");
    }
}

#[test]
fn json_schema_is_valid_json_and_names_every_key() {
    let schema: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/apps/oci-manifest.schema.json"
    ))
    .unwrap();
    let props = schema["properties"].as_object().unwrap();
    let m = parse(PLAN_EXAMPLE.as_bytes()).unwrap();
    let mut full = serde_json::to_value(&m).unwrap();
    for k in ["color", "mono", "handles"] {
        full[k] = serde_json::Value::Null;
    }
    for k in full.as_object().unwrap().keys() {
        assert!(props.contains_key(k), "schema lacks {k}");
    }
    assert_eq!(props.len(), full.as_object().unwrap().len());
    let perms: Vec<&str> = schema["properties"]["permissions"]["items"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for p in perms {
        let v: Permission = serde_json::from_value(p.into()).unwrap();
        assert_eq!(serde_json::to_value(v).unwrap(), p);
    }
}

#[test]
fn permission_names_are_the_manifests() {
    for p in [
        Permission::Ui,
        Permission::Lifecycle,
        Permission::SharedMediaRead,
        Permission::SharedMediaWrite,
        Permission::Network,
        Permission::InstallApps,
    ] {
        assert_eq!(serde_json::to_value(p).unwrap(), p.name());
    }
    assert!(Permission::Ui.implicit() && !Permission::Network.implicit());
}
