//! Each limit of a live folder: the last permitted item passes and the next one is
//! refused.

use std::time::{Duration, Instant, UNIX_EPOCH};

use mds::{AllowItem, Origin, RequestId, Response};
use mds_runtime::origin_queue::{
    retry_after, Health, OriginQueue, Taken, FIRST_WAIT, LONGEST_RETRY_AFTER, LONGEST_WAIT,
    ORIGINS_AT_ONCE,
};
use mds_runtime::store::{Answer, Full, Keep, Store, MAX_VALUES, MAX_VALUE_BYTES};

mod support;
use support::World;

const HOUR: Duration = Duration::from_secs(3600);

fn id(number: usize) -> RequestId {
    RequestId::parse_hex(&format!("{number:064x}")).unwrap()
}

fn answer_of(length: usize) -> Answer {
    Answer {
        response: Response::http(200, Vec::new(), vec![0; length]),
        fetched: UNIX_EPOCH,
        checked: UNIX_EPOCH,
        turned: UNIX_EPOCH,
        etag: None,
    }
}

fn user(number: usize) -> String {
    format!("page-{number}.mds")
}

/// A folder holds 500 values. The next one is refused while each is in use. A value that
/// no page uses goes first, and its file goes with it.
#[test]
fn the_values_of_a_folder_are_at_most_500() {
    assert_eq!(MAX_VALUES, 500);
    let world = World::new();
    let mut store = Store::open(&world.folder("notes")).unwrap();
    for number in 0..MAX_VALUES {
        store
            .add_use(&user(number), id(number), Some(HOUR))
            .unwrap();
        // One value is on disk, so that the removal of a file is seen.
        let keep = if number == 7 {
            Keep::Disk
        } else {
            Keep::Memory
        };
        store.put(id(number), answer_of(1), keep).unwrap();
    }
    assert_eq!(store.len(), MAX_VALUES);
    let files = world.state_files().len();
    assert_eq!(
        store.add_use("next.mds", id(MAX_VALUES), Some(HOUR)),
        Err(Full::Values)
    );
    assert_eq!(store.len(), MAX_VALUES);
    assert_eq!(world.state_files().len(), files);
    // A value that is there takes one more user.
    store.add_use("next.mds", id(3), Some(HOUR)).unwrap();

    store.drop_user(&user(7));
    store
        .add_use("next.mds", id(MAX_VALUES), Some(HOUR))
        .unwrap();
    assert!(store.answer(id(7)).is_none());
    assert!(store.answer(id(8)).is_some());
    assert_eq!(store.len(), MAX_VALUES);
    assert_eq!(world.state_files().len(), files - 1);
}

/// A folder holds 256 MiB of values, those in memory too. A new value is refused before
/// its send when no byte is free, and a value is refused with its real size.
#[test]
fn the_bytes_of_a_folder_are_at_most_256_mib() {
    assert_eq!(MAX_VALUE_BYTES, 256 * 1024 * 1024);
    const BODY: usize = 10 * 1024 * 1024;
    let world = World::new();
    let mut store = Store::open(&world.folder("notes")).unwrap();
    let cap = usize::try_from(MAX_VALUE_BYTES).unwrap();
    let full = cap / BODY;
    let rest = cap - full * BODY;
    for number in 0..full {
        store
            .add_use(&user(number), id(number), Some(HOUR))
            .unwrap();
        store
            .put(id(number), answer_of(BODY), Keep::Memory)
            .unwrap();
    }
    // Ten bytes stay free: the send of a new value is permitted, and its size decides.
    let last = full;
    store.add_use(&user(last), id(last), Some(HOUR)).unwrap();
    store
        .put(id(last), answer_of(rest - 10), Keep::Memory)
        .unwrap();
    let next = full + 1;
    store.add_use(&user(next), id(next), Some(HOUR)).unwrap();
    assert_eq!(
        store.put(id(next), answer_of(11), Keep::Memory),
        Err(Full::Bytes)
    );
    assert!(store.answer(id(next)).is_none());
    // A value that is there keeps its old answer when the new one does not fit.
    assert_eq!(
        store.put(id(last), answer_of(rest + 1), Keep::Memory),
        Err(Full::Bytes)
    );
    assert_eq!(store.bytes(), MAX_VALUE_BYTES - 10);
    store.put(id(next), answer_of(10), Keep::Memory).unwrap();
    assert_eq!(store.bytes(), MAX_VALUE_BYTES);

    // No byte is free: a new value is refused before its send.
    assert_eq!(
        store.add_use("more.mds", id(full + 2), Some(HOUR)),
        Err(Full::Bytes)
    );
    // A value that no page uses goes first.
    store.drop_user(&user(0));
    store.add_use("more.mds", id(full + 2), Some(HOUR)).unwrap();
    assert!(store.answer(id(0)).is_none());
    assert_eq!(store.bytes(), MAX_VALUE_BYTES - BODY as u64);
}

