//! Messages between an app and the shell (decision 0022).
//!
//! The shell starts every app itself and talks to it over a socket pair it
//! made for that app: one JSON document per line, like every other Matte
//! socket. The app never connects anywhere to reach the shell, so the
//! shell always knows which app a message comes from.
//!
//! What an app sends is an [`AppRequest`], what it receives an
//! [`AppEvent`]. Apps use them through the `matte-app` crate, which is the
//! documented API (docs/apps/); these types are its wire format.

use crate::Action;
use serde::{Deserialize, Serialize};

mod content;
mod event;
mod live;
mod request;
mod system;

pub use content::*;
pub use event::*;
pub use live::*;
pub use request::*;
pub use system::*;

/// Bumped when a change would break apps built against an older one. The
/// shell refuses an app that speaks another version.
pub const APP_PROTOCOL: u32 = 1;

/// The file descriptor the shell gives an app for its socket.
pub const APP_SOCKET_FD: i32 = 3;
/// The file descriptor of the app's surface: shared memory the app draws
/// its frames into (`Welcome::surface_bytes` long).
pub const APP_SURFACE_FD: i32 = 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format() {
        let r = AppRequest::Frame {
            width: 1920,
            height: 1080,
            stride: 1920,
            damage: vec![Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 10,
            }],
        };
        let line = serde_json::to_string(&r).unwrap();
        assert!(
            line.starts_with(r#"{"type":"frame","width":1920"#),
            "{line}"
        );
        assert_eq!(serde_json::from_str::<AppRequest>(&line).unwrap(), r);
        let e = AppEvent::Action {
            action: Action::Ok,
            repeat: false,
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"type":"action","action":"ok","repeat":false}"#
        );
        let p = AppRequest::Play(PlayRequest {
            url: "file:///a.mkv".into(),
            title: "A".into(),
            start_ms: 5,
            ..Default::default()
        });
        let line = serde_json::to_string(&p).unwrap();
        assert!(
            !line.contains("headers")
                && !line.contains("about")
                && !line.contains("chapters")
                && !line.contains("trickplay"),
            "{line}"
        );
        assert_eq!(serde_json::from_str::<AppRequest>(&line).unwrap(), p);
    }

    #[test]
    fn every_kind_of_message_round_trips() {
        // Variants holding another tagged enum or a struct: their fields
        // must not clash with the outer tag.
        let requests = [
            AppRequest::System(SystemRequest::Subscribe),
            AppRequest::System(SystemRequest::SetUiMode {
                resolution: Some((3840, 2160)),
                refresh_hz: None,
            }),
            AppRequest::System(SystemRequest::PowerMenu {
                focus: PowerAction::Restart,
            }),
            AppRequest::System(SystemRequest::ReloadApps),
            AppRequest::TextInput(TextRequest {
                id: 3,
                title: "Name".into(),
                ..Default::default()
            }),
            AppRequest::Publish {
                channel: Channel {
                    id: "c".into(),
                    kind: ChannelKind::Trending,
                    title: String::new(),
                    items: vec![],
                },
            },
            AppRequest::Notify {
                text: "Hi".into(),
                tone: Tone::Warning,
                history: true,
            },
            AppRequest::Play(PlayRequest {
                url: "https://nas/Videos/1/stream".into(),
                title: "A".into(),
                headers: vec![("Authorization".into(), "MediaBrowser Token=\"t\"".into())],
                about: Some(PlayAbout {
                    year: Some(2008),
                    score: Some(6.8),
                    genres: vec!["Animation".into()],
                    credits: vec![("Director".into(), "Sacha Goedegebure".into())],
                    poster: Some("/data/app-data/x/poster.jpg".into()),
                    ..Default::default()
                }),
                chapters: vec![
                    Chapter {
                        title: "Intro".into(),
                        start_ms: 0,
                    },
                    Chapter {
                        title: String::new(),
                        start_ms: 15_000,
                    },
                ],
                trickplay: vec![
                    TrickplayImage {
                        start_ms: 0,
                        path: "/data/app-data/x/trickplay/0.jpg".into(),
                        crop: Some([0, 0, 320, 180]),
                    },
                    TrickplayImage {
                        start_ms: 10_000,
                        path: "/data/app-data/x/trickplay/0.jpg".into(),
                        crop: Some([320, 0, 320, 180]),
                    },
                ],
                ..Default::default()
            }),
            AppRequest::Audio(AudioRequest::Start {
                rate: 44_100,
                channels: 2,
            }),
            AppRequest::Audio(AudioRequest::Pause),
            AppRequest::Audio(AudioRequest::Stop),
            AppRequest::TextInput(TextRequest {
                id: 4,
                title: "Server address".into(),
                layout: TextLayout::Address,
                ..Default::default()
            }),
        ];
        for r in requests {
            let line = serde_json::to_string(&r).unwrap();
            assert_eq!(
                serde_json::from_str::<AppRequest>(&line).unwrap(),
                r,
                "{line}"
            );
        }
        let events = [
            AppEvent::System(SystemEvent::ModeResult {
                kept: true,
                message: "Now 50 Hz".into(),
            }),
            AppEvent::System(SystemEvent::Apps { apps: vec![] }),
            AppEvent::System(SystemEvent::Display { display: None }),
            AppEvent::Preferences(Preferences {
                reduce_motion: true,
            }),
            AppEvent::PlaybackEnded(PlaybackResult {
                url: "x".into(),
                position_ms: 1,
                duration_ms: 2,
                finished: false,
                error: None,
            }),
            AppEvent::Open {
                uri: Some("settings:network".into()),
            },
            AppEvent::Resize {
                width: 3840,
                height: 2160,
                scale: 2.0,
            },
            AppEvent::PlaybackProgress(PlaybackProgress {
                dropped_frames: None,
                url: "x".into(),
                position_ms: 1,
                duration_ms: 2,
                paused: true,
            }),
            AppEvent::Audio(AudioEvent::Started {
                path: "/run/matte/audio-3.wav".into(),
            }),
            AppEvent::Audio(AudioEvent::Ended {
                error: Some("No sound".into()),
            }),
        ];
        for e in events {
            let line = serde_json::to_string(&e).unwrap();
            assert_eq!(
                serde_json::from_str::<AppEvent>(&line).unwrap(),
                e,
                "{line}"
            );
        }
    }

    #[test]
    fn requests_of_older_apps_still_read() {
        // Written before `headers` and `layout` existed.
        let p: PlayRequest = serde_json::from_str(r#"{"url":"file:///a","title":"A"}"#).unwrap();
        assert!(p.headers.is_empty() && p.about.is_none() && p.chapters.is_empty());
        let t: TextRequest = serde_json::from_str(r#"{"id":1,"title":"Name"}"#).unwrap();
        assert_eq!(t.layout, TextLayout::Text);
        assert!(!serde_json::to_string(&t).unwrap().contains("layout"));
        let a = TextRequest {
            layout: TextLayout::Address,
            ..t
        };
        assert!(serde_json::to_string(&a)
            .unwrap()
            .contains(r#""layout":"address""#));
    }

    #[test]
    fn live_tv_messages_round_trip() {
        let tf1 = ChannelRef {
            provider: "matte.iptv".into(),
            channel: "tf1".into(),
        };
        let requests = [
            AppRequest::PublishLineup {
                channels: vec![
                    LiveChannel {
                        id: "tf1".into(),
                        number: "1".into(),
                        name: "TF1".into(),
                        logo: Some("/data/app-data/matte.iptv/logos/tf1.png".into()),
                        groups: vec!["General".into()],
                        source: ChannelSource::Stream(LiveStream {
                            url: "http://tuner/auto/v1".into(),
                            headers: vec![("X-Key".into(), "k".into())],
                        }),
                    },
                    LiveChannel {
                        id: "news".into(),
                        name: "News".into(),
                        ..Default::default()
                    },
                ],
            },
            AppRequest::PublishGuide {
                channel: "tf1".into(),
                programmes: vec![Programme {
                    start: 1_765_000_000,
                    end: 1_765_003_600,
                    title: "Le 20h".into(),
                    categories: vec!["News".into()],
                    ..Default::default()
                }],
            },
            AppRequest::ChannelResolved {
                id: 7,
                stream: Some(LiveStream {
                    url: "https://x/live.ts".into(),
                    headers: vec![],
                }),
                error: None,
            },
            AppRequest::LineupRefreshed {
                id: 8,
                error: Some("offline".into()),
            },
            AppRequest::System(SystemRequest::Watch {
                channel: tf1.clone(),
                zap: vec![tf1.clone()],
            }),
            AppRequest::System(SystemRequest::SetFavourite {
                channel: tf1,
                favourite: true,
            }),
            AppRequest::System(SystemRequest::RefreshLive),
            AppRequest::System(SystemRequest::Preview {
                channel: None,
                rect: Rect {
                    x: 1344,
                    y: 96,
                    w: 480,
                    h: 270,
                },
            }),
        ];
        for r in requests {
            let line = serde_json::to_string(&r).unwrap();
            assert_eq!(
                serde_json::from_str::<AppRequest>(&line).unwrap(),
                r,
                "{line}"
            );
        }
        let events = [
            AppEvent::ResolveChannel {
                id: 1,
                channel: "tf1".into(),
            },
            AppEvent::RefreshLineup { id: 2 },
            AppEvent::System(SystemEvent::LiveTv {
                revision: 3,
                refreshing: vec!["matte.iptv".into()],
            }),
        ];
        for e in events {
            let line = serde_json::to_string(&e).unwrap();
            assert_eq!(
                serde_json::from_str::<AppEvent>(&line).unwrap(),
                e,
                "{line}"
            );
        }
        // The source says what it is.
        let s = serde_json::to_string(&ChannelSource::Resolve).unwrap();
        assert_eq!(s, r#"{"kind":"resolve"}"#);
        let s = serde_json::to_string(&ChannelSource::Stream(LiveStream {
            url: "u".into(),
            headers: vec![],
        }))
        .unwrap();
        assert_eq!(s, r#"{"kind":"stream","url":"u"}"#);
    }

    #[test]
    fn a_welcome_from_an_older_shell_offers_nothing_more() {
        let w: Welcome = serde_json::from_str(
            r#"{"protocol":1,"app_id":"a","width":1920,"height":1080,"scale":1.0,
               "surface_bytes":0,"data_dir":"/d","preferences":{"reduce_motion":false}}"#,
        )
        .unwrap();
        assert!(w.features.is_empty());
        let line = serde_json::to_string(&AppRequest::Audio(AudioRequest::Start {
            rate: 44_100,
            channels: 2,
        }))
        .unwrap();
        assert_eq!(
            line,
            r#"{"type":"audio","call":"start","rate":44100,"channels":2}"#
        );
    }

    #[test]
    fn content_items_omit_what_they_dont_have() {
        let i = ContentItem {
            id: "1".into(),
            title: "T".into(),
            uri: "file:///x".into(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&i).unwrap(),
            r#"{"id":"1","title":"T","uri":"file:///x"}"#
        );
    }
}
