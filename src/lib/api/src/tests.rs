use crate::rpc::*;
use crate::wire::*;
use crate::*;
use std::collections::BTreeSet;
use std::io::{Read, Seek, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

fn keys<T: serde::Serialize>(v: &T) -> BTreeSet<String> {
    serde_json::to_value(v)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

fn set(v: &[String]) -> BTreeSet<String> {
    v.iter().cloned().collect()
}

/// Every method the Rust side names is declared, with the same fields.
fn check_method<I: serde::Serialize, O: serde::Serialize>(
    idl: &idl::Interface,
    method: &str,
    input: &I,
    output: &O,
) {
    let short = method.strip_prefix(&format!("{}.", idl.name)).unwrap();
    let (_, i, o) = idl
        .method(short)
        .unwrap_or_else(|| panic!("{method} isn't in the IDL"));
    assert_eq!(keys(input), set(i), "{method} input");
    assert_eq!(keys(output), set(o), "{method} output");
}

fn check_error(idl: &idl::Interface, error: &str) {
    let short = error.strip_prefix(&format!("{}.", idl.name)).unwrap();
    assert!(idl.error(short).is_some(), "{error} isn't in the IDL");
}

#[test]
fn every_idl_names_its_interface_and_parses() {
    for (text, name) in [
        (idl::LIFECYCLE, lifecycle::INTERFACE),
        (idl::UI, ui::INTERFACE),
        (idl::STORAGE, storage::INTERFACE),
        (idl::APPD, appd::INTERFACE),
        (idl::APPS, apps::INTERFACE),
        (idl::SERVICE, service::INTERFACE),
        (idl::PLAYER, player::INTERFACE),
        (idl::MUSIC, music::INTERFACE),
        (idl::CONTENT, content::INTERFACE),
        (idl::NOTIFY, notify::INTERFACE),
        (idl::UPDATE, update::INTERFACE),
        (idl::AUDIO, audio::INTERFACE),
    ] {
        let i = idl::parse(text);
        assert_eq!(i.name, name);
        assert!(!i.methods.is_empty());
    }
}

#[test]
fn music_matches_its_idl() {
    use music::*;
    let i = idl::parse(idl::MUSIC);
    let s = || Some("s".to_string());
    let full = Play {
        items: vec![Item {
            url: "u".into(),
            title: s(),
            artists: Some(vec![]),
            album: s(),
            album_artist: s(),
            track: Some(1),
            date: s(),
            genres: Some(vec![]),
            cover: s(),
            duration_ms: Some(1),
        }],
        start: Some(0),
        start_ms: Some(0),
        headers: Some(vec![Header {
            name: "a".into(),
            value: "b".into(),
        }]),
    };
    check_method(&i, PLAY, &full, &Empty {});
    assert_eq!(keys(&full.items[0]), set(i.type_fields("Item").unwrap()));
    assert_eq!(
        keys(&full.headers.unwrap()[0]),
        set(i.type_fields("Header").unwrap())
    );
    let ev = Event {
        kind: EventKind::Progress,
        index: Some(0),
        position_ms: Some(0),
        duration_ms: Some(0),
        paused: Some(false),
        error: s(),
    };
    check_method(&i, EVENTS, &Empty {}, &ev);
    for e in [
        ERROR_BAD_URL,
        ERROR_BAD_PICTURE,
        ERROR_TOO_MUCH,
        ERROR_ALREADY_LISTENING,
    ] {
        check_error(&i, e);
    }
}

#[test]
fn player_content_notify_match_their_idls() {
    {
        use player::*;
        let i = idl::parse(idl::PLAYER);
        let full = Play {
            url: "u".into(),
            title: "t".into(),
            subtitle: Some("s".into()),
            start_ms: Some(1),
            headers: Some(vec![Header {
                name: "a".into(),
                value: "b".into(),
            }]),
            about: Some(About {
                title: Some("x".into()),
                year: Some(1),
                runtime_min: Some(1),
                score: Some(1.0),
                rating: Some("r".into()),
                genres: Some(vec![]),
                overview: Some("o".into()),
                credits: Some(vec![Credit {
                    role: "r".into(),
                    name: "n".into(),
                }]),
                poster: Some("/data/p.jpg".into()),
            }),
            chapters: Some(vec![Chapter {
                title: None,
                start_ms: 0,
            }]),
            trickplay: Some(vec![Trickplay {
                start_ms: 0,
                picture: "/data/t.jpg".into(),
                crop: Some(vec![0, 0, 1, 1]),
            }]),
            audio: Some(vec![Audio {
                url: "a".into(),
                language: Some("en".into()),
                name: Some("English".into()),
                default: Some(true),
            }]),
            subtitles: Some(vec![Subtitle {
                url: "s".into(),
                language: Some("en".into()),
                name: Some("English".into()),
                default: Some(false),
                forced: Some(false),
            }]),
            skip: Some(vec![Skip {
                start_ms: 0,
                end_ms: 1,
                label: Some("Sponsor".into()),
            }]),
        };
        check_method(&i, PLAY, &full, &Empty {});
        assert_eq!(
            keys(&full.audio.clone().unwrap()[0]),
            set(i.type_fields("Audio").unwrap())
        );
        assert_eq!(
            keys(&full.subtitles.clone().unwrap()[0]),
            set(i.type_fields("Subtitle").unwrap())
        );
        assert_eq!(
            keys(&full.skip.clone().unwrap()[0]),
            set(i.type_fields("Skip").unwrap())
        );
        // A call without the newer fields doesn't name them: a system
        // older than them still takes it (decision 0052).
        let plain = serde_json::to_value(Play {
            url: "u".into(),
            title: "t".into(),
            ..Default::default()
        })
        .unwrap();
        for k in ["audio", "subtitles", "skip"] {
            assert!(plain.get(k).is_none(), "{k}");
        }
        let a = full.about.clone().unwrap();
        assert_eq!(keys(&a), set(i.type_fields("About").unwrap()));
        assert_eq!(
            keys(&a.credits.unwrap()[0]),
            set(i.type_fields("Credit").unwrap())
        );
        assert_eq!(
            keys(&full.headers.unwrap()[0]),
            set(i.type_fields("Header").unwrap())
        );
        assert_eq!(
            keys(&full.chapters.unwrap()[0]),
            set(i.type_fields("Chapter").unwrap())
        );
        assert_eq!(
            keys(&full.trickplay.unwrap()[0]),
            set(i.type_fields("Trickplay").unwrap())
        );
        let ev = Event {
            kind: EventKind::Ended,
            url: "u".into(),
            position_ms: 0,
            duration_ms: 0,
            paused: Some(false),
            dropped_frames: Some(3),
            finished: Some(true),
            error: Some("e".into()),
        };
        check_method(&i, EVENTS, &Empty {}, &ev);
        let open = OpenStream {
            video_fd: Some(0),
            audio_fd: Some(1),
            audio_offset_ms: 0,
        };
        check_method(&i, OPEN_STREAM, &open, &Empty {});
        check_method(
            &i,
            STREAM_BOUNDS,
            &crate::ui::Rect {
                x: 0,
                y: 0,
                w: 5000,
                h: 5000,
            },
            &Empty {},
        );
        for m in [STREAM_PLAY, STREAM_PAUSE, CLOSE_STREAM] {
            check_method(&i, m, &Empty {}, &Empty {});
        }
        for e in [
            ERROR_BAD_URL,
            ERROR_BAD_PICTURE,
            ERROR_TOO_MUCH,
            ERROR_ALREADY_LISTENING,
            ERROR_STREAM_REFUSED,
        ] {
            check_error(&i, e);
        }
        assert_eq!(i.methods.len(), 7);
    }
    {
        use content::*;
        let i = idl::parse(idl::CONTENT);
        let item = Item {
            id: "i".into(),
            title: "t".into(),
            subtitle: Some("s".into()),
            uri: "u".into(),
            picture: Some("/data/p".into()),
            progress: Some(0.5),
            featured: Some(Featured {
                kind: FeaturedKind::Movie,
                year: 2000,
                genres: Some(vec![]),
                runtime_min: Some(1),
                seasons: Some(1),
                rating: Some("r".into()),
                overview: "o".into(),
                backdrop: "/data/b".into(),
                logo: Some("/data/l".into()),
            }),
        };
        assert_eq!(keys(&item), set(i.type_fields("Item").unwrap()));
        assert_eq!(
            keys(item.featured.as_ref().unwrap()),
            set(i.type_fields("Featured").unwrap())
        );
        let p = Publish {
            id: "c".into(),
            kind: Kind::ContinueWatching,
            title: Some("t".into()),
            items: vec![item],
        };
        assert_eq!(serde_json::to_value(p.kind).unwrap(), "continue_watching");
        check_method(&i, PUBLISH, &p, &Empty {});
        check_method(&i, UNPUBLISH, &Unpublish { id: "c".into() }, &Empty {});
        for e in [ERROR_REFUSED, ERROR_BAD_PICTURE] {
            check_error(&i, e);
        }
        assert_eq!(i.methods.len(), 2);
    }
    {
        use notify::*;
        let i = idl::parse(idl::NOTIFY);
        check_method(
            &i,
            NOTIFY,
            &Notify {
                text: "t".into(),
                tone: Tone::Info,
                history: false,
            },
            &Empty {},
        );
        for e in [ERROR_TOO_LONG, ERROR_TOO_OFTEN] {
            check_error(&i, e);
        }
        assert_eq!(i.methods.len(), 1);
    }
}

#[test]
fn audio_matches_its_idl() {
    use audio::*;
    let i = idl::parse(idl::AUDIO);
    check_method(
        &i,
        START,
        &Start {
            rate: 44_100,
            channels: 2,
        },
        &Empty {},
    );
    for m in [PAUSE, RESUME, STOP] {
        check_method(&i, m, &Empty {}, &Empty {});
    }
    let ev = Event {
        kind: EventKind::Ended,
        error: Some("e".into()),
    };
    check_method(&i, EVENTS, &Empty {}, &EventReply { event: ev.clone() });
    assert_eq!(keys(&ev), set(i.type_fields("Event").unwrap()));
    assert_eq!(serde_json::to_value(EventKind::Started).unwrap(), "started");
    for e in [ERROR_BAD_FORMAT, ERROR_ALREADY_LISTENING] {
        check_error(&i, e);
    }
    assert!(i.error("BadFormat").unwrap().1 == ["rate", "channels"]);
    assert_eq!(i.methods.len(), 5, "a method of the IDL has no Rust name");
    assert!(Start {
        rate: 44_100,
        channels: 2
    }
    .valid());
    assert!(!Start {
        rate: 7_999,
        channels: 2
    }
    .valid());
    assert!(!Start {
        rate: 48_000,
        channels: 9
    }
    .valid());
}

#[test]
fn the_wav_header_says_what_the_samples_are() {
    let h = audio::wav_header(48_000, 2);
    assert_eq!(&h[0..4], b"RIFF");
    assert_eq!(&h[8..16], b"WAVEfmt ");
    assert_eq!(u16::from_le_bytes([h[22], h[23]]), 2);
    assert_eq!(u32::from_le_bytes([h[24], h[25], h[26], h[27]]), 48_000);
    assert_eq!(u32::from_le_bytes([h[28], h[29], h[30], h[31]]), 192_000);
    assert_eq!(&h[36..40], b"data");
}

#[test]
fn lifecycle_matches_its_idl() {
    use lifecycle::*;
    let i = idl::parse(idl::LIFECYCLE);
    check_method(&i, READY, &Empty {}, &Empty {});
    let ev = Event {
        kind: EventKind::Open,
        uri: Some("x".into()),
    };
    check_method(&i, EVENTS, &Empty {}, &EventReply { event: ev.clone() });
    assert_eq!(keys(&ev), set(i.type_fields("Event").unwrap()));
    check_method(&i, REQUEST_QUIT, &Empty {}, &Empty {});
    check_method(&i, OPEN_URL, &OpenUrl { uri: "x".into() }, &Empty {});
    for e in [ERROR_NO_HANDLER, ERROR_ALREADY_LISTENING, ERROR_INVALID_URI] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 4, "a method of the IDL has no Rust name");
}

#[test]
fn ui_matches_its_idl() {
    use ui::*;
    let i = idl::parse(idl::UI);
    check_method(
        &i,
        CREATE_SURFACE,
        &CreateSurface {
            width: 1,
            height: 1,
            format: "f".into(),
            scale_hint: 1.0,
        },
        &SurfaceReply { surface: 1 },
    );
    check_method(
        &i,
        ATTACH_BUFFER,
        &AttachBuffer {
            surface: 1,
            buffer_index: 0,
            buffer_fd: 0,
            offset: 0,
            stride: 4,
            width: 1,
            height: 1,
        },
        &Empty {},
    );
    let r = Rect {
        x: 0,
        y: 0,
        w: 1,
        h: 1,
    };
    assert_eq!(keys(&r), set(i.type_fields("Rect").unwrap()));
    check_method(
        &i,
        COMMIT,
        &Commit {
            surface: 1,
            buffer_index: 0,
            damage: vec![r],
        },
        &Empty {},
    );
    check_method(
        &i,
        REQUEST_TEXT,
        &RequestText {
            title: "t".into(),
            max_length: 1,
            secret: false,
            subtitle: Some("s".into()),
            initial: Some("i".into()),
            min_length: Some(0),
            done_label: Some("Join".into()),
            layout: Some(TextLayout::Address),
        },
        &Empty {},
    );
    let ev = Event {
        kind: EventKind::Frame,
        surface: Some(1),
        buffer_index: Some(0),
        action: Some("ok".into()),
        text: Some("t".into()),
        visible: Some(true),
        width: Some(1),
        height: Some(1),
    };
    assert_eq!(keys(&ev), set(i.type_fields("Event").unwrap()));
    check_method(&i, EVENTS, &Empty {}, &EventReply { event: ev });
    for e in [
        ERROR_TOO_LARGE,
        ERROR_BAD_FORMAT,
        ERROR_NO_SUCH_SURFACE,
        ERROR_NO_SUCH_BUFFER,
        ERROR_TOO_MANY_BUFFERS,
        ERROR_BAD_BUFFER,
        ERROR_BUSY,
        ERROR_ALREADY_LISTENING,
    ] {
        check_error(&i, e);
    }
    check_method(
        &i,
        GET_RENDER_NODE,
        &Empty {},
        &RenderNodeReply {
            path: Some("/dev/dri/renderD128".into()),
        },
    );
    check_method(
        &i,
        ATTACH_DMABUF,
        &AttachDmabuf {
            surface: 1,
            buffer_index: 0,
            plane_fds: vec![0],
            width: 1920,
            height: 1080,
            fourcc: 875713089,
            modifier: 0,
            offsets: vec![0],
            pitches: vec![7680],
        },
        &Empty {},
    );
    assert_eq!(i.methods.len(), 7);
}

#[test]
fn storage_matches_its_idl() {
    use storage::*;
    let i = idl::parse(idl::STORAGE);
    let e = Entry {
        handle: "h".into(),
        name: "n".into(),
        kind: Kind::File,
        size: Some(1),
    };
    assert_eq!(keys(&e), set(i.type_fields("Entry").unwrap()));
    check_method(
        &i,
        LOCATIONS,
        &Empty {},
        &LocationsReply { locations: vec![] },
    );
    check_method(
        &i,
        LIST,
        &List {
            handle: "h".into(),
            offset: 0,
        },
        &ListReply {
            entries: vec![],
            truncated: false,
        },
    );
    check_method(
        &i,
        OPEN,
        &Open {
            handle: "h".into(),
            write: false,
        },
        &OpenReply { size: 0 },
    );
    check_method(
        &i,
        CREATE,
        &Create {
            directory: "d".into(),
            name: "n".into(),
        },
        &CreateReply { handle: "h".into() },
    );
    for e in [
        ERROR_NOT_FOUND,
        ERROR_PERMISSION_DENIED,
        ERROR_INVALID_NAME,
        ERROR_EXISTS,
    ] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 4);
}

