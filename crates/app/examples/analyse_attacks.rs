//! Inspect in-memory attack cues without changing library keys or grids.
#[path = "../src/attack_cache.rs"]
mod attack_cache;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    for file in std::env::args().skip(1) {
        let track = djcraft_engine::Track::decode(std::path::Path::new(&file), 22050)?;
        let attacks = attack_cache::load_or_analyse(&track);
        println!("{} attack events: {file}", attacks.len());
    }
    Ok(())
}
