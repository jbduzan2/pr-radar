//! `cargo run --example find_clone owner/repo…`: where PR Radar finds the local clone of each repo.
fn main() {
    let cfg = pr_radar_lib::config::Config::default();
    for repo in std::env::args().skip(1) {
        println!("{repo} -> {:?}", pr_radar_lib::review::find_clone(&cfg, &repo));
    }
}