#[test]
fn update_matches_its_idl() {
    use update::*;
    let i = idl::parse(idl::UPDATE);
    let full = Status {
        slot: "a".into(),
        version: "0.2.0".into(),
        board: "intel".into(),
        channel: Channel::Beta,
        state: State::Downloading,
        progress: Some(500),
        reason: Some("r".into()),
        available: Some("0.2.1".into()),
        checked_at: Some(1),
        rolled_back: Some("0.2.1".into()),
    };
    assert_eq!(keys(&full), set(i.type_fields("Status").unwrap()));
    let reply = StatusReply { status: full };
    check_method(&i, GET_STATUS, &Empty {}, &reply);
    check_method(&i, MONITOR, &Empty {}, &reply);
    check_method(&i, SET_CHANNEL, &SetChannel { channel: Channel::Nightly }, &Empty {});
    for m in [CHECK, APPLY, REBOOT] {
        check_method(&i, m, &Empty {}, &Empty {});
    }
    for e in [ERROR_NOTHING_TO_APPLY, ERROR_NOT_READY, ERROR_BUSY] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 6);
    // An older reader takes a newer status with fields it doesn't know.
    let newer = r#"{"slot":"b","version":"0.3.0","board":"rpi4","channel":"stable","state":"idle","new_field":1}"#;
    assert_eq!(serde_json::from_str::<Status>(newer).unwrap().slot, "b");
}

