//! `mac-everything-daemon` executable: load config, then run forever.

fn main() -> std::io::Result<()> {
    let config = daemon::Config::load()?;
    daemon::run(config); // never returns
}
