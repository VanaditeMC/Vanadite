//! Joins a server (or proxy) in offline mode, runs commands, prints what it received and leaves.
//!
//! `cargo run -p vanadite-testclient --example join -- <address> <name> [command...]`

use std::time::Duration;

use vanadite_testclient::TestClient;

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let addr = args.first().map_or("127.0.0.1:25565", String::as_str);
    let name = args.get(1).map_or("Tester", String::as_str);
    let mut client = TestClient::join(addr, name).await?;
    client.wait_for_spawn(1).await?;
    println!(
        "joined as {name}: entity {}, position {:?}",
        client.entity_id, client.position
    );
    for command in args.iter().skip(2) {
        client.command(command.trim_start_matches('/')).await?;
    }
    // Collect whatever arrives for a moment.
    let _ = tokio::time::timeout(Duration::from_secs(4), client.process_until(|_, _| false)).await;
    for m in &client.messages {
        let text: String = m.chars().filter(|c| !c.is_control()).collect();
        println!("message: {text}");
    }
    println!(
        "chunks loaded: {}, reconfigurations: {}, entity {}, position {:?}",
        client.chunks.len(),
        client.reconfigurations,
        client.entity_id,
        client.position
    );
    Ok(())
}