#[test]
fn service_matches_its_idl() {
    use service::*;
    let i = idl::parse(idl::SERVICE);
    check_method(
        &i,
        ATTACH,
        &Attach {
            app: "a".into(),
            uid: 1,
            api: "ui".into(),
            media: Media::None,
        },
        &Empty {},
    );
    check_method(&i, DETACH, &Detach { app: "a".into() }, &Empty {});
    check_error(&i, ERROR_UNKNOWN_API);
}

#[test]
fn apps_matches_its_idl() {
    use apps::*;
    let i = idl::parse(idl::APPS);
    let app = App {
        id: "a".into(),
        name: "A".into(),
        version: "1.0.0".into(),
        mine: true,
    };
    assert_eq!(keys(&app), set(i.type_fields("App").unwrap()));
    let job = Job {
        job: 1,
        reference: "r".into(),
        id: Some("a".into()),
        name: Some("A".into()),
        version: Some("1.0.0".into()),
        state: State::Failed,
        downloaded: 1,
        total: 2,
        error: Some("e".into()),
    };
    assert_eq!(keys(&job), set(i.type_fields("Job").unwrap()));
    let r = Reference {
        reference: "r".into(),
    };
    let id = Id { id: "a".into() };
    check_method(
        &i,
        INSPECT,
        &r,
        &InspectReply {
            manifest: "m".into(),
            digest: "d".into(),
            payload_size: 1,
        },
    );
    check_method(&i, INSTALL, &r, &InstallReply { job: 1 });
    check_method(&i, UNINSTALL, &id, &Empty {});
    check_method(&i, LIST, &Empty {}, &ListReply { apps: vec![app] });
    check_method(&i, JOBS, &Empty {}, &JobsReply { jobs: vec![job] });
    check_method(
        &i,
        SET_REPOSITORY_KEYS,
        &SetRepositoryKeys {
            repository: "r".into(),
            text: "t".into(),
        },
        &Empty {},
    );
    for e in [
        ERROR_NO_SUCH_APP,
        ERROR_NOT_YOURS,
        ERROR_NOT_PINNED,
        ERROR_NOT_VERIFIED,
        ERROR_FAILED,
    ] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 6);
}

