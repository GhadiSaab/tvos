//! Fan-out of a service's messages to its subscribers.
//!
//! `publish` only serializes the message and queues it for every
//! subscriber, so it is cheap and safe to call while holding a service's
//! own lock. Each subscriber has its own bounded queue and its own writer
//! thread, so a client that reads slowly (or not at all) only ever delays
//! itself. A write that blocks longer than `WRITE_TIMEOUT`, or a queue
//! that reaches `MAX_QUEUED`, drops that subscriber: its socket is closed,
//! and the client reconnects and gets a fresh snapshot. Every other
//! subscriber gets every message, in order (device events aren't
//! coalesced), starting with the snapshot it was subscribed with.

use crate::Connection;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How long one write to a subscriber may block before it is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

/// Messages queued for one subscriber before it is dropped as stuck.
const MAX_QUEUED: usize = 256;

#[derive(Default)]
struct Queue {
    msgs: VecDeque<Arc<Vec<u8>>>,
    /// Dropped (full queue, failed write): the writer thread stops.
    closed: bool,
}

struct Subscriber {
    queue: Mutex<Queue>,
    ready: Condvar,
    /// Used for writing by its writer thread only; `shutdown` from here.
    conn: Connection,
}

impl Subscriber {
    fn close(&self, q: &mut Queue) {
        q.closed = true;
        q.msgs.clear();
        self.conn.shutdown();
        self.ready.notify_one();
    }
}

#[derive(Clone, Default)]
pub struct Publisher {
    subs: Arc<Mutex<Vec<Arc<Subscriber>>>>,
}

fn encode<T: Serialize>(msg: &T) -> Option<Arc<Vec<u8>>> {
    match serde_json::to_vec(msg) {
        Ok(mut b) => {
            b.push(b'\n');
            Some(Arc::new(b))
        }
        Err(e) => {
            log::warn!("publish: can't encode message: {e}");
            None
        }
    }
}

impl Publisher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue `msg` for every subscriber.
    pub fn publish<T: Serialize>(&self, msg: &T) {
        let mut subs = self.subs.lock().unwrap();
        if subs.is_empty() {
            return;
        }
        let Some(bytes) = encode(msg) else { return };
        subs.retain(|s| {
            let mut q = s.queue.lock().unwrap();
            if q.closed {
                return false;
            }
            if q.msgs.len() >= MAX_QUEUED {
                log::warn!("publish: a subscriber stopped reading ({MAX_QUEUED} messages queued); dropped");
                s.close(&mut q);
                return false;
            }
            q.msgs.push_back(bytes.clone());
            s.ready.notify_one();
            true
        });
    }

    /// Add a subscriber (a clone of `conn` is kept): it gets `first` (the
    /// current state), then everything published from now on.
    pub fn subscribe<T: Serialize>(&self, conn: &Connection, first: &T) {
        self.subscribe_with(conn, std::slice::from_ref(first));
    }

    /// Start with several snapshots under the caller's state lock.
    pub fn subscribe_with<T: Serialize>(&self, conn: &Connection, first: &[T]) {
        let Some(msgs) = first.iter().map(encode).collect::<Option<VecDeque<_>>>() else {
            return;
        };
        let Ok(c) = conn.try_clone() else { return };
        let _ = c.set_write_timeout(Some(WRITE_TIMEOUT));
        let sub = Arc::new(Subscriber {
            queue: Mutex::new(Queue {
                msgs,
                closed: false,
            }),
            ready: Condvar::new(),
            conn: c,
        });
        // Under the lock, so nothing published meanwhile is missed.
        let mut subs = self.subs.lock().unwrap();
        let s = sub.clone();
        match std::thread::Builder::new().name("publisher".into()).spawn(move || writer(&s)) {
            Ok(_) => subs.push(sub),
            Err(e) => {
                log::warn!("publish: no thread for a new subscriber: {e}");
                sub.conn.shutdown();
            }
        }
    }

    #[cfg(test)]
    fn subscribers(&self) -> usize {
        self.subs.lock().unwrap().iter().filter(|s| !s.queue.lock().unwrap().closed).count()
    }
}