// ── The queue of each origin ────────────────────────────────────────────────

fn origin(host: &str) -> Origin {
    AllowItem::parse(host).unwrap().origin()
}

fn sent(taken: Option<Taken<u32>>) -> (Origin, u32) {
    match taken {
        Some(Taken::Send(origin, job)) => (origin, job),
        other => panic!("expected a job to send, got {other:?}"),
    }
}

fn waits(taken: Option<Taken<u32>>) -> Duration {
    match taken {
        Some(Taken::Wait(_, free_in)) => free_in,
        other => panic!("expected a job that waits, got {other:?}"),
    }
}

/// Four origins send at one time and the fifth waits for one of them. An origin has one
/// request at a time.
#[test]
fn at_most_4_origins_send_at_one_time() {
    assert_eq!(ORIGINS_AT_ONCE, 4);
    let now = Instant::now();
    let mut queue = OriginQueue::default();
    let origins = [
        "a.example",
        "b.example",
        "c.example",
        "d.example",
        "e.example",
    ]
    .map(origin);
    for (job, host) in (0..).zip(&origins) {
        queue.push(host.clone(), job);
    }
    // A second job of the first origin.
    queue.push(origins[0].clone(), 10);

    for job in 0..4 {
        assert_eq!(sent(queue.take(now)).1, job);
    }
    assert!(queue.take(now).is_none(), "the fifth origin waits");
    queue.done(&origins[0], Health::Good, now);
    assert_eq!(sent(queue.take(now)), (origins[4].clone(), 4));
    assert!(queue.take(now).is_none(), "four origins send again");
    queue.done(&origins[1], Health::Good, now);
    assert_eq!(sent(queue.take(now)), (origins[0].clone(), 10));
    assert_eq!(queue.queued(), 0);

    let mut one = OriginQueue::default();
    one.push(origins[0].clone(), 1);
    one.push(origins[0].clone(), 2);
    assert_eq!(sent(one.take(now)).1, 1);
    assert!(one.take(now).is_none(), "one request at a time");
    one.done(&origins[0], Health::Good, now);
    assert_eq!(sent(one.take(now)).1, 2);
}

/// A fault makes its origin wait 5 seconds, then twice as long each time, at most 15
/// minutes. A good answer sets it back, and another origin does not wait.
#[test]
fn the_wait_after_a_fault_doubles_up_to_15_minutes() {
    assert_eq!(LONGEST_WAIT, Duration::from_secs(15 * 60));
    let (a, b) = (origin("a.example"), origin("b.example"));
    let mut now = Instant::now();
    let mut queue = OriginQueue::default();
    let tick = Duration::from_millis(1);
    queue.push(a.clone(), 0);
    let mut waited = Vec::new();
    for job in 1..=11 {
        sent(queue.take(now));
        queue.done(&a, Health::Fault(None), now);
        let wait = queue.wait(&a, now).unwrap();
        waited.push(wait.as_secs());
        queue.push(a.clone(), job);
        assert_eq!(waits(queue.take(now + wait - tick)), tick);
        queue.push(a.clone(), job);
        now += wait;
    }
    assert_eq!(waited, [5, 10, 20, 40, 80, 160, 320, 640, 900, 900, 900]);
    assert_eq!(queue.wait(&b, now), None);

    sent(queue.take(now));
    queue.done(&a, Health::Good, now);
    assert_eq!(queue.wait(&a, now), None);
    queue.push(a.clone(), 12);
    sent(queue.take(now));
    queue.done(&a, Health::Fault(None), now);
    assert_eq!(queue.wait(&a, now), Some(Duration::from_secs(5)));
}