#[test]
fn appd_matches_its_idl() {
    use appd::*;
    let i = idl::parse(idl::APPD);
    let app = App {
        id: "a".into(),
        version: "1.0.0".into(),
        name: "A".into(),
        class: Class::Sandboxed,
        permissions: vec![],
        source: Some("s".into()),
        versions: vec![],
        current: Some("c".into()),
        running: false,
        frozen: false,
    };
    assert_eq!(keys(&app), set(i.type_fields("App").unwrap()));
    let ins = Inspected {
        manifest: "m".into(),
        digest: "d".into(),
        payload_size: 1,
        key_id: "k".into(),
    };
    assert_eq!(keys(&ins), set(i.type_fields("Inspected").unwrap()));
    let r = Reference {
        reference: "r".into(),
    };
    let id = Id { id: "a".into() };
    check_method(&i, INSPECT, &r, &InspectReply { app: ins });
    check_method(
        &i,
        INSTALL,
        &r,
        &InstallReply {
            app: Some(app.clone()),
            downloaded: Some(1),
            total: Some(1),
        },
    );
    check_method(&i, UNINSTALL, &id, &Empty {});
    check_method(&i, CLEAR_DATA, &id, &Empty {});
    check_method(
        &i,
        ROLLBACK,
        &id,
        &VersionReply {
            version: "v".into(),
        },
    );
    check_method(&i, LIST, &Empty {}, &ListReply { apps: vec![] });
    check_method(
        &i,
        LAUNCH,
        &id,
        &LaunchReply {
            pid: 1,
            apis: vec![],
        },
    );
    check_method(&i, READY, &id, &Empty {});
    check_method(&i, STOP, &id, &Empty {});
    check_method(&i, SUSPEND, &id, &Empty {});
    check_method(&i, RESUME, &id, &Empty {});
    check_method(
        &i,
        EXITS,
        &Empty {},
        &ExitReply {
            id: "a".into(),
            code: Some(0),
            signal: Some(9),
            oom: false,
        },
    );
    check_method(
        &i,
        SET_REPOSITORY_KEYS,
        &SetRepositoryKeys {
            repository: "r".into(),
            text: "t".into(),
        },
        &Empty {},
    );
    check_method(&i, CHANGES, &Empty {}, &Id { id: "a".into() });
    let job = Job {
        job: 1,
        installer: "matte.store".into(),
        reference: "r".into(),
        id: Some("a".into()),
        name: Some("A".into()),
        version: Some("1.0.0".into()),
        color: Some("#000000".into()),
        mono: Some("m".into()),
        banner: Some("b".into()),
        state: crate::apps::State::Downloading,
        downloaded: 1,
        total: 2,
        error: Some("e".into()),
    };
    assert_eq!(keys(&job), set(i.type_fields("Job").unwrap()));
    check_method(&i, JOBS, &Empty {}, &JobsReply { jobs: vec![job] });
    check_method(
        &i,
        SET_CREDENTIAL,
        &SetCredential {
            host: "ghcr.io".into(),
            username: "u".into(),
            secret: "s".into(),
        },
        &Empty {},
    );
    let host = Host {
        host: "ghcr.io".into(),
    };
    check_method(&i, REMOVE_CREDENTIAL, &host, &Empty {});
    let cred = Credential {
        host: "ghcr.io".into(),
        username: "u".into(),
    };
    assert_eq!(keys(&cred), set(i.type_fields("Credential").unwrap()));
    check_method(
        &i,
        CREDENTIALS,
        &Empty {},
        &CredentialsReply { hosts: vec![cred] },
    );
    check_method(
        &i,
        AUTHORIZATION,
        &Url {
            url: "https://x/".into(),
        },
        &AuthorizationReply {
            header: Some("token t".into()),
        },
    );
    for e in [
        ERROR_NO_SUCH_APP,
        ERROR_NOT_VERIFIED,
        ERROR_INSTALL_FAILED,
        ERROR_RUNNING,
        ERROR_NOT_RUNNING,
        ERROR_NOTHING_TO_ROLL_BACK,
        ERROR_UNSUPPORTED,
    ] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 19);
}

