use engine::{
    journal::{Command, JournaledBook, Outcome},
    messages::trading::Side,
};
use std::{fs, path::PathBuf};
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("trading-journal-{}", uuid::Uuid::new_v4())))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn buy(quantity: u64) -> Command {
    Command::Place {
        side: Side::Buy,
        price: 100,
        quantity,
    }
}
#[test]
fn replay_preserves_fifo_partial_fills_cancel_rejections_and_ids() {
    let path = Temp::new();
    let mut live = JournaledBook::open(&path.0).unwrap();
    for c in [
        buy(10),
        buy(5),
        buy(0),
        Command::Place {
            side: Side::Sell,
            price: 100,
            quantity: 4,
        },
        Command::Cancel { order_id: 1 },
    ] {
        live.execute(c).unwrap();
    }
    let expected: Vec<_> = live.book().active_orders().collect();
    drop(live);
    let mut restored = JournaledBook::open(&path.0).unwrap();
    assert_eq!(restored.sequence(), 5);
    assert_eq!(
        restored.book().active_orders().collect::<Vec<_>>(),
        expected
    );
    let command = Command::Place {
        side: Side::Sell,
        price: 100,
        quantity: 6,
    };
    let outcome = restored.execute(command).unwrap();
    match outcome {
        Outcome::Placed { order_id, trades } => {
            assert_eq!(order_id, 4);
            assert_eq!(trades.len(), 1);
            assert_eq!((trades[0].maker_order_id, trades[0].quantity), (2, 5));
        }
        other => panic!("unexpected {other:?}"),
    }
    drop(restored);
    let again = JournaledBook::open(&path.0).unwrap();
    assert_eq!(again.sequence(), 6);
    assert_eq!(again.book().order(4).unwrap().quantity, 1);
}
#[test]
fn second_writer_is_rejected() {
    let path = Temp::new();
    let first = JournaledBook::open(&path.0).unwrap();
    assert!(JournaledBook::open(&path.0).is_err());
    first.close().unwrap();
    assert!(JournaledBook::open(&path.0).is_ok());
}

#[test]
fn recovered_and_uninterrupted_books_emit_identical_outcomes() {
    let first = Temp::new();
    let second = Temp::new();
    let mut uninterrupted = JournaledBook::open(&first.0).unwrap();
    let mut restarted = JournaledBook::open(&second.0).unwrap();
    for c in [
        buy(10),
        buy(5),
        buy(0),
        Command::Place {
            side: Side::Sell,
            price: 100,
            quantity: 4,
        },
        Command::Cancel { order_id: 1 },
        Command::Place {
            side: Side::Sell,
            price: 100,
            quantity: 8,
        },
        Command::Cancel { order_id: 999 },
        buy(9),
    ] {
        assert_eq!(
            uninterrupted.execute(c).unwrap(),
            restarted.execute(c).unwrap()
        );
        drop(restarted);
        restarted = JournaledBook::open(&second.0).unwrap();
        let mut a: Vec<_> = uninterrupted.book().active_orders().collect();
        let mut b: Vec<_> = restarted.book().active_orders().collect();
        a.sort_by_key(|o| o.id);
        b.sort_by_key(|o| o.id);
        assert_eq!(a, b);
    }
}

#[test]
fn invalid_application_envelopes_fail_recovery() {
    use aerolith_archive::storage::{ArchiveStorage, Checksum, RecordingSpec, StorageConfig};
    for (magic, sequence) in [(b"UNKNOWN!", 1u64), (b"TSJRNL02", 2u64)] {
        let path = Temp::new();
        let mut storage = ArchiveStorage::open(
            &path.0,
            StorageConfig {
                checksum: Some(Checksum::Crc32),
                ..StorageConfig::default()
            },
        )
        .unwrap();
        let recording = storage
            .start_recording(RecordingSpec::embedded(44))
            .unwrap();
        let mut payload = magic.to_vec();
        payload.extend_from_slice(&sequence.to_le_bytes());
        storage.append_event(recording, &payload).unwrap();
        storage.close().unwrap();
        assert!(JournaledBook::open(&path.0).is_err());
    }
}
