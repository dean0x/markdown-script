use std::time::Duration;

fn main() -> Result<(), mds_runtime::ReadError> {
    let answers = [("team", "operations")];
    let page = mds_runtime::read("notes/escalate.md", &answers)?;
    println!("{}", page.text);

    let engine = mds_runtime::Engine::open("notes")?;
    let first = engine.read("escalate.md", &answers)?;
    let minute = Duration::from_secs(60);
    if let Some(later) = engine.wait("escalate.md", &answers, Some(&first.version), minute)? {
        println!("{}", later.text);
    }
    engine.close();
    Ok(())
}