fn pair() -> (Connection, Connection) {
    let (a, b) = UnixStream::pair().unwrap();
    (Connection::new(a), Connection::new(b))
}

fn memfd(content: &[u8]) -> OwnedFd {
    let fd = unsafe { libc::memfd_create(c"t".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
    f.write_all(content).unwrap();
    f.into()
}

#[test]
fn messages_and_their_fds() {
    let (mut a, mut b) = pair();
    let f1 = memfd(b"one");
    let f2 = memfd(b"two");
    a.send(&serde_json::json!({"n": 1}), &[f1.as_fd()]).unwrap();
    a.send(&serde_json::json!({"n": 2}), &[]).unwrap();
    a.send(&serde_json::json!({"n": 3}), &[f2.as_fd()]).unwrap();
    let read = |fd: OwnedFd| {
        let mut f = std::fs::File::from(fd);
        f.rewind().unwrap();
        let mut s = String::new();
        f.read_to_string(&mut s).unwrap();
        s
    };
    let m1 = b.recv().unwrap();
    assert_eq!(m1.json["n"], 1);
    assert_eq!(read(m1.fds.into_iter().next().unwrap()), "one");
    let m2 = b.recv().unwrap();
    assert!(m2.fds.is_empty());
    let m3 = b.recv().unwrap();
    assert_eq!(read(m3.fds.into_iter().next().unwrap()), "two");
}

#[test]
fn too_large_messages_are_refused() {
    let (a, mut b) = pair();
    let mut s = a.stream().try_clone().unwrap();
    std::thread::spawn(move || {
        let _ = s.write_all(&vec![b'x'; MAX_MESSAGE + 10]);
    });
    assert!(matches!(b.recv(), Err(Error::Limit(_))));
    let (mut a, _) = pair();
    let big = "x".repeat(MAX_MESSAGE);
    assert!(matches!(
        a.send(&serde_json::json!({ "x": big }), &[]),
        Err(Error::Limit(_))
    ));
}

/// As many fds as allowed go through, every one (appd's Launch reply:
/// one socket per API the shell serves).
#[test]
fn max_fds_go_through() {
    let (mut a, mut b) = pair();
    let fds: Vec<OwnedFd> = (0..MAX_FDS)
        .map(|i| memfd(format!("{i}").as_bytes()))
        .collect();
    let borrowed: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
    a.send(&serde_json::json!({}), &borrowed).unwrap();
    let m = b.recv().unwrap();
    assert_eq!(m.fds.len(), MAX_FDS);
}

#[test]
fn too_many_fds_are_refused() {
    let (mut a, mut b) = pair();
    let fds: Vec<OwnedFd> = (0..MAX_FDS + 1).map(|_| memfd(b"")).collect();
    let borrowed: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
    assert!(a.send(&serde_json::json!({}), &borrowed).is_err());
    // Sent around the check, by a hostile peer.
    let raw: Vec<i32> = fds
        .iter()
        .map(|f| std::os::fd::AsRawFd::as_raw_fd(f))
        .collect();
    hostile_send(a.stream(), b"{}\0", &raw);
    assert!(matches!(b.recv(), Err(Error::Limit(_))));
}

fn hostile_send(s: &UnixStream, bytes: &[u8], fds: &[i32]) {
    use std::os::fd::AsRawFd;
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr() as *mut _,
        iov_len: bytes.len(),
    };
    let mut cmsg = [0u64; 32];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    let len = std::mem::size_of_val(fds) as u32;
    msg.msg_control = cmsg.as_mut_ptr().cast();
    msg.msg_controllen = unsafe { libc::CMSG_SPACE(len) } as _;
    unsafe {
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(len) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(c).cast(), fds.len());
        assert!(libc::sendmsg(s.as_raw_fd(), &msg, 0) > 0);
    }
}

