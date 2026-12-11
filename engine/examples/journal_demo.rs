use engine::{
    journal::{Command, JournaledBook},
    messages::trading::Side,
};
fn main() -> std::io::Result<()> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/trading-sim-aerolith-demo".into());
    let mut journal = JournaledBook::open(&path)?;
    println!("Restored sequence {} from {path}", journal.sequence());
    if journal.sequence() == 0 {
        for command in [
            Command::Place {
                side: Side::Buy,
                price: 100,
                quantity: 10,
            },
            Command::Place {
                side: Side::Buy,
                price: 100,
                quantity: 5,
            },
            Command::Place {
                side: Side::Sell,
                price: 100,
                quantity: 12,
            },
            Command::Cancel { order_id: 2 },
            Command::Place {
                side: Side::Sell,
                price: 102,
                quantity: 7,
            },
        ] {
            let outcome = journal.execute(command)?;
            println!("Sequence {}: {outcome:?}", journal.sequence());
        }
    }
    let mut expected: Vec<_> = journal.book().active_orders().collect();
    expected.sort_by_key(|o| o.id);
    journal.close()?;
    let restored = JournaledBook::open(&path)?;
    let mut actual: Vec<_> = restored.book().active_orders().collect();
    actual.sort_by_key(|o| o.id);
    assert_eq!(expected, actual);
    println!(
        "Replay verified at sequence {}: {actual:?}",
        restored.sequence()
    );
    Ok(())
}