/// One subscriber's writer: sends its queue out in order, until the
/// subscriber is dropped or a write fails.
fn writer(sub: &Subscriber) {
    // Its own handle for writing: `conn` stays shared for `shutdown`.
    let Ok(mut conn) = sub.conn.try_clone() else {
        sub.close(&mut sub.queue.lock().unwrap());
        return;
    };
    loop {
        let batch: Vec<Arc<Vec<u8>>> = {
            let mut q = sub.queue.lock().unwrap();
            while q.msgs.is_empty() && !q.closed {
                q = sub.ready.wait(q).unwrap();
            }
            if q.closed {
                return;
            }
            q.msgs.drain(..).collect()
        };
        if batch.iter().any(|m| conn.send_raw(m).is_err()) {
            sub.close(&mut sub.queue.lock().unwrap());
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    #[test]
    fn subscribers_get_snapshot_then_updates_in_order() {
        let p = Publisher::new();
        let (a, b) = UnixStream::pair().unwrap();
        let server = Connection::new(a).unwrap();
        let mut client = Connection::new(b).unwrap();
        p.subscribe(&server, &1u32);
        p.publish(&2u32);
        p.publish(&3u32);
        for want in 1..=3u32 {
            assert_eq!(client.recv::<u32>().unwrap(), Some(want));
        }
    }

    #[test]
    fn subscribers_get_both_inventory_snapshots_before_changes() {
        use crate::DevEvent;
        let p = Publisher::new();
        let (a, b) = UnixStream::pair().unwrap();
        let server = Connection::new(a).unwrap();
        let mut client = Connection::new(b).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let volumes = DevEvent::Volumes { volumes: vec![] };
        let inputs = DevEvent::HdmiInputs { inputs: vec![] };
        let removed = DevEvent::Removed {
            id: "capture".into(),
        };
        p.subscribe_with(&server, &[volumes.clone(), inputs.clone()]);
        p.publish(&removed);
        for expected in [volumes, inputs, removed] {
            assert_eq!(client.recv::<DevEvent>().unwrap(), Some(expected));
        }
    }

    #[test]
    fn closed_subscriber_is_dropped() {
        let p = Publisher::new();
        let (a, b) = UnixStream::pair().unwrap();
        let server = Connection::new(a).unwrap();
        drop(b);
        p.subscribe(&server, &1u32);
        drop(server);
        for _ in 0..50 {
            p.publish(&2u32);
            if p.subscribers() == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("a closed subscriber stayed");
    }

    #[test]
    fn a_stuck_subscriber_does_not_delay_the_others() {
        let p = Publisher::new();
        // One client never reads; its socket buffer fills up.
        let (a, _stuck) = UnixStream::pair().unwrap();
        p.subscribe(&Connection::new(a).unwrap(), &String::new());
        let (a, b) = UnixStream::pair().unwrap();
        p.subscribe(&Connection::new(a).unwrap(), &String::new());
        let mut client = Connection::new(b).unwrap();
        client.set_read_timeout(Some(Duration::from_millis(500))).unwrap();

        let big = "x".repeat(16 * 1024);
        let start = Instant::now();
        assert_eq!(client.recv::<String>().unwrap().as_deref(), Some(""));
        for _ in 0..2 * MAX_QUEUED {
            p.publish(&big);
            // The reading client gets each message well within the stuck
            // one's write timeout.
            assert_eq!(client.recv::<String>().unwrap().as_ref(), Some(&big));
        }
        assert!(start.elapsed() < WRITE_TIMEOUT * 4, "took {:?}", start.elapsed());
        assert_eq!(p.subscribers(), 1, "the stuck subscriber was dropped");
    }
}
