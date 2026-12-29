//! Each limit of a live folder: the last permitted item passes and the next one is
//! refused.

use std::time::{Duration, UNIX_EPOCH};

use mds::{RequestId, Response};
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