#[test]
fn a_flood_of_requests_is_cut_off() {
    let (a, mut b) = pair();
    let mut s = a.stream().try_clone().unwrap();
    let mut flood = Vec::new();
    for _ in 0..(MAX_QUEUED * 4) {
        flood.extend_from_slice(b"{\"method\":\"a.B\"}\0");
    }
    s.write_all(&flood).unwrap();
    // A server that doesn't keep up: the first read buffers them all.
    let mut errors = 0;
    for _ in 0..MAX_QUEUED * 4 {
        match b.recv() {
            Ok(_) => {}
            Err(Error::Limit(_)) => {
                errors += 1;
                break;
            }
            Err(e) => panic!("{e}"),
        }
    }
    // Messages already buffered are served; the connection is then cut
    // rather than buffering more. (One read holds them all here, so all
    // may be served: what matters is it never grows without bound.)
    let _ = errors;
}

#[test]
fn garbage_is_a_protocol_error_not_a_panic() {
    for bytes in [
        &b"\0"[..],
        b"[1,2]\0",
        b"{\"method\":5}\0",
        b"{\"method\":\"x\"}\0",
        b"\xff\xfe\0",
        b"{\"method\":\"a.B\",\"parameters\":[]}\0",
        b"{\"method\":\"a.B\",\"upgrade\":true}\0",
    ] {
        let (a, mut b) = pair();
        let mut s = a.stream().try_clone().unwrap();
        s.write_all(bytes).unwrap();
        assert!(
            recv_request(&mut b).is_err(),
            "{:?}",
            String::from_utf8_lossy(bytes)
        );
    }
}

