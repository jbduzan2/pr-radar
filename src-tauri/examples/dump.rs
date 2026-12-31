//! `cargo run --example dump [path/config.json]`: one check, result as JSON.
fn main() {
    let path = std::env::args().nth(1).map(Into::into).unwrap_or_else(|| {
        let home = std::env::var("HOME").unwrap();
        format!("{home}/Library/Application Support/dev.pr-radar.app/config.json").into()
    });
    match tauri::async_runtime::block_on(pr_radar_lib::debug_dump(path)) {
        Ok(json) => println!("{json}"),
        Err(e) => eprintln!("Error: {e}"),
    }
}