/// The time that a server asks for stops its origin for that time. It is no step of the
/// doubled wait. A fault of one value changes nothing.
#[test]
fn the_time_that_a_server_asks_for_stops_the_origin() {
    let a = origin("a.example");
    let now = Instant::now();
    let half = Duration::from_secs(30);
    for health in [Health::Fault(Some(half)), Health::Asked(half)] {
        let mut queue = OriginQueue::<u32>::default();
        queue.push(a.clone(), 0);
        sent(queue.take(now));
        queue.done(&a, health, now);
        assert_eq!(queue.wait(&a, now), Some(half), "{health:?}");
        assert_eq!(queue.wait(&a, now + half), None, "{health:?}");
        queue.push(a.clone(), 1);
        sent(queue.take(now + half));
        queue.done(&a, Health::Neutral, now + half);
        assert_eq!(queue.wait(&a, now + half), None, "{health:?}");
        queue.push(a.clone(), 4);
        sent(queue.take(now + half));
        queue.done(&a, Health::Fault(None), now + half);
        let first = Some(FIRST_WAIT);
        assert_eq!(queue.wait(&a, now + half), first, "after {health:?}");
    }
    let mut queue = OriginQueue::<u32>::default();
    queue.push(a.clone(), 2);
    sent(queue.take(now));
    queue.done(&a, Health::Asked(half), now);
    queue.push(a.clone(), 3);
    sent(queue.take(now + half));
    queue.done(&a, Health::Fault(None), now + half);
    assert_eq!(queue.wait(&a, now + half), Some(Duration::from_secs(5)));

    // A fault of one value does not end the count of the faults of its origin.
    let mut queue = OriginQueue::<u32>::default();
    let mut at = now;
    for (health, wait) in [
        (Health::Fault(None), Some(FIRST_WAIT)),
        (Health::Neutral, None),
        (Health::Fault(None), Some(2 * FIRST_WAIT)),
    ] {
        queue.push(a.clone(), 5);
        sent(queue.take(at));
        queue.done(&a, health, at);
        assert_eq!(queue.wait(&a, at), wait, "{health:?}");
        at += wait.unwrap_or_default();
    }
}

/// `Retry-After` is read as seconds or as a date, and at most 24 hours count. Each other
/// form counts as none.
#[test]
fn retry_after_counts_at_most_24_hours() {
    assert_eq!(LONGEST_RETRY_AFTER, Duration::from_secs(24 * 3600));
    // Tue, 29 Dec 2026 12:00:00 GMT.
    let now = UNIX_EPOCH + Duration::from_secs(1_798_545_600);
    let read = |values: &[&str]| {
        let headers: Vec<(String, Vec<u8>)> = values
            .iter()
            .map(|value| ("Retry-After".to_owned(), value.as_bytes().to_vec()))
            .collect();
        retry_after(&headers, now)
    };
    let seconds = |count| Some(Duration::from_secs(count));
    for (value, expected) in [
        ("0", seconds(0)),
        ("120", seconds(120)),
        ("86400", seconds(86_400)),
        ("86401", seconds(86_400)),
        ("99999999999999999999999999", seconds(86_400)),
        ("Tue, 29 Dec 2026 12:02:00 GMT", seconds(120)),
        ("Wed, 30 Dec 2026 12:00:00 GMT", seconds(86_400)),
        ("Fri, 01 Jan 2027 12:00:00 GMT", seconds(86_400)),
        // A date in the past asks for no wait.
        ("Tue, 29 Dec 2026 11:00:00 GMT", seconds(0)),
    ] {
        assert_eq!(read(&[value]), expected, "{value}");
    }
    for value in [
        "",
        "-1",
        "+1",
        "1.5",
        "1, 2",
        "soon",
        "Tue, 29 Dec 2026 12:02:00 UTC",
        "Tue, 29 Dec 2026 25:00:00 GMT",
        "Tue, 30 Feb 2027 12:00:00 GMT",
        "Xxx, 29 Dec 2026 12:02:00 GMT",
        "Tue, 29 Dek 2026 12:02:00 GMT",
        "Tue, 29 Dec 1969 12:02:00 GMT",
        "Tuesday, 29-Dec-26 12:02:00 GMT",
        "Tue, 29 Dec 2026 12:02:00 GMT ; more",
        "Tue, +9 Dec 2026 12:02:00 GMT",
    ] {
        assert_eq!(read(&[value]), None, "{value}");
    }
    assert_eq!(read(&["1", "2"]), None, "two headers");
    assert_eq!(read(&[]), None);

    // The longest wait: refused one moment before its end, and permitted at its end.
    let a = origin("a.example");
    let start = Instant::now();
    let mut queue = OriginQueue::<u32>::default();
    queue.push(a.clone(), 0);
    sent(queue.take(start));
    queue.done(&a, Health::Fault(read(&["999999"])), start);
    let tick = Duration::from_millis(1);
    queue.push(a.clone(), 1);
    assert_eq!(waits(queue.take(start + LONGEST_RETRY_AFTER - tick)), tick);
    queue.push(a.clone(), 2);
    sent(queue.take(start + LONGEST_RETRY_AFTER));
}