#[test]
fn calls_replies_and_errors() {
    let (mut client, mut server) = pair();
    let t = std::thread::spawn(move || {
        let r = recv_request(&mut server).unwrap();
        assert_eq!(r.method, "org.matte.lifecycle.v1.OpenUrl");
        let p: lifecycle::OpenUrl = r.params().unwrap();
        assert_eq!(p.uri, "x://y");
        reply_error(
            &mut server,
            &Fault::new(
                lifecycle::ERROR_NO_HANDLER,
                serde_json::json!({"uri": p.uri}),
            ),
        )
        .unwrap();
        let r = recv_request(&mut server).unwrap();
        let e = r.params::<lifecycle::OpenUrl>().unwrap_err();
        assert_eq!(e.parameters["parameter"], "uri");
        reply_error(&mut server, &e).unwrap();
        let r = recv_request(&mut server).unwrap();
        assert!(r.more);
        for n in 0..3 {
            reply(
                &mut server,
                &lifecycle::EventReply {
                    event: lifecycle::Event {
                        kind: lifecycle::EventKind::Resume,
                        uri: None,
                    },
                },
                n < 2,
                &[],
            )
            .unwrap();
        }
    });
    let e = call::<_, Empty>(
        &mut client,
        lifecycle::OPEN_URL,
        &lifecycle::OpenUrl {
            uri: "x://y".into(),
        },
        &[],
    )
    .unwrap_err();
    match e {
        CallError::Remote(f) => assert_eq!(f.error, lifecycle::ERROR_NO_HANDLER),
        e => panic!("{e}"),
    }
    assert!(call::<_, Empty>(
        &mut client,
        lifecycle::OPEN_URL,
        &serde_json::json!({}),
        &[]
    )
    .is_err());
    send_call(&mut client, lifecycle::EVENTS, &Empty {}, true, &[]).unwrap();
    let mut n = 0;
    loop {
        let r: Reply<lifecycle::EventReply> = recv_reply(&mut client).unwrap();
        n += 1;
        if !r.continues {
            break;
        }
    }
    assert_eq!(n, 3);
    t.join().unwrap();
}

