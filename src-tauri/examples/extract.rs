//! Debug helper: print what the content indexer extracts from the given files.
//! `cargo run --example extract -- <file> [file...]`

use ohmyfile_core::{extract, util};
use std::path::Path;
use std::time::Instant;

fn main() {
    for arg in std::env::args().skip(1) {
        let path = Path::new(&arg);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let ext = util::fold(util::ext_of(&name));
        let t0 = Instant::now();
        match extract::extract(path, &ext) {
            Some(text) => {
                let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
                let preview: String = flat.chars().take(70).collect();
                println!(
                    "OK   {name}  chars={}  {:.0} ms  | {preview}",
                    text.chars().count(),
                    t0.elapsed().as_secs_f64() * 1000.0
                );
            }
            None => println!("NONE {name}  ({:.0} ms)", t0.elapsed().as_secs_f64() * 1000.0),
        }
    }
}
