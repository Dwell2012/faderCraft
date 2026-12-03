use std::path::Path;

use djcraft_library::Library;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let database = args
        .next()
        .ok_or("usage: stage_usb_playlist DATABASE PLAYLIST_ID USB_ROOT")?;
    let playlist: i64 = args.next().ok_or("missing playlist ID")?.parse()?;
    let destination = args.next().ok_or("missing USB root")?;
    if args.next().is_some() {
        return Err("too many arguments".into());
    }
    let library = Library::open(Path::new(&database))?;
    let manifest = library.stage_usb_audio(playlist, Path::new(&destination))?;
    println!(
        "Staged {} entries from {}",
        manifest.entries.len(),
        manifest.playlist_name
    );
    Ok(())
}