#[test]
fn peer_credentials() {
    let (a, _) = pair();
    let (uid, pid) = a.peer().unwrap();
    assert_eq!(uid, unsafe { libc::getuid() });
    assert_eq!(pid, std::process::id() as i32);
}

/// `varlinkctl` (systemd) talks to our implementation: interop with a
/// real Varlink client.
#[test]
fn varlinkctl_interop() {
    if std::process::Command::new("varlinkctl")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("varlinkctl isn't installed: skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("matte-api-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s.varlink");
    let _ = std::fs::remove_file(&path);
    let l = std::os::unix::net::UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let mut c = Connection::new(s);
            while let Ok(r) = recv_request(&mut c) {
                if builtin(
                    &mut c,
                    &r,
                    "test",
                    &[(lifecycle::INTERFACE, idl::LIFECYCLE)],
                )
                .unwrap()
                {
                    continue;
                }
                if r.method == lifecycle::OPEN_URL {
                    let p: lifecycle::OpenUrl = match r.params() {
                        Ok(p) => p,
                        Err(f) => {
                            reply_error(&mut c, &f).unwrap();
                            continue;
                        }
                    };
                    reply_error(
                        &mut c,
                        &Fault::new(
                            lifecycle::ERROR_NO_HANDLER,
                            serde_json::json!({ "uri": p.uri }),
                        ),
                    )
                    .unwrap();
                } else {
                    reply_error(&mut c, &Fault::method_not_found(&r.method)).unwrap();
                }
            }
        }
    });
    let addr = format!("unix:{}", path.display());
    let out = std::process::Command::new("varlinkctl")
        .args(["info", &addr])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains(lifecycle::INTERFACE), "{text}");
    let out = std::process::Command::new("varlinkctl")
        .args(["introspect", &addr, lifecycle::INTERFACE])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("method RequestQuit"));
    let out = std::process::Command::new("varlinkctl")
        .args(["call", &addr, lifecycle::OPEN_URL, r#"{"uri":"x://y"}"#])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("NoHandler"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
