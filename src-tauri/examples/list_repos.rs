//! `cargo run --example list_repos [owner/repo]`: repos offered in the settings, or one repo by name.
fn main() {
    let name = std::env::args().nth(1);
    match tauri::async_runtime::block_on(pr_radar_lib::debug_repos(name)) {
        Ok(names) => println!("{}", names.join("\n")),
        Err(e) => eprintln!("Error: {e}"),
    }
}
