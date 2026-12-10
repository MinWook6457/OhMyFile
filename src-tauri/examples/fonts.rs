//! Prints the installed font families the appearance settings will offer.
fn main() {
    let t = std::time::Instant::now();
    let list = ohmyfile_core::fonts::families();
    println!("{} families in {:?}", list.len(), t.elapsed());
    for f in list.iter().filter(|f| f.hangul) {
        println!("  [한글] {} | {}{}", f.label, f.name, if f.mono { " (mono)" } else { "" });
    }
    println!("  + {} without Hangul", list.iter().filter(|f| !f.hangul).count());
}
